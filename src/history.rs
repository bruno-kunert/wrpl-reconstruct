//! The changes of the world, for its state at any moment
//! ([`crate::Options::max_world_changes`]).
//!
//! Only what the pass observed is kept. A state is put together from it and
//! judged by the rules of the pass ([`World::snapshot`]).

use std::collections::BTreeMap;

use wrpl::ecs::EntityId;
use wrpl::recording::PacketProvenance;

use crate::CutoffStatus;
use crate::budget::{Budget, map_entry};
use crate::state::{
    Episode, GroundSource, Motion, Observation, PlayerSlot, StateScope, Track, TrackPoint,
    UnattachedStatus, UnitState, Vehicle, WorldState,
};
use crate::world::{Entity, Player, Retention, World};

/// A value with the packet from which on it holds.
type Change<T> = (u64, T);

/// The last change among the first `packets` packets.
fn latest<T>(changes: &[Change<T>], packets: u64) -> Option<&Change<T>> {
    let next = changes.partition_point(|change| change.0 < packets);
    changes.get(next.checked_sub(1)?)
}

#[derive(Debug, Clone)]
struct EntityLog {
    episode: Episode,
    created: PacketProvenance,
    removed: Option<u64>,
    /// The vehicle after each UnitStorage. Later states and motion are below.
    storages: Vec<Change<Vehicle>>,
    states: Vec<Observation<UnitState>>,
    /// Packets of the points in the episode's track, by carrier.
    motion: [Vec<u32>; 3],
}

impl EntityLog {
    fn is_live(&self, since: u64, packets: u64) -> bool {
        let created = self.created.stream_packet_index;
        let removed = self.removed.is_some_and(|packet| packet < packets);
        (since..packets).contains(&created) && !removed
    }

    /// Fails if a necessary point is not in the tracks any more.
    fn vehicle(&self, tracks: &[Track], packets: u64) -> Result<Option<Vehicle>, CutoffStatus> {
        let Some((_, storage)) = latest(&self.storages, packets) else {
            return Ok(None);
        };
        let mut vehicle = storage.clone();
        let states = &self.states;
        let next = states.partition_point(|state| state.at.stream_packet_index < packets);
        vehicle.state = next.checked_sub(1).map(|i| states[i]);
        let track = tracks.binary_search_by_key(&self.episode, |t| t.episode);
        let points: &[TrackPoint] = track.map_or(&[], |i| &tracks[i].points);
        for samples in &self.motion {
            let next = samples.partition_point(|&packet| u64::from(packet) < packets);
            let Some(last) = next.checked_sub(1).map(|i| u64::from(samples[i])) else {
                continue;
            };
            let next = points.partition_point(|point| point.at.stream_packet_index <= last);
            let point = next.checked_sub(1).map(|i| &points[i]);
            let point = point.filter(|point| point.at.stream_packet_index == last);
            let point = point.ok_or(CutoffStatus::NotRetained)?;
            vehicle.observe(Observation {
                value: point.motion,
                at: point.at,
                provenance: point.provenance,
            });
        }
        Ok(Some(vehicle))
    }
}

/// The changes while the recording is walked.
#[derive(Debug)]
pub(crate) struct State {
    pub(crate) out: History,
    /// Places of the live entities.
    live: BTreeMap<EntityId, usize>,
    used: usize,
    limit: usize,
    budget: Budget,
}

#[derive(Debug, Clone)]
pub(crate) struct History {
    /// The first packet with a change that is not kept. Nothing is known from
    /// there on.
    ended: Option<u64>,
    /// Number of packets, once the recording is walked.
    pub(crate) packets: u64,
    pub(crate) clock_regressed: bool,
    /// The first packet without a clock, whatever it holds.
    pub(crate) untimed: Option<u64>,
    clocks: Vec<Change<u32>>,
    /// Nothing from before a scope is live in it.
    scopes: Vec<Change<StateScope>>,
    /// In order of creation, then by episode.
    entities: Vec<EntityLog>,
    players: BTreeMap<PlayerSlot, Vec<Change<Player>>>,
    unattached: BTreeMap<EntityId, Vec<Change<Option<UnattachedStatus>>>>,
}

