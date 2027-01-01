//! Application rules that turn decoded observations into [`WorldState`],
//! events, tracks and diagnostics.

use std::cmp::Ordering;
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use wrpl::damage_model::{CompactPart, PartHp};
use wrpl::ecs::{self, EntityId, UnitStorage};
use wrpl::mpi::TaggedUnitRef;
use wrpl::recording::{PacketProvenance, TimestampOrigin};
use wrpl::{Error, Result};

use crate::budget::{Budget, map_entry};
use crate::client_camera::{self, ClientCamera};
use crate::clock::Clock;
use crate::history::{self, History};
use crate::mission::{self, Mission};
use crate::projectiles::{self, Projectile, ProjectileClass, ProjectileCreation, Projectiles};
use crate::state::*;
use crate::telemetry::{self, AircraftTelemetry};
use crate::timeline::{
    DAMAGE_BASELINE_PARTS, DamageBaseline, DamageChange, EntityTarget, GameplayKind, PartChange,
    TargetGap, Timeline, TimelineIssue, TimelineState, UnitTarget,
};
use crate::vehicle_state::{self, VehicleStates};
use crate::weapons::{self, TrackGap, TrackedObject, Weapons};

#[derive(Debug)]
pub(crate) struct Entity {
    pub(crate) episode: Episode,
    pub(crate) created: PacketProvenance,
    pub(crate) vehicle: Option<Box<Vehicle>>,
}

/// A player's latest reference. `target` is `None` for a clear, otherwise the
/// episode it is pinned to or the gap at its observation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Player {
    owned_unit: Observation<EntityId>,
    target: Option<std::result::Result<Episode, EntityGap>>,
}

/// The state being reconstructed. [`WorldState`] is its public form.
#[derive(Debug)]
pub(crate) struct World {
    pub(crate) entities: BTreeMap<EntityId, Entity>,
    slots: BTreeMap<u32, SlotHistory>,
    indices: BTreeSet<(UnitIndex, EntityId)>,
    pub(crate) players: BTreeMap<PlayerSlot, Player>,
    /// Player refs to a full ID not created yet, at most one per slot.
    pending: BTreeSet<(EntityId, PlayerSlot)>,
    coverage: Coverage,
    events: Vec<Event>,
    vehicles: BTreeMap<Episode, VehicleInfo>,
    /// The model paths that `vehicles` holds, each once.
    models: BTreeSet<Arc<[u8]>>,
    tracks: BTreeMap<Episode, Vec<TrackPoint>>,
    track_points: usize,
    last_untimed_state_packet: Option<u64>,
    retention: Retention,
    /// Where the state above begins.
    pub(crate) scope: StateScope,
    pub(crate) unattached: BTreeMap<EntityId, UnattachedStatus>,
    /// Present only while changes of the state above are requested.
    pub(crate) history: Option<Box<history::State>>,
    /// Present only while a gameplay timeline is requested. Never feeds back
    /// into the state, events or coverage above.
    timeline: Option<Box<TimelineState>>,
    /// Present only while weapon observations are requested. Like the
    /// timeline, it never feeds back.
    pub(crate) weapons: Option<weapons::State>,
    /// Present only while projectiles are requested. Like the timeline, it
    /// never feeds back.
    pub(crate) projectiles: Option<projectiles::State>,
    /// Present only while vehicle states are requested. Like the timeline, it never
    /// feeds back.
    pub(crate) states: Option<vehicle_state::State>,
    /// Present only while the mission is requested. Like the timeline, it never
    /// feeds back.
    pub(crate) mission: Option<mission::State>,
    /// Present only while client camera history is requested. Like the timeline,
    /// it never feeds back.
    pub(crate) client_camera: Option<client_camera::State>,
    /// Present only while client aircraft telemetry is requested. Like the
    /// timeline, it never feeds back.
    pub(crate) telemetry: Option<telemetry::State>,
}

/// Retained output of a finished pass.
pub(crate) struct Output {
    pub(crate) events: Vec<Event>,
    pub(crate) vehicles: Vec<VehicleInfo>,
    pub(crate) tracks: Vec<Track>,
    pub(crate) coverage: Coverage,
    pub(crate) history: Option<Box<History>>,
    pub(crate) timeline: Option<Timeline>,
    pub(crate) weapons: Option<Weapons>,
    pub(crate) projectiles: Option<Projectiles>,
    pub(crate) states: Option<VehicleStates>,
    pub(crate) mission: Option<Mission>,
    pub(crate) client_camera: Option<ClientCamera>,
    pub(crate) telemetry: Option<AircraftTelemetry>,
}

/// Bounds and selections for retained reconstruction output.
#[derive(Debug, Default, Clone)]
pub(crate) struct Retention {
    pub(crate) max_entities: usize,
    pub(crate) max_events: usize,
    pub(crate) max_track_points: usize,
    pub(crate) track_entities: Option<BTreeSet<EntityId>>,
    pub(crate) budget: Budget,
}

impl World {
    pub(crate) fn new(retention: Retention) -> Self {
        Self {
            entities: BTreeMap::new(),
            slots: BTreeMap::new(),
            indices: BTreeSet::new(),
            players: BTreeMap::new(),
            pending: BTreeSet::new(),
            coverage: Coverage::default(),
            events: Vec::new(),
            vehicles: BTreeMap::new(),
            models: BTreeSet::new(),
            tracks: BTreeMap::new(),
            track_points: 0,
            last_untimed_state_packet: None,
            retention,
            scope: StateScope::FromStart,
            unattached: BTreeMap::new(),
            history: None,
            timeline: None,
            weapons: None,
            projectiles: None,
            states: None,
            mission: None,
            client_camera: None,
            telemetry: None,
        }
    }

    pub(crate) fn enable_timeline(&mut self, max_events: usize) {
        self.timeline = Some(Box::new(TimelineState {
            max_events,
            budget: self.retention.budget.clone(),
            ..TimelineState::default()
        }));
    }

    pub(crate) fn timeline_enabled(&self) -> bool {
        self.timeline.is_some()
    }

    pub(crate) fn timeline_mut(&mut self) -> Option<&mut TimelineState> {
        self.timeline.as_deref_mut()
    }

    /// A tagged unit-table reference resolved against the live bindings at
    /// this packet.
    pub(crate) fn unit_target(&self, tagged: TaggedUnitRef) -> UnitTarget {
        let resolved = match tagged {
            TaggedUnitRef::None => Err(TargetGap::NoUnit),
            TaggedUnitRef::AlternateTable { .. } => Err(TargetGap::AlternateTable),
            TaggedUnitRef::Unsupported { .. } => Err(TargetGap::Unsupported),
            TaggedUnitRef::MainTable { index, .. } => match UnitIndex::new(index)
                .ok_or(Issue::InvalidUnitIndex)
                .and_then(|index| self.index_entity(index))
            {
                Ok(id) => self
                    .entities
                    .get(&id)
                    .map(|e| e.episode)
                    .ok_or(TargetGap::Unbound),
                Err(Issue::UnitIndexAmbiguous) => Err(TargetGap::Ambiguous),
                Err(_) if self.is_partial() => Err(TargetGap::BeforeEntry),
                Err(_) => Err(TargetGap::Unbound),
            },
        };
        UnitTarget {
            raw: tagged.raw(),
            resolved,
            owner_slot: resolved.ok().and_then(|e| self.owner_claim(e.entity)),
        }
    }

    /// A message recipient's full ECS ID and its episode at this packet.
    pub(crate) fn entity_target(&self, entity: EntityId) -> EntityTarget {
        EntityTarget {
            entity,
            resolved: self.resolve_entity(entity),
            owner_slot: self.owner_claim(entity),
        }
    }

    /// Whether the number of a projectile in a hit is that of a gun's round, because no
    /// entity had it so far. False if there can be entities that are not known.
    pub(crate) fn is_round(&self, number: u32) -> bool {
        let issues = &self.coverage.issues;
        let mut unread = [Issue::EcsDecode, Issue::AfterPartBoundary].iter();
        !self.is_partial()
            && !unread.any(|issue| issues.contains_key(issue))
            && !ever_created(&self.slots, EntityId(number))
    }

    fn owner_claim(&self, id: EntityId) -> Option<i32> {
        self.entities
            .get(&id)?
            .vehicle
            .as_ref()?
            .owner_slot
            .map(|o| o.value)
    }

    /// Records a decoded gameplay message as observed.
    pub(crate) fn gameplay(&mut self, kind: GameplayKind, key: &[u8], at: PacketProvenance) {
        if let Some(t) = &mut self.timeline {
            t.observe(at, kind, key);
        }
    }

    pub(crate) fn timeline_issue(&mut self, issue: TimelineIssue) {
        if let Some(t) = &mut self.timeline {
            t.issue(issue);
        }
    }

    /// Compares a compact health snapshot with the previous one of the same
    /// live episode. The first snapshot of an episode is only a baseline.
    /// Baselines end with their episode, so they never outnumber live
    /// entities.
    pub(crate) fn compact_health(
        &mut self,
        entity: EntityId,
        unit_version: u8,
        levels: Vec<CompactPart>,
        at: PacketProvenance,
    ) {
        let target = self.entity_target(entity);
        let Some(t) = &mut self.timeline else {
            return;
        };
        if target.resolved.is_err() {
            // Without a live episode the subject of two snapshots is unknown.
            t.issue(TimelineIssue::DamageWithoutEpisode);
            return;
        }
        let previous = t.damage.remove(&entity);
        t.damage_parts -= previous.as_ref().map_or(0, |p| p.levels.len());
        if t.damage_parts + levels.len() > DAMAGE_BASELINE_PARTS {
            t.issue(TimelineIssue::DamageBaselineBudget);
            return;
        }
        t.damage_parts += levels.len();
        let baseline = DamageBaseline {
            unit_version,
            levels,
        };
        t.damage.insert(entity, baseline);
        let Some(previous) = previous else {
            return;
        };
        let current = &t.damage[&entity];
        if previous.unit_version != unit_version || previous.levels.len() != current.levels.len() {
            t.issue(TimelineIssue::DamageBaselineReset);
            return;
        }
        let mut change = DamageChange {
            target,
            unit_version,
            part_count: u16::try_from(current.levels.len()).unwrap_or(u16::MAX),
            lowered: 0,
            raised: 0,
            zeroed: 0,
            left_zero: 0,
            state_changed: 0,
            parts: Box::default(),
        };
        let mut parts = Vec::new();
        let zero = |p: CompactPart| *p.hp().hp_range().end() == 0;
        for ((&before, &after), part) in previous.levels.iter().zip(&current.levels).zip(0..) {
            // Only an order the recorded values establish counts.
            if let Some((order, moved)) = part_change(part, before.hp(), after.hp()) {
                change.lowered += u16::from(order == Ordering::Less);
                change.raised += u16::from(order == Ordering::Greater);
                parts.push(moved);
            }
            change.zeroed += u16::from(zero(after) && !zero(before));
            change.left_zero += u16::from(zero(before) && !zero(after));
            change.state_changed += u16::from(before.state_code() != after.state_code());
        }
        if change.lowered + change.raised + change.state_changed != 0 {
            change.parts = t.keep_parts(parts);
            t.push(
                at,
                Provenance::Reconstructed,
                GameplayKind::DamageChanged(change),
            );
        }
    }

    pub(crate) fn keep_parts(&mut self, parts: Vec<PartChange>) -> Box<[PartChange]> {
        match &mut self.timeline {
            Some(t) => t.keep_parts(parts),
            None => Box::default(),
        }
    }

    /// Switches to seek-entry semantics before the first packet: references
    /// to IDs without an episode since the entry are not treated as unseen
    /// in the recording, and are never bound to a later creation.
    pub(crate) fn enter_seek(&mut self, anchor_part: u16) {
        self.scope = StateScope::SinceSeekEntry { anchor_part };
    }

    /// Ends every identity at a missing part, whose removals, creations and
    /// references are unknown. What follows is known as after a seek entry.
    /// `packet` is the first ordinal after the gap.
    pub(crate) fn enter_after_gap(&mut self, part: u16, packet: u64) {
        self.scope = StateScope::SinceMissingPart { part };
        self.entities.clear();
        self.slots.clear();
        self.indices.clear();
        self.players.clear();
        self.pending.clear();
        self.unattached.clear();
        if let Some(h) = &mut self.history {
            h.enter(packet, self.scope);
        }
        if let Some(t) = &mut self.timeline {
            t.lose();
        }
        if let Some(p) = &mut self.projectiles {
            p.lose(packet);
        }
        if let Some(m) = &mut self.mission {
            m.lose();
        }
        if let Some(c) = &mut self.client_camera {
            c.lose();
        }
        if let Some(t) = &mut self.telemetry {
            t.lose();
        }
    }