impl State {
    pub(crate) fn new(limit: usize, scope: StateScope, budget: Budget) -> Self {
        Self {
            out: History {
                ended: None,
                packets: 0,
                clock_regressed: false,
                untimed: None,
                clocks: Vec::new(),
                scopes: vec![(0, scope)],
                entities: Vec::new(),
                players: BTreeMap::new(),
                unattached: BTreeMap::new(),
            },
            live: BTreeMap::new(),
            used: 0,
            limit,
            budget,
        }
    }

    /// Lets `add` append a change, if it fits the limit and the budget. The first
    /// that does not fit ends the history.
    fn keep(&mut self, packet: u64, add: impl FnOnce(&mut History, &Budget) -> bool) -> bool {
        let fits = self.out.ended.is_none() && self.used < self.limit;
        let is_kept = fits && add(&mut self.out, &self.budget);
        if is_kept {
            self.used += 1;
        } else {
            self.out.ended.get_or_insert(packet);
        }
        is_kept
    }

    /// Like [`Self::keep`] for a change of a live entity.
    fn keep_of(
        &mut self,
        id: EntityId,
        packet: u64,
        add: impl FnOnce(&mut EntityLog, &Budget) -> bool,
    ) {
        let place = self.live.get(&id).copied();
        self.keep(packet, |out, budget| match place {
            Some(i) => add(&mut out.entities[i], budget),
            None => true,
        });
    }

    pub(crate) fn clock(&mut self, packet: u64, time_ms: u32) {
        if self.out.clocks.last().is_none_or(|last| last.1 != time_ms) {
            self.keep(packet, |out, budget| {
                budget.push(&mut out.clocks, (packet, time_ms), 0)
            });
        }
    }

    pub(crate) fn enter(&mut self, packet: u64, scope: StateScope) {
        self.live.clear();
        self.keep(packet, |out, budget| {
            budget.push(&mut out.scopes, (packet, scope), 0)
        });
    }

    pub(crate) fn create(&mut self, episode: Episode, at: PacketProvenance) {
        let log = EntityLog {
            episode,
            created: at,
            removed: None,
            storages: Vec::new(),
            states: Vec::new(),
            motion: Default::default(),
        };
        let place = self.out.entities.len();
        if self.keep(at.stream_packet_index, |out, budget| {
            budget.push(&mut out.entities, log, 0)
        }) {
            self.live.insert(episode.entity, place);
        }
    }

    pub(crate) fn remove(&mut self, id: EntityId, packet: u64) {
        if let Some(i) = self.live.remove(&id) {
            self.out.entities[i].removed = Some(packet);
        }
    }

    pub(crate) fn storage(&mut self, id: EntityId, vehicle: &Vehicle, packet: u64) {
        self.keep_of(id, packet, |log, budget| {
            budget.push(&mut log.storages, (packet, vehicle.clone()), 0)
        });
    }

    pub(crate) fn status(&mut self, id: EntityId, state: Observation<UnitState>) {
        self.keep_of(id, state.at.stream_packet_index, |log, budget| {
            budget.push(&mut log.states, state, 0)
        });
    }

    /// A sample, which has to be in the tracks. It counts there and not here.
    pub(crate) fn motion(&mut self, id: EntityId, motion: &Motion, is_kept: bool, packet: u64) {
        if self.out.ended.is_some() {
            return;
        }
        let carrier = match motion {
            Motion::Aircraft(_) => 0,
            Motion::Ground(g) if g.source == GroundSource::F074 => 1,
            Motion::Ground(_) => 2,
        };
        let sample = u32::try_from(packet).ok().filter(|_| is_kept);
        let log = self.live.get(&id).map(|&i| &mut self.out.entities[i]);
        let is_kept = match (sample, log) {
            (Some(sample), Some(log)) => self.budget.push(&mut log.motion[carrier], sample, 0),
            (sample, _) => sample.is_some(),
        };
        if !is_kept {
            self.out.ended = Some(packet);
        }
    }