    /// Live vehicle episode currently owned by `slot`, with its latest recorded
    /// [`UnitState`], if unambiguously established.
    pub(crate) fn player_live_vehicle(
        &self,
        slot: PlayerSlot,
    ) -> Option<(Episode, Option<UnitState>)> {
        let player = self.players.get(&slot)?;
        let episode = match self.association(slot, player) {
            Association::Resolved(episode) => episode,
            Association::Unresolved(_) | Association::Cleared => return None,
        };
        let state = self
            .entities
            .get(&episode.entity)
            .filter(|e| e.episode == episode)
            .and_then(|e| e.vehicle.as_ref())
            .and_then(|v| v.state)
            .map(|o| o.value);
        Some((episode, state))
    }

    /// Live ECS episode matching `id` (vehicle, projectile, or other entity).
    pub(crate) fn live_entity_episode(&self, id: EntityId) -> Option<Episode> {
        self.entities.get(&id).map(|entity| entity.episode)
    }

    /// Whether entities can be live that this state does not know.
    fn is_partial(&self) -> bool {
        self.scope != StateScope::FromStart
    }

    /// Entity, player and unattached states that [`Self::snapshot`] clones.
    pub(crate) fn state_count(&self) -> usize {
        self.entities.len() + self.players.len() + self.unattached.len()
    }

    pub(crate) fn snapshot(&self, through_ms: Option<u32>) -> WorldState {
        WorldState {
            summary: self.summary(through_ms),
            entities: self
                .entities
                .values()
                .map(|e| EntityState {
                    episode: e.episode,
                    created: e.created,
                    vehicle: e.vehicle.clone(),
                    current_claim: self.current_claim(e),
                })
                .collect(),
            players: self
                .players
                .iter()
                .map(|(&slot, player)| PlayerState {
                    slot,
                    owned_unit: player.owned_unit,
                    association: self.association(slot, player),
                })
                .collect(),
            unattached: self.unattached.values().copied().collect(),
        }
    }

    /// Returns whether the point is kept.
    fn track(&mut self, episode: Episode, point: TrackPoint) -> bool {
        if self.retention.max_track_points == 0
            || self
                .retention
                .track_entities
                .as_ref()
                .is_some_and(|ids| !ids.contains(&episode.entity))
        {
            return false;
        }
        let fits = self.coverage.omitted_track_points == 0
            && self.track_points < self.retention.max_track_points;
        let budget = &self.retention.budget;
        let fits = fits
            && match self.tracks.entry(episode) {
                Entry::Occupied(mut points) => budget.push(points.get_mut(), point, 0),
                Entry::Vacant(place) => {
                    const NEW: usize = map_entry::<Episode, Vec<TrackPoint>>() + size_of::<Track>();
                    let mut points = Vec::new();
                    let fits = budget.push(&mut points, point, NEW);
                    if fits {
                        place.insert(points);
                    }
                    fits
                }
            };
        if fits {
            self.track_points += 1;
        } else {
            self.coverage.omitted_track_points =
                self.coverage.omitted_track_points.saturating_add(1);
        }
        fits
    }

    /// Resolves within the current registry only. For a non-live ID, the recent
    /// generation of the slot is evidence, not a complete historical lookup.
    fn resolve_entity(&self, id: EntityId) -> std::result::Result<Episode, EntityGap> {
        self.entities
            .get(&id)
            .map(|e| e.episode)
            .ok_or_else(|| self.gap(id))
    }

    fn gap(&self, id: EntityId) -> EntityGap {
        entity_gap(&self.slots, self.is_partial(), id)
    }

    fn association(&self, slot: PlayerSlot, player: &Player) -> Association {
        let Some(target) = player.target else {
            return Association::Cleared;
        };
        let result = target
            .map_err(AssociationGap::EntityAtObservation)
            .and_then(|episode| {
                let entity = self
                    .entities
                    .get(&episode.entity)
                    .filter(|e| e.episode == episode)
                    .ok_or(AssociationGap::EpisodeEnded)?;
                let unit = entity
                    .vehicle
                    .as_ref()
                    .ok_or(AssociationGap::MissingUnitStorage)?;
                let owner = unit.owner_slot.ok_or(AssociationGap::MissingOwner)?;
                if owner.value != i32::from(slot.0) {
                    return Err(AssociationGap::DifferentOwner);
                }
                if !unit.is_owner_current.is_some_and(|o| o.value) {
                    return Err(AssociationGap::CurrentNotConfirmed);
                }
                Ok(episode)
            });
        result.map_or_else(Association::Unresolved, Association::Resolved)
    }

    fn current_claim(&self, entity: &Entity) -> Option<CurrentClaim> {
        let unit = entity.vehicle.as_ref()?;
        let current = unit.is_owner_current.filter(|o| o.value)?;
        let owner = unit.owner_slot?;
        let slot = player_slot(owner.value)?;
        let Some(player) = self.players.get(&slot) else {
            return Some(CurrentClaim::Unreferenced);
        };
        if self.association(slot, player) == Association::Resolved(entity.episode) {
            return Some(CurrentClaim::Matched);
        }
        let claimed = current
            .at
            .stream_packet_index
            .max(owner.at.stream_packet_index);
        Some(if player.owned_unit.at.stream_packet_index > claimed {
            CurrentClaim::Superseded
        } else {
            CurrentClaim::Conflicting
        })
    }

    pub(crate) fn summary(&self, through_ms: Option<u32>) -> Summary {
        let mut s = Summary {
            scope: self.scope,
            through_ms,
            live_entities: self.entities.len(),
            live_vehicles: 0,
            vehicles_with_aircraft: 0,
            vehicles_with_ground: 0,
            vehicles_without_motion: 0,
            vehicles_alive: 0,
            vehicles_dead: 0,
            vehicles_without_state: 0,
            player_slots: self.players.len(),
            resolved_associations: 0,
            unresolved_associations: 0,
            superseded_current_claims: 0,
            unreferenced_current_claims: 0,
            conflicting_current_claims: 0,
        };
        for e in self.entities.values() {
            if let Some(v) = &e.vehicle {
                let aircraft = v.aircraft.is_some();
                let ground = v.ground_f074.is_some() || v.ground_f073.is_some();
                s.live_vehicles += 1;
                s.vehicles_with_aircraft += usize::from(aircraft);
                s.vehicles_with_ground += usize::from(ground);
                s.vehicles_without_motion += usize::from(!aircraft && !ground);
                match v.state.map(|o| o.value) {
                    Some(state) if state.is_dead() => s.vehicles_dead += 1,
                    Some(_) => s.vehicles_alive += 1,
                    None => s.vehicles_without_state += 1,
                }
                match self.current_claim(e) {
                    Some(CurrentClaim::Superseded) => s.superseded_current_claims += 1,
                    Some(CurrentClaim::Unreferenced) => s.unreferenced_current_claims += 1,
                    Some(CurrentClaim::Conflicting) => s.conflicting_current_claims += 1,
                    Some(CurrentClaim::Matched) | None => {}
                }
            }
        }
        for (&slot, player) in &self.players {
            match self.association(slot, player) {
                Association::Resolved(_) => s.resolved_associations += 1,
                Association::Unresolved(_) => s.unresolved_associations += 1,
                Association::Cleared => {}
            }
        }
        s
    }

    pub(crate) fn finish(self, clock: &Clock) -> Output {
        Output {
            projectiles: self.projectiles.map(projectiles::State::finish),
            states: self.states.map(|s| s.finish(clock)),
            mission: self.mission.map(|m| m.finish(clock)),
            client_camera: self.client_camera.map(|c| c.finish(clock)),
            telemetry: self.telemetry.map(|t| t.finish(clock)),
            events: self.events,
            vehicles: self.vehicles.into_values().collect(),
            tracks: self
                .tracks
                .into_iter()
                .map(|(episode, points)| Track { episode, points })
                .collect(),
            coverage: self.coverage,
            history: self.history.map(|h| h.finish()),
            timeline: self.timeline.map(|t| t.finish()),
            weapons: self.weapons.map(|w| w.finish(clock)),
        }
    }

    pub(crate) fn note(&mut self, kind: Metric) {
        let n = self.coverage.metrics.entry(kind).or_default();
        *n = n.saturating_add(1);
    }

    pub(crate) fn issue(&mut self, kind: Issue, at: PacketProvenance) {
        if kind != Issue::AfterPartBoundary {
            self.mark_state(at);
        }
        self.count_issue(kind, at);
    }

    pub(crate) fn has_untimed_state(&self) -> bool {
        self.last_untimed_state_packet.is_some()
    }

    fn mark_state(&mut self, at: PacketProvenance) {
        if at.timestamp_origin == TimestampOrigin::InitialPartDefault
            && self.last_untimed_state_packet != Some(at.stream_packet_index)
        {
            self.last_untimed_state_packet = Some(at.stream_packet_index);
            self.count_issue(Issue::UntimedStatePacket, at);
        }
    }

    fn count_issue(&mut self, kind: Issue, at: PacketProvenance) {
        let entry = self.coverage.issues.entry(kind).or_insert(IssueCount {
            count: 0,
            first: at,
        });
        entry.count = entry.count.saturating_add(1);
    }

    fn event(&mut self, kind: EventKind, at: PacketProvenance, provenance: Provenance) {
        let owner = match (&self.timeline, kind.episode()) {
            (Some(_), Some(episode)) => self.owner_claim(episode.entity),
            _ => None,
        };
        self.event_with_owner(kind, at, provenance, owner);
    }

    /// `owner` is the vehicle's owner claim for the timeline mirror. A
    /// removal passes the claim of the episode it ends.
    fn event_with_owner(
        &mut self,
        kind: EventKind,
        at: PacketProvenance,
        provenance: Provenance,
        owner: Option<i32>,
    ) {
        self.mark_state(at);
        if matches!(
            kind,
            EventKind::VehicleIdentified(_)
                | EventKind::UnitStatusObserved { .. }
                | EventKind::VehicleDied { .. }
                | EventKind::VehicleRevived { .. }
                | EventKind::VehicleRemoved { .. }
                | EventKind::OwnedUnitObserved { .. }
                | EventKind::OwnedUnitBound { .. }
        ) {
            self.mirror(kind, at, provenance, owner);
        }
        let event = Observation {
            value: kind,
            at,
            provenance,
        };
        let fits =
            self.coverage.omitted_events == 0 && self.events.len() < self.retention.max_events;
        if !fits || !self.retention.budget.push(&mut self.events, event, 0) {
            self.coverage.omitted_events = self.coverage.omitted_events.saturating_add(1);
        }
    }

    /// Lists a lifecycle event in the timeline.
    fn mirror(
        &mut self,
        event: EventKind,
        at: PacketProvenance,
        provenance: Provenance,
        owner_slot: Option<i32>,
    ) {
        if let Some(t) = &mut self.timeline {
            let kind = GameplayKind::Lifecycle { event, owner_slot };
            t.push(at, provenance, kind);
        }
    }

    pub(crate) fn create(&mut self, id: EntityId, at: PacketProvenance) -> Result<bool> {
        if self.entities.contains_key(&id) {
            self.issue(Issue::DuplicateEntityCreation, at);
            return Ok(false);
        }
        check_count(
            self.entities.len(),
            self.retention.max_entities,
            "reconstruction live entities",
        )?;
        let first = EntityId(id.index() << 10);
        let last = EntityId(first.0 | 0x3ff);
        if self.entities.range(first..=last).next().is_some() {
            self.issue(Issue::ConcurrentEntityGenerations, at);
        }
        self.record_generation(id)?;
        // A status retained before this creation is not this episode's, as in
        // ordinary traversal, which drops statuses that precede creation.
        self.detach(id, at);
        let episode = Episode {
            entity: id,
            first_packet: at.stream_packet_index,
        };
        self.entities.insert(
            id,
            Entity {
                episode,
                created: at,
                vehicle: None,
            },
        );
        if let Some(h) = &mut self.history {
            h.create(episode, at);
        }
        self.note(Metric::EntityCreated);
        self.event(EventKind::EntityCreated(episode), at, Provenance::Observed);
        while let Some(slot) = self.take_pending(id) {
            if self.is_partial() {
                // The prefix that would tell a first creation from a reuse
                // of an ID removed before the entry is not available.
                self.issue(Issue::ReferenceIdentityBeforeEntry, at);
                continue;
            }
            if let Some(player) = self.players.get_mut(&slot) {
                player.target = Some(Ok(episode));
                if let Some(h) = &mut self.history {
                    h.player(slot, *player, at.stream_packet_index);
                }
            }
            self.note(Metric::PlayerRefBoundOnCreation);
            self.event(
                EventKind::OwnedUnitBound { slot, episode },
                at,
                Provenance::Reconstructed,
            );
        }
        Ok(true)
    }