    pub(crate) fn player(&mut self, slot: PlayerSlot, player: Player, packet: u64) {
        self.keep(packet, |out, budget| {
            budget.push(out.players.entry(slot).or_default(), (packet, player), 0)
        });
    }

    pub(crate) fn unattached(
        &mut self,
        id: EntityId,
        status: Option<UnattachedStatus>,
        packet: u64,
    ) {
        self.keep(packet, |out, budget| {
            const NEW: usize = map_entry::<EntityId, Vec<Change<Option<UnattachedStatus>>>>();
            let changes = out.unattached.entry(id).or_default();
            let new = if changes.is_empty() { NEW } else { 0 };
            budget.push(changes, (packet, status), new)
        });
    }

    pub(crate) fn finish(mut self) -> Box<History> {
        // Without the memory that a stable sort needs.
        self.out.entities.sort_unstable_by_key(|log| log.episode);
        Box::new(self.out)
    }
}

impl History {
    /// Whether every change of the first `packets` packets is kept.
    pub(crate) fn covers(&self, packets: u64) -> bool {
        self.ended.is_none_or(|ended| packets <= ended)
    }

    /// The number of packets before the first clock after a time. `None` if no
    /// later clock is known.
    pub(crate) fn before_next_clock(&self, time_ms: u32) -> Option<u64> {
        let next = self.clocks.partition_point(|clock| clock.1 <= time_ms);
        self.clocks.get(next).map(|clock| clock.0)
    }

    /// The first packet of the scope that the last of some packets belongs to.
    fn scope(&self, packets: u64) -> Change<StateScope> {
        *latest(&self.scopes, packets).unwrap_or(&self.scopes[0])
    }

    /// The state after the first `packets` packets.
    pub(crate) fn world(&self, tracks: &[Track], packets: u64) -> Result<WorldState, CutoffStatus> {
        let (since, scope) = self.scope(packets);
        let live = self.entities.iter().filter(|e| e.is_live(since, packets));
        let entities = live.map(|log| {
            let entity = Entity {
                episode: log.episode,
                created: log.created,
                vehicle: log.vehicle(tracks, packets)?.map(Box::new),
            };
            Ok((log.episode.entity, entity))
        });
        let players = self.players.iter().filter_map(|(&slot, changes)| {
            let &(packet, player) = latest(changes, packets)?;
            (packet >= since).then_some((slot, player))
        });
        let unattached = self.unattached.iter().filter_map(|(&id, changes)| {
            let &(packet, status) = latest(changes, packets)?;
            Some((id, status.filter(|_| packet >= since)?))
        });
        let mut world = World::new(Retention::default());
        world.entities = entities.collect::<Result<_, _>>()?;
        world.players = players.collect();
        world.unattached = unattached.collect();
        world.scope = scope;
        Ok(world.snapshot(latest(&self.clocks, packets).map(|clock| clock.1)))
    }

    /// A vehicle after the first `packets` packets, if it is live then.
    pub(crate) fn vehicle(
        &self,
        tracks: &[Track],
        episode: Episode,
        packets: u64,
    ) -> Result<Option<Vehicle>, CutoffStatus> {
        let since = self.scope(packets).0;
        let first = self.entities.partition_point(|log| log.episode < episode);
        let logs = self.entities[first..].iter();
        let mut logs = logs.take_while(|log| log.episode == episode);
        match logs.find(|log| log.is_live(since, packets)) {
            Some(log) => log.vehicle(tracks, packets),
            None => Ok(None),
        }
    }
}