    /// Drops the retained status of a full ID that has no vehicle.
    fn detach(&mut self, id: EntityId, at: PacketProvenance) {
        if self.unattached.remove(&id).is_some()
            && let Some(h) = &mut self.history
        {
            h.unattached(id, None, at.stream_packet_index);
        }
    }

    /// Removes one pending player reference to this full ID.
    fn take_pending(&mut self, id: EntityId) -> Option<PlayerSlot> {
        let all = (id, PlayerSlot(0))..=(id, PlayerSlot(u16::MAX));
        let next = *self.pending.range(all).next()?;
        self.pending.remove(&next);
        Some(next.1)
    }

    /// Records that the full ID existed: its slot's latest generation.
    fn record_generation(&mut self, id: EntityId) -> Result<()> {
        if !self.slots.contains_key(&id.index()) {
            check_count(
                self.slots.len(),
                self.retention.max_entities,
                "reconstruction ECS slots",
            )?;
        }
        let slot = self.slots.entry(id.index()).or_insert(SlotHistory {
            last: id,
            created: [0; 16],
        });
        slot.last = id;
        slot.created[generation_word(id)] |= generation_bit(id);
        Ok(())
    }

    pub(crate) fn destroy(&mut self, id: EntityId, at: PacketProvenance) -> Result<()> {
        self.detach(id, at);
        if let Some(p) = &mut self.projectiles {
            p.remove(id, at);
        }
        let Some(entity) = self.entities.remove(&id) else {
            if self.is_partial() && !ever_created(&self.slots, id) {
                // The removal is evidence that the ID existed before the
                // entry. Later references to it are to a removed entity, and
                // a pending player ref to it is identified as naming it, so a
                // later reuse raises no ReferenceIdentityBeforeEntry.
                // A newer generation of the slot seen since the entry stays
                // the slot's latest.
                match self.slots.get_mut(&id.index()) {
                    Some(slot) => slot.created[generation_word(id)] |= generation_bit(id),
                    None => self.record_generation(id)?,
                }
                while self.take_pending(id).is_some() {}
                self.mark_state(at);
                self.note(Metric::PreEntryEntityRemoved);
                return Ok(());
            }
            self.issue(Issue::UnobservedRemoval, at);
            self.ecs_reference(id, at);
            return Ok(());
        };
        if let Some(h) = &mut self.history {
            h.remove(id, at.stream_packet_index);
        }
        if let Some(t) = &mut self.timeline
            && let Some(baseline) = t.damage.remove(&id)
        {
            t.damage_parts -= baseline.levels.len();
        }
        let removed_vehicle = entity.vehicle.map(|unit| {
            if let Some(index) = unit.unit_index {
                self.indices.remove(&(index.value, id));
            }
            let (state, metric) = match unit.state.map(|o| o.value) {
                Some(s) if s.is_dead() => (RemovalState::Dead, Metric::VehicleRemovedDead),
                Some(_) => (RemovalState::Alive, Metric::VehicleRemovedAlive),
                None => (RemovalState::NoState, Metric::VehicleRemovedWithoutState),
            };
            self.note(Metric::VehicleRemoved);
            self.note(metric);
            (state, unit.owner_slot.map(|o| o.value))
        });
        if let Some(w) = &mut self.weapons {
            w.remove(entity.episode, at);
        }
        if let Some(s) = &mut self.states {
            s.remove(entity.episode, at);
        }
        if entity.created.part_number != at.part_number {
            self.note(Metric::EntityRemovedAcrossParts);
        }
        self.note(Metric::EntityRemoved);
        if let Some((state, owner)) = removed_vehicle {
            self.event_with_owner(
                EventKind::VehicleRemoved {
                    episode: entity.episode,
                    state,
                },
                at,
                Provenance::Observed,
                owner,
            );
        }
        self.event(
            EventKind::EntityRemoved(entity.episode),
            at,
            Provenance::Observed,
        );
        Ok(())
    }

    pub(crate) fn ecs_reference(&mut self, id: EntityId, at: PacketProvenance) {
        if let Err(gap) = self.resolve_entity(id) {
            self.issue(entity_issue(gap), at);
        }
    }

    /// Records the projectile that a creation describes.
    pub(crate) fn projectile(
        &mut self,
        id: EntityId,
        class: ProjectileClass,
        descriptor: &ecs::Projectile<'_>,
        at: PacketProvenance,
    ) {
        let Ok(episode) = self.resolve_entity(id) else {
            return;
        };
        let launcher = descriptor.owner;
        let guidance = descriptor.guidance();
        let projectile = Projectile {
            episode,
            class,
            weapon: descriptor.weapon,
            props: descriptor.props,
            guidance: guidance.map(|g| projectiles::guidance_kind(&g.guidance)),
            launcher,
            launcher_episode: self.resolve_entity(launcher),
            launcher_slot: self.owner_claim(launcher),
            created: ProjectileCreation {
                at,
                seconds: descriptor.time,
                position: descriptor.position,
                orientation: descriptor.orientation,
                velocity: descriptor.velocity,
            },
            samples: Vec::new(),
            explosions: Vec::new(),
            camera_turrets: Vec::new(),
            removed: None,
            omitted: 0,
            exploded: false,
        };
        if let Some(p) = &mut self.projectiles {
            p.create(projectile);
        }
    }

    pub(crate) fn storage(
        &mut self,
        id: EntityId,
        storage: &UnitStorage<'_>,
        at: PacketProvenance,
    ) {
        let Some(entity) = self.entities.get_mut(&id) else {
            return;
        };
        let first_storage = entity.vehicle.is_none();
        let episode = entity.episode;
        let unit = entity.vehicle.get_or_insert_default();
        let previous_index = unit.unit_index.map(|o| o.value);
        let old_owner = unit.owner_slot.map(|o| o.value);
        let old_current = unit.is_owner_current.map(|o| o.value);
        // Typed `None` represents both an omitted and a malformed field.
        // Preserve the last observation only in the former case.
        let index_malformed = storage.unit_index.is_none() && storage.fields.get(0).is_some();
        let type_malformed = storage.unit_type.is_none() && storage.fields.get(3).is_some();
        let owner_malformed =
            storage.owner_player_slot.is_none() && storage.fields.get(13).is_some();
        let current_malformed =
            storage.header.is_current_unit.is_none() && storage.fields.get(14).is_some();
        let version_malformed = storage.header.version.is_none() && storage.fields.get(4).is_some();
        let model = storage.model.as_deref();
        let model_too_long = model.is_some_and(|m| m.len() > MODEL_MAX_BYTES);
        if let Some(raw) = storage.unit_index {
            unit.unit_index = u16::try_from(raw)
                .ok()
                .and_then(UnitIndex::new)
                .map(|v| Observation::observed(v, at));
        } else if index_malformed {
            unit.unit_index = None;
        }
        if let Some(t) = storage.unit_type {
            unit.unit_type = Some(Observation::observed(t, at));
        } else if type_malformed {
            unit.unit_type = None;
        }
        if let Some(raw) = storage.owner_player_slot {
            if Some(raw) != old_owner {
                // A flag from another owner (or from before the owner was known)
                // is not evidence that the new owner's current vehicle is this one.
                unit.is_owner_current = None;
            }
            unit.owner_slot = Some(Observation::observed(raw, at));
        } else if owner_malformed {
            unit.owner_slot = None;
            unit.is_owner_current = None;
        }
        if let Some(current) = storage.header.is_current_unit {
            unit.is_owner_current = Some(Observation::observed(current, at));
        } else if current_malformed {
            unit.is_owner_current = None;
        }
        if let Some(version) = storage.header.version {
            unit.unit_version = Some(Observation::observed(version, at));
        } else if version_malformed {
            unit.unit_version = None;
        }
        if let Some(h) = &mut self.history {
            h.storage(id, unit, at.stream_packet_index);
        }
        let index = unit.unit_index.map(|o| o.value);
        let owner = unit.owner_slot.map(|o| o.value);
        let current = unit.is_owner_current.map(|o| o.value);
        let unit_type = unit.unit_type.map(|o| o.value);
        self.describe(episode, unit_type, owner, model, at);
        if storage.unit_index.is_some()
            || storage.unit_type.is_some()
            || model.is_some()
            || storage.owner_player_slot.is_some()
            || storage.header.is_current_unit.is_some()
            || storage.header.version.is_some()
            || version_malformed
        {
            self.mark_state(at);
        }
        for (malformed, issue) in [
            (index_malformed, Issue::MalformedUnitIndex),
            (type_malformed, Issue::MalformedUnitType),
            (owner_malformed, Issue::MalformedOwnerSlot),
            (current_malformed, Issue::MalformedOwnerCurrent),
            (version_malformed, Issue::MalformedUnitVersion),
            (model_too_long, Issue::ModelTooLong),
        ] {
            if malformed {
                self.issue(issue, at);
            }
        }
        if first_storage {
            if !self.vehicles.contains_key(&episode) {
                self.coverage.omitted_vehicles = self.coverage.omitted_vehicles.saturating_add(1);
            }
            self.note(Metric::VehicleIdentified);
            self.event(
                EventKind::VehicleIdentified(episode),
                at,
                Provenance::Reconstructed,
            );
        } else {
            self.note(Metric::VehicleStorageUpdated);
        }
        if index.is_none() && !index_malformed {
            self.issue(
                if storage.unit_index.is_some() {
                    Issue::InvalidUnitIndex
                } else {
                    Issue::MissingUnitIndex
                },
                at,
            );
        }
        if previous_index != index {
            if let Some(prev) = previous_index {
                self.indices.remove(&(prev, id));
            }
            if let Some(new) = index {
                self.indices.insert((new, id));
                if self.index_entity(new) == Err(Issue::UnitIndexAmbiguous) {
                    self.issue(Issue::UnitIndexAmbiguous, at);
                }
            }
            self.note(Metric::UnitBindingChanged);
            self.event(
                EventKind::UnitIndexChanged { episode, index },
                at,
                Provenance::Reconstructed,
            );
        }
        if owner.is_some_and(|raw| raw != -1 && player_slot(raw).is_none()) {
            self.issue(Issue::UnknownOwnerSlot, at);
        }
        if old_owner != owner || old_current != current {
            self.note(Metric::OwnerClaimChanged);
            let changed = EventKind::OwnerClaimChanged {
                episode,
                owner_slot: owner,
                current,
            };
            self.event(changed, at, Provenance::Reconstructed);
            // The identification already gives the first claim.
            if !first_storage {
                self.mirror(changed, at, Provenance::Reconstructed, owner);
            }
        }
    }

    /// Records what a UnitStorage says about its vehicle. An omitted model
    /// keeps the previous one, an overlong one clears it.
    fn describe(
        &mut self,
        episode: Episode,
        unit_type: Option<u8>,
        owner_slot: Option<i32>,
        model: Option<&[u8]>,
        at: PacketProvenance,
    ) {
        if !self.vehicles.contains_key(&episode)
            && self.vehicles.len() >= self.retention.max_entities
        {
            return;
        }
        let info = self.vehicles.entry(episode).or_insert(VehicleInfo {
            episode,
            at,
            unit_type: None,
            model: None,
            owner_slot: None,
        });
        info.at = at;
        info.unit_type = unit_type;
        info.owner_slot = owner_slot;
        if let Some(path) = model {
            let model = match self.models.get(path) {
                Some(shared) => Some(shared.clone()),
                None if path.len() > MODEL_MAX_BYTES => None,
                None => {
                    let shared: Arc<[u8]> = path.into();
                    self.models.insert(shared.clone());
                    Some(shared)
                }
            };
            // Drop a replaced path that only `models` and `old` still hold.
            if let Some(old) = std::mem::replace(&mut info.model, model)
                && Arc::strong_count(&old) == 2
            {
                self.models.remove(&old);
            }
        }
    }

    pub(crate) fn owned_unit(&mut self, slot: PlayerSlot, id: EntityId, at: PacketProvenance) {
        self.mark_state(at);
        let target = (id.0 != 0).then(|| self.resolve_entity(id));
        let player = Player {
            owned_unit: Observation::observed(id, at),
            target,
        };
        let previous = self.players.insert(slot, player);
        if let Some(h) = &mut self.history {
            h.player(slot, player, at.stream_packet_index);
        }
        if let Some(old) = previous {
            self.pending.remove(&(old.owned_unit.value, slot));
        }
        if target.is_some_and(|t| t.is_err()) && !ever_created(&self.slots, id) {
            self.pending.insert((id, slot));
        }
        let observed = EventKind::OwnedUnitObserved {
            slot,
            entity: id,
            episode: target.and_then(|r| r.ok()),
        };
        let replaced = self.timeline.as_mut();
        let replaced = replaced.is_some_and(|t| t.replaced.remove(&slot));
        if previous.is_none_or(|old| old.owned_unit.value != id || old.target != target) {
            self.event(observed, at, Provenance::Observed);
        } else if replaced {
            // Unchanged, but the first reference of the slot's new account.
            let owner = observed.episode().and_then(|e| self.owner_claim(e.entity));
            self.mirror(observed, at, Provenance::Observed, owner);
        }
        match self.association(slot, &player) {
            Association::Cleared => self.note(Metric::PlayerRefCleared),
            Association::Resolved(_) => self.note(Metric::PlayerRefResolved),
            Association::Unresolved(gap) => {
                self.note(Metric::PlayerRefUnresolved);
                if let Some(issue) = match gap {
                    AssociationGap::EntityAtObservation(gap) => Some(entity_issue(gap)),
                    AssociationGap::MissingUnitStorage => Some(Issue::MissingUnitStorage),
                    AssociationGap::MissingOwner => Some(Issue::MissingOwner),
                    AssociationGap::DifferentOwner => Some(Issue::PlayerOwnerDisagrees),
                    AssociationGap::CurrentNotConfirmed => Some(Issue::PlayerCurrentNotConfirmed),
                    AssociationGap::EpisodeEnded => None,
                } {
                    self.issue(issue, at);
                }
            }
        }
    }

    fn index_entity(&self, index: UnitIndex) -> Result<EntityId, Issue> {
        let mut matches = self
            .indices
            .range((index, EntityId(0))..=(index, EntityId(u32::MAX)));
        match (matches.next(), matches.next()) {
            (Some(&(_, id)), None) => Ok(id),
            (Some(_), Some(_)) => Err(Issue::UnitIndexAmbiguous),
            _ => Err(Issue::UnitIndexUnbound),
        }
    }

    /// The live entity bound to a unit index.
    fn bound_entity(&self, raw: u16) -> Result<(UnitIndex, EntityId), Issue> {
        let index = UnitIndex::new(raw).ok_or(Issue::InvalidUnitIndex)?;
        match self.index_entity(index) {
            // Bindings from before a seek entry or a missing part are unknown.
            Err(Issue::UnitIndexUnbound) if self.is_partial() => Err(Issue::UnitIndexBeforeEntry),
            other => Ok((index, other?)),
        }
    }

    /// The live vehicle bound to a unit index.
    fn indexed_vehicle(&mut self, raw: u16) -> Result<(UnitIndex, Episode, &mut Vehicle), Issue> {
        let (index, id) = self.bound_entity(raw)?;
        let (episode, vehicle) = self.vehicle_mut(id)?;
        Ok((index, episode, vehicle))
    }

    /// The live episode bound to a unit index.
    pub(crate) fn unit_episode(&self, raw: u16) -> Result<Episode, Issue> {
        let (_, id) = self.bound_entity(raw)?;
        self.entity_episode(id)
    }

    /// The live vehicle of a full ECS ID.
    pub(crate) fn entity_episode(&self, id: EntityId) -> Result<Episode, Issue> {
        let episode = self.resolve_entity(id).map_err(entity_issue)?;
        let vehicle = self.entities.get(&id).is_some_and(|e| e.vehicle.is_some());
        vehicle.then_some(episode).ok_or(Issue::MissingUnitStorage)
    }

    /// The object of a sensor track: a unit index below `0xFFFF` in the high
    /// half, otherwise an ECS ID. `seconds` is the time of the measurement.
    pub(crate) fn tracked_object(&self, word: u32, seconds: f32) -> TrackedObject {
        if word >> 16 != 0xffff {
            let id = EntityId(word);
            let episode = self.resolve_entity(id);
            return TrackedObject::Entity { id, episode };
        }
        let index = word as u16;
        let target = self.unit_target(TaggedUnitRef::from_raw(index));
        let episode = target.resolved.map_err(TrackGap::Unresolved);
        let earlier = |e: &Episode| {
            let created = self.entities.get(&e.entity).map(|e| e.created);
            created
                .and_then(replay_time)
                .is_none_or(|ms| f64::from(ms) <= f64::from(seconds) * 1000.0)
        };
        TrackedObject::Unit {
            index,
            episode: episode.and_then(|e| earlier(&e).then_some(e).ok_or(TrackGap::CreatedLater)),
        }
    }

    fn vehicle_mut(&mut self, id: EntityId) -> Result<(Episode, &mut Vehicle), Issue> {
        let partial = self.is_partial();
        let Some(entity) = self.entities.get_mut(&id) else {
            return Err(entity_issue(entity_gap(&self.slots, partial, id)));
        };
        let unit = entity.vehicle.as_mut().ok_or(Issue::MissingUnitStorage)?;
        Ok((entity.episode, unit))
    }

    pub(crate) fn unit_status(
        &mut self,
        id: EntityId,
        state: UnitState,
        at: PacketProvenance,
    ) -> Result<()> {
        match self.vehicle_mut(id) {
            Ok((episode, unit)) => {
                let previous = unit.state.map(|o| o.value);
                let observed = Observation::observed(state, at);
                unit.state = Some(observed);
                if let Some(h) = &mut self.history {
                    h.status(id, observed);
                }
                self.mark_state(at);
                if previous != Some(state) {
                    self.note(Metric::UnitStatusChanged);
                    self.event(
                        EventKind::UnitStatusObserved { episode, state },
                        at,
                        Provenance::Observed,
                    );
                    let lifecycle = match previous.map(UnitState::is_dead) {
                        None if state.is_dead() => {
                            self.note(Metric::VehicleFirstObservedDead);
                            None
                        }
                        Some(false) if state.is_dead() => Some((
                            Metric::VehicleDied,
                            EventKind::VehicleDied { episode, state },
                        )),
                        Some(true) if !state.is_dead() => Some((
                            Metric::VehicleRevived,
                            EventKind::VehicleRevived { episode, state },
                        )),
                        _ => None,
                    };
                    if let Some((metric, kind)) = lifecycle {
                        self.note(metric);
                        self.event(kind, at, Provenance::Reconstructed);
                    }
                }
            }
            Err(issue) => {
                if self.is_partial()
                    && matches!(issue, Issue::EntityBeforeEntry | Issue::MissingUnitStorage)
                {
                    if !self.unattached.contains_key(&id) {
                        check_count(
                            self.unattached.len(),
                            self.retention.max_entities,
                            "reconstruction unattached statuses",
                        )?;
                    }
                    let episode = self.entities.get(&id).map(|e| e.episode);
                    let status = UnattachedStatus {
                        entity: id,
                        episode,
                        state: Observation::observed(state, at),
                    };
                    self.unattached.insert(id, status);
                    if let Some(h) = &mut self.history {
                        h.unattached(id, Some(status), at.stream_packet_index);
                    }
                    self.mark_state(at);
                    self.note(Metric::UnattachedStatusObserved);
                }
                self.issue(issue, at)
            }
        }
        Ok(())
    }

    /// Applies a motion sample to the vehicle bound to its unit index.
    pub(crate) fn motion(
        &mut self,
        index: u16,
        motion: Motion,
        provenance: Provenance,
        at: PacketProvenance,
    ) {
        let (resolved, unresolved) = match motion {
            Motion::Aircraft(_) => (
                Metric::AircraftSampleResolved,
                Metric::AircraftSampleUnresolved,
            ),
            Motion::Ground(_) => (Metric::GroundSampleResolved, Metric::GroundSampleUnresolved),
        };
        match self.indexed_vehicle(index) {
            Ok((unit_index, episode, v)) => {
                v.observe(Observation {
                    value: motion,
                    at,
                    provenance,
                });
                self.mark_state(at);
                self.note(resolved);
                let is_kept = self.track(
                    episode,
                    TrackPoint {
                        at,
                        provenance,
                        unit_index,
                        motion,
                    },
                );
                if let Some(h) = &mut self.history {
                    h.motion(episode.entity, &motion, is_kept, at.stream_packet_index);
                }
            }
            Err(issue) => {
                self.issue(issue, at);
                self.note(unresolved);
            }
        }
    }
}

/// The change of one part, if the two records establish an order.
pub(crate) fn part_change(
    part: u16,
    before: PartHp,
    after: PartHp,
) -> Option<(Ordering, PartChange)> {
    let order = after.compare(before).filter(|o| o.is_ne())?;
    Some((
        order,
        PartChange {
            part,
            before,
            after,
        },
    ))
}

fn player_slot(raw: i32) -> Option<PlayerSlot> {
    let slot = u16::try_from(raw).ok()?;
    (slot < 0x7ff).then_some(PlayerSlot(slot))
}

/// Creation history of one ECS slot: its latest full ID and every generation
/// created so far (generations are 10 bits).
#[derive(Debug)]
struct SlotHistory {
    last: EntityId,
    created: [u64; 16],
}

fn generation_word(id: EntityId) -> usize {
    (id.generation() / 64) as usize
}

fn generation_bit(id: EntityId) -> u64 {
    1 << (id.generation() % 64)
}

fn ever_created(slots: &BTreeMap<u32, SlotHistory>, id: EntityId) -> bool {
    slots
        .get(&id.index())
        .is_some_and(|s| s.created[generation_word(id)] & generation_bit(id) != 0)
}

fn entity_gap(slots: &BTreeMap<u32, SlotHistory>, partial: bool, id: EntityId) -> EntityGap {
    match slots.get(&id.index()) {
        None if partial => EntityGap::BeforeEntry,
        None => EntityGap::NotObserved,
        Some(s) if s.last == id => EntityGap::Removed,
        Some(_) => EntityGap::DifferentGeneration,
    }
}

fn entity_issue(gap: EntityGap) -> Issue {
    match gap {
        EntityGap::NotObserved => Issue::EntityNotObserved,
        EntityGap::Removed => Issue::EntityRemoved,
        EntityGap::DifferentGeneration => Issue::EntityGenerationMismatch,
        EntityGap::BeforeEntry => Issue::EntityBeforeEntry,
    }
}

fn check_count(count: usize, limit: usize, what: &'static str) -> Result<()> {
    if count >= limit {
        return Err(Error::LimitExceeded {
            what,
            size: (count as u64).saturating_add(1),
            limit: limit as u64,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrpl::recording::PartRole;

    #[test]
    fn replaced_model_paths_are_dropped_unless_shared() {
        let mut world = World::new(Retention {
            max_entities: 10,
            max_events: 0,
            max_track_points: 0,
            track_entities: None,
            budget: Budget::default(),
        });
        let at = PacketProvenance {
            part_number: 0,
            part_role: PartRole::Initial,
            packet_index_in_part: 0,
            stream_packet_index: 0,
            stream_offset: 0,
            time_ms: 0,
            timestamp_origin: TimestampOrigin::Explicit,
            part_start_time_unix: 0,
        };
        let episode = |index: u32| Episode {
            entity: EntityId(index << 10),
            first_packet: 0,
        };
        for index in [1, 2] {
            world.describe(episode(index), None, None, Some(b"shared"), at);
        }
        for n in 0..100_u32 {
            world.describe(episode(1), None, None, Some(&n.to_le_bytes()), at);
            assert_eq!(world.models.len(), 2);
        }
        // An update without a model or with the same one changes nothing.
        world.describe(episode(2), None, None, None, at);
        world.describe(episode(2), None, None, Some(b"shared"), at);
        let model = |index| world.vehicles[&episode(index)].model.as_deref();
        assert_eq!(model(1), Some(&99_u32.to_le_bytes()[..]));
        assert_eq!(model(2), Some(&b"shared"[..]));
        assert_eq!(world.models.len(), 2);
    }
}
