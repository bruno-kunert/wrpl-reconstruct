//! Mission state: team tickets, zones, airfields, tasks and the end of the match
//! ([`crate::Options::max_mission_events`]).
//!
//! The server sends the state of the mission object, its teams and its
//! objectives as reflected variables, about once a second while they change, and
//! the definitions of the objectives as replicas. A [`MissionEvent`] is the first
//! value of a variable or a change between two recorded values. Values in between
//! are not recorded, and no message says why a value changed.
//!
//! What each value means, how that was checked and which modes have it is in
//! `docs/mission.md`.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use wrpl::Header;
use wrpl::ecs::EntityId;
use wrpl::recording::PacketProvenance;
use wrpl::reflection::ObjectiveStatus;

use crate::budget::{Budget, map_entry};
use crate::clock::{Clock, TimeGap};
use crate::combat::JOINED_BYTES;
use crate::players::{PlayerId, Players};
use crate::state::{Moment, Observation, Provenance, replay_time};
use crate::stats::{FinalResults, ResultStatus, Stat};
use crate::timeline::GameplayKind;
use crate::{PartGap, Report};

/// A side of the match, as in [`crate::stats::PlayerRecord::team`]. 1 and 2 are the
/// two teams. Where a value can name none, it is an `Option`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Team(pub u8);

impl Team {
    /// The two teams of a match.
    pub const BOTH: [Self; 2] = [Self(1), Self(2)];
}

impl fmt::Display for Team {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// The mission of a recording.
#[derive(Debug, Clone, PartialEq)]
pub struct Mission {
    pub setup: MissionSetup,
    /// In the order of their first records.
    pub objectives: Vec<Objective>,
    /// In packet order.
    pub events: Vec<Observation<MissionEvent>>,
    /// Values of objectives whose definition was not recorded. They are not kept.
    pub unresolved: u64,
    /// Events, objectives and areas beyond the limit. Repeated records of one of
    /// them count again.
    pub omitted: u64,
    /// The packet of the first of them. Both lists end there.
    pub ended: Option<PacketProvenance>,
    /// Records and variables that did not decode or have no known meaning.
    pub decode_errors: u64,
    clock: Clock,
    /// How many of the events and the end of the list have a clock in or after
    /// their packet.
    clocked: usize,
    /// The first event that belongs to a clock, and that clock: the lowest one
    /// in or after the event's packet. Both increase.
    clocks: Vec<(usize, u32)>,
    /// The first event of each run without a clock, and the highest clock before it. The
    /// end of the list counts as one more event.
    untimed: Vec<(usize, Option<u32>)>,
}

/// What the header of the first part says about the mission.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MissionSetup {
    /// For example `levels/avg_ardennes.bin`.
    pub level: Box<[u8]>,
    /// For example `ardennes_02_Dom`.
    pub name: Box<[u8]>,
    /// The kind of mission, for example `air_ground_Dom`.
    pub chapter: Box<[u8]>,
    /// 0 for arcade, 1 for realistic and 2 for simulator battles.
    pub difficulty: Option<u8>,
    pub time_limit_minutes: u32,
    /// The tickets of each team at the start.
    pub score_limit: u32,
}

impl MissionSetup {
    pub(crate) fn new(header: &Header) -> Self {
        Self {
            level: header.level().into(),
            name: header.mission_name().into(),
            chapter: header.chapter_name().into(),
            difficulty: header.custom_difficulty().get("setDifficulty"),
            time_limit_minutes: header.time_limit(),
            score_limit: header.score_limit(),
        }
    }
}

/// The namespace of an objective's index.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectiveClass {
    /// Capture areas, bombing bases and other zones.
    Zone,
    Airfield,
    /// An entry of the game's list of mission objectives.
    Task,
}

/// One objective of a recording. An index that another definition takes over
/// gives a second objective with the next `occurrence`. So does the first
/// definition after a missing part, even if it is the same.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ObjectiveId {
    pub class: ObjectiveClass,
    pub index: u16,
    pub occurrence: u32,
}

/// `CLASS INDEX`, or `CLASS INDEX#OCCURRENCE` for a later one.
impl fmt::Display for ObjectiveId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let class = match self.class {
            ObjectiveClass::Zone => "zone",
            ObjectiveClass::Airfield => "airfield",
            ObjectiveClass::Task => "task",
        };
        write!(f, "{class} {}", self.index)?;
        match self.occurrence {
            0 => Ok(()),
            n => write!(f, "#{n}"),
        }
    }
}

/// The definition of an objective. Its state is in the events.
#[derive(Debug, Clone, PartialEq)]
pub struct Objective {
    pub id: ObjectiveId,
    /// The first record of the definition. The server repeats it for each client.
    /// This is not when the objective became active.
    pub created: PacketProvenance,
    pub kind: ObjectiveKind,
}

#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum ObjectiveKind {
    /// An area that a team can own, including those of air battles, where aircraft
    /// have to land or fly in it.
    CaptureZone(ZoneArea),
    /// A base with an integrity. Its owner is the team that defends it.
    BombingZone(ZoneArea),
    /// `ExitZone`, `RearmZone` or `PickupZone`.
    OtherZone(&'static str, ZoneArea),
    Airfield {
        name: Option<Box<[u8]>>,
        place: AirfieldPlace,
    },
    Task {
        /// The name in the mission file, for example `avg_Dom_objective`.
        name: Box<[u8]>,
        time_limit_seconds: Option<u16>,
    },
}

impl ObjectiveKind {
    /// The area, if this is a zone.
    pub fn zone_area(&self) -> Option<&ZoneArea> {
        match self {
            Self::CaptureZone(area) | Self::BombingZone(area) | Self::OtherZone(_, area) => {
                Some(area)
            }
            Self::Airfield { .. } | Self::Task { .. } => None,
        }
    }

    fn text_bytes(&self) -> usize {
        match self {
            Self::Airfield { name, .. } => name.as_ref().map_or(0, |name| name.len()),
            Self::Task { name, .. } => name.len(),
            _ => 0,
        }
    }

    fn zone_area_mut(&mut self) -> Option<&mut ZoneArea> {
        match self {
            Self::CaptureZone(area) | Self::BombingZone(area) | Self::OtherZone(_, area) => {
                Some(area)
            }
            Self::Airfield { .. } | Self::Task { .. } => None,
        }
    }
}

/// The area of a zone.
#[derive(Debug, Clone, PartialEq)]
pub struct ZoneArea {
    /// Index in the mission's list of areas.
    pub index: u16,
    /// The area as recorded, with the packet from which on it is the zone's one.
    /// In all known recordings, there is one that never changes.
    pub shapes: Vec<Observation<Arc<Area>>>,
}

impl ZoneArea {
    /// The latest area.
    pub fn area(&self) -> Option<&Area> {
        self.shapes.last().map(|a| &*a.value)
    }
}

/// Geometry of an area, not a state. The game checks only the horizontal position
/// of a vehicle. Being inside is one of several conditions for a capture.
#[derive(Debug, Clone, PartialEq)]
pub struct Area {
    pub shape: AreaShape,
    /// The columns of the recorded matrix. See [`Self::half_axes`].
    pub axes: [[f32; 3]; 3],
    /// Metres, `y` up.
    pub center: [f32; 3],
    /// The corners of a polygon. Empty for other shapes.
    pub corners: Box<[[f32; 3]]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum AreaShape {
    Sphere,
    Box,
    Cylinder,
    Point,
    Polygon,
    Unknown(u8),
}

impl AreaShape {
    pub fn from_wire(value: u8) -> Self {
        match value {
            0 => Self::Sphere,
            1 => Self::Box,
            2 => Self::Cylinder,
            3 => Self::Point,
            4 => Self::Polygon,
            other => Self::Unknown(other),
        }
    }
}

impl Area {
    /// From the centre to the boundary along each axis. The columns of the matrix
    /// are the radii of a cylinder, but the diameters of a sphere and the
    /// edges of a box. `None` for the other shapes.
    pub fn half_axes(&self) -> Option<[[f32; 3]; 3]> {
        let scale = match self.shape {
            AreaShape::Cylinder => 1.0,
            AreaShape::Sphere | AreaShape::Box => 0.5,
            AreaShape::Point | AreaShape::Polygon | AreaShape::Unknown(_) => return None,
        };
        Some(self.axes.map(|axis| axis.map(|v| v * scale)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AirfieldPlace {
    /// On a ship with this full ECS ID.
    Unit(EntityId),
    /// Two points of a runway or helipad, by its layout the ends.
    Runway([[f32; 3]; 2]),
    /// Defined by areas that are not resolved here.
    Areas,
}

/// The first recorded value, with `before` `None`, or a change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Change<T> {
    /// The value before. Never from before a missing part.
    pub before: Option<T>,
    pub after: T,
}

/// A recorded value of the mission that is new or differs from the one before.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum MissionEvent {
    Session(Change<SessionState>),
    /// Seconds until the time limit, in steps of 5.
    TimeLeft(Change<u16>),
    /// Points that a team has left. 0 before the match starts.
    Tickets(Team, Change<u16>),
    /// In most modes how many capture zones the team owns, without those that it had
    /// from the start. Not the score of the match.
    ZoneScore(Team, Change<u16>),
    /// The sum of the scores of the team's players.
    TeamScore(Team, Change<f32>),
    /// The definition of an objective was first recorded.
    Defined(ObjectiveId),
    /// Another area was recorded for a zone ([`ZoneArea::shapes`]).
    AreaChanged(ObjectiveId),
    /// The owner of a zone or airfield. `None` is neutral.
    Owner(ObjectiveId, Change<Option<Team>>),
    /// Capture progress in percent: -100 is complete for team 1 and 100 for team
    /// 2. Its sign names no owner.
    Progress(ObjectiveId, Change<i8>),
    /// The team for which the progress grows. `None` if it stands still or
    /// falls back. Nothing says why, so `None` does not mean that both teams
    /// are in the zone.
    Capturing(ObjectiveId, Change<Option<Team>>),
    /// Remaining share of a bombing zone. 0 is destroyed. It can rise again.
    Integrity(ObjectiveId, Change<f32>),
    /// [`ZoneFlags`] of a zone.
    Flags(ObjectiveId, Change<ZoneFlags>),
    /// `active` of an airfield.
    Active(ObjectiveId, Change<bool>),
    Status(ObjectiveId, Change<ObjectiveStatus>),
    /// `0xF097`: the server reset a capture zone. Its values follow by themselves.
    /// Known only in format `0x18C2D`.
    ZoneReset(ObjectiveId),
    /// `0xF05D`: the server sends a client to its results, 6 to 7 s after the last
    /// ticket, or when the client leaves earlier. A client recording has only its
    /// own message, so there it does not show that the match ended. It names no
    /// winner.
    Debriefing,
}

impl MissionEvent {
    pub fn objective(&self) -> Option<ObjectiveId> {
        match *self {
            Self::Defined(id)
            | Self::AreaChanged(id)
            | Self::Owner(id, _)
            | Self::Progress(id, _)
            | Self::Capturing(id, _)
            | Self::Integrity(id, _)
            | Self::Flags(id, _)
            | Self::Active(id, _)
            | Self::Status(id, _)
            | Self::ZoneReset(id) => Some(id),
            _ => None,
        }
    }

    pub fn team(&self) -> Option<Team> {
        match *self {
            Self::Tickets(team, _) | Self::ZoneScore(team, _) | Self::TeamScore(team, _) => {
                Some(team)
            }
            _ => None,
        }
    }
}

/// The state of the server, by the names of the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionState {
    /// 1. The recording client left or the session is over.
    HasLeft,
    /// 5
    ReadyToStart,
    /// 6. The players choose their first vehicles.
    InRespawn,
    /// 7. The match runs.
    InFlight,
    Other(u8),
}

impl SessionState {
    pub fn from_wire(value: u8) -> Self {
        match value {
            1 => Self::HasLeft,
            5 => Self::ReadyToStart,
            6 => Self::InRespawn,
            7 => Self::InFlight,
            other => Self::Other(other),
        }
    }
}

/// Bits of a zone. Only the lowest one is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ZoneFlags(pub u16);

impl ZoneFlags {
    /// The game does not evaluate a zone with bit 0.
    pub fn is_disabled(self) -> bool {
        self.0 & 1 != 0
    }
}

/// Why a state is not known at a [`Moment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MissionGap {
    /// Nothing was recorded about the subject so far, or since the last missing part or
    /// the seek entry.
    NotObserved,
    /// The lists ended at their limit before ([`Mission::ended`]).
    Ended,
    /// The moment lies in a missing part, or the objective was defined before one.
    /// Also a time that packets on both sides of one have, or that is before a seek
    /// entry.
    MissingPart,
    /// Another definition took over the objective's index.
    Replaced,
    /// The packet clock does not tell, because it goes back over the time, or because a
    /// packet without one can have changed the value before it. A lookup by packet has no
    /// such gap.
    Untimed,
}

impl From<TimeGap> for MissionGap {
    fn from(gap: TimeGap) -> Self {
        match gap {
            TimeGap::MissingPart => Self::MissingPart,
            TimeGap::Regressed => Self::Untimed,
        }
    }
}

/// The latest recorded values of a team, each with its packet and age
/// ([`Observation::freshness`]).
#[derive(Debug, Default, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct TeamState {
    pub tickets: Option<Observation<u16>>,
    pub zone_score: Option<Observation<u16>>,
    pub team_score: Option<Observation<f32>>,
}

/// The latest recorded phase and time limit.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct MatchState {
    pub phase: Option<Observation<SessionState>>,
    /// Seconds left, in steps of 5.
    pub time_left: Option<Observation<u16>>,
}

/// The latest recorded values of an objective. `None` is not recorded, or not a
/// value of its kind.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct ObjectiveState {
    pub owner: Option<Observation<Option<Team>>>,
    pub progress: Option<Observation<i8>>,
    pub capturing: Option<Observation<Option<Team>>>,
    pub integrity: Option<Observation<f32>>,
    pub flags: Option<Observation<ZoneFlags>>,
    pub active: Option<Observation<bool>>,
    pub status: Option<Observation<ObjectiveStatus>>,
}

impl ObjectiveState {
    /// Takes the value of one of the objective's events.
    fn apply(&mut self, e: &Observation<MissionEvent>) {
        match e.value {
            MissionEvent::Owner(_, c) => self.owner = Some(e.map(|_| c.after)),
            MissionEvent::Progress(_, c) => self.progress = Some(e.map(|_| c.after)),
            MissionEvent::Capturing(_, c) => self.capturing = Some(e.map(|_| c.after)),
            MissionEvent::Integrity(_, c) => self.integrity = Some(e.map(|_| c.after)),
            MissionEvent::Flags(_, c) => self.flags = Some(e.map(|_| c.after)),
            MissionEvent::Active(_, c) => self.active = Some(e.map(|_| c.after)),
            MissionEvent::Status(_, c) => self.status = Some(e.map(|_| c.after)),
            _ => {}
        }
    }
}

impl Mission {
    pub fn objective(&self, id: ObjectiveId) -> Option<&Objective> {
        self.objectives.iter().find(|o| o.id == id)
    }

    /// The events of one objective.
    pub fn objective_events(
        &self,
        id: ObjectiveId,
    ) -> impl Iterator<Item = &Observation<MissionEvent>> {
        let events = self.events.iter();
        events.filter(move |e| e.value.objective() == Some(id))
    }

    /// The recorded tickets of a team: the first value and each changed one.
    pub fn tickets(&self, team: Team) -> impl Iterator<Item = Observation<u16>> {
        self.events.iter().filter_map(move |e| match e.value {
            MissionEvent::Tickets(t, change) if t == team => Some(e.map(|_| change.after)),
            _ => None,
        })
    }

    /// The changes of owner of all zones and airfields, without the first values.
    pub fn owner_changes(
        &self,
    ) -> impl Iterator<Item = (ObjectiveId, Observation<Change<Option<Team>>>)> {
        self.events.iter().filter_map(|e| match e.value {
            MissionEvent::Owner(id, change) if change.before.is_some() => {
                Some((id, e.map(|_| change)))
            }
            _ => None,
        })
    }

    pub fn match_at(&self, at: Moment) -> Result<MatchState, MissionGap> {
        use MissionEvent::{Session, TimeLeft};
        let known = self.known(at, |e| matches!(e, Session(_) | TimeLeft(_)))?;
        let mut state = MatchState::default();
        for e in &self.events[known] {
            match e.value {
                Session(c) => state.phase = Some(e.map(|_| c.after)),
                TimeLeft(c) => state.time_left = Some(e.map(|_| c.after)),
                _ => {}
            }
        }
        match state == MatchState::default() {
            true => Err(MissionGap::NotObserved),
            false => Ok(state),
        }
    }

    pub fn team_at(&self, team: Team, at: Moment) -> Result<TeamState, MissionGap> {
        let mut state = TeamState::default();
        let known = self.known(at, |e| e.team() == Some(team))?;
        let events = self.events[known].iter();
        for e in events.filter(|e| e.value.team() == Some(team)) {
            match e.value {
                MissionEvent::Tickets(_, c) => state.tickets = Some(e.map(|_| c.after)),
                MissionEvent::ZoneScore(_, c) => state.zone_score = Some(e.map(|_| c.after)),
                MissionEvent::TeamScore(_, c) => state.team_score = Some(e.map(|_| c.after)),
                _ => {}
            }
        }
        match state == TeamState::default() {
            true => Err(MissionGap::NotObserved),
            false => Ok(state),
        }
    }

    pub fn objective_at(&self, id: ObjectiveId, at: Moment) -> Result<ObjectiveState, MissionGap> {
        let next = ObjectiveId {
            occurrence: id.occurrence.saturating_add(1),
            ..id
        };
        let known = self.known(at, |e| match e {
            // These change no value.
            MissionEvent::AreaChanged(_) | MissionEvent::ZoneReset(_) => false,
            e => e.objective() == Some(id),
        })?;
        let events = &self.events[known.clone()];
        let defines = |events: &[Observation<MissionEvent>], id| {
            let mut events = events.iter();
            events.any(|e| e.value == MissionEvent::Defined(id))
        };
        if !defines(events, id) {
            return Err(match defines(&self.events[..known.start], id) {
                true => MissionGap::MissingPart,
                false => MissionGap::NotObserved,
            });
        }
        if defines(events, next) {
            return Err(MissionGap::Replaced);
        }
        self.known(at, |e| *e == MissionEvent::Defined(next))?;
        let mut state = ObjectiveState::default();
        for e in events.iter().filter(|e| e.value.objective() == Some(id)) {
            state.apply(e);
        }
        Ok(state)
    }

    /// [`Self::objective_at`] of every objective in their order, in one pass over the
    /// events.
    #[cfg(feature = "export")]
    pub(crate) fn objectives_at(
        &self,
        at: Moment,
    ) -> Result<Vec<Result<ObjectiveState, MissionGap>>, MissionGap> {
        let known = self.known(at, |e| e.objective().is_some())?;
        let places = self.objectives.iter().zip(0..).map(|(o, i)| (o.id, i));
        let places: BTreeMap<ObjectiveId, usize> = places.collect();
        let mut states: Vec<Result<ObjectiveState, _>> =
            vec![Err(MissionGap::NotObserved); self.objectives.len()];
        for (i, e) in self.events[..known.end].iter().enumerate() {
            let Some(id) = e.value.objective() else {
                continue;
            };
            let state = &mut states[places[&id]];
            if i < known.start {
                *state = Err(MissionGap::MissingPart);
            } else if e.value != MissionEvent::Defined(id) {
                if let Ok(state) = state {
                    state.apply(e);
                }
            } else {
                *state = Ok(ObjectiveState::default());
                let before = id.occurrence.checked_sub(1);
                let before = before.map(|occurrence| ObjectiveId { occurrence, ..id });
                if let Some(&before) = before.and_then(|id| places.get(&id))
                    && states[before].is_ok()
                {
                    states[before] = Err(MissionGap::Replaced);
                }
            }
        }
        Ok(states)
    }

    /// The places of the events up to a moment, from the last missing part on. An event of
    /// the subject in a packet without a clock leaves the times from the clock before it to
    /// the next one open.
    fn known(
        &self,
        at: Moment,
        is_of_subject: impl Fn(&MissionEvent) -> bool,
    ) -> Result<Range<usize>, MissionGap> {
        self.clock.check(at)?;
        let before = |packet: u64| {
            let events = &self.events;
            events.partition_point(|e| e.at.stream_packet_index < packet)
        };
        // The end of the list counts as one more event.
        let (end, ended) = match at {
            Moment::Packet(packet) => (
                before(packet.saturating_add(1)),
                self.ended.is_some_and(|e| e.stream_packet_index <= packet),
            ),
            Moment::Time(ms) => {
                let next = self.clocks.partition_point(|&(_, clock)| clock <= ms);
                let end = self.clocks.get(next).map_or(self.clocked, |c| c.0);
                (end.min(self.events.len()), end > self.events.len())
            }
        };
        if ended {
            return Err(MissionGap::Ended);
        }
        // Not in a missing part, so before or after each.
        let gaps = &self.clock.gaps;
        let passed = gaps.partition_point(|gap| !at.is_before(gap));
        let next = |gap: &PartGap| gap.next.map(|next| next.stream_packet_index);
        if let Moment::Time(ms) = at
            && let Ok(run) = self.untimed.binary_search_by_key(&end, |run| run.0)
            && self.untimed[run].1 <= Some(ms)
        {
            // Nothing after a missing part is from before it.
            let until = gaps.get(passed).and_then(next);
            let next_run = self.untimed.get(run + 1).map(|run| run.0);
            let last = next_run.unwrap_or(self.events.len());
            let last = until.map_or(last, |until| last.min(before(until)));
            let run = self.events[end..last].iter();
            let mut run = run.take_while(|e| e.time_ms().is_none());
            let ends = self.ended.filter(|_| next_run.is_none());
            let ends = ends.is_some_and(|at| {
                let is_before = until.is_none_or(|until| at.stream_packet_index < until);
                is_before && replay_time(at).is_none()
            });
            if ends || run.any(|e| is_of_subject(&e.value)) {
                return Err(MissionGap::Untimed);
            }
        }
        let start = passed.checked_sub(1).and_then(|i| next(&gaps[i]));
        Ok(start.map_or(0, before).min(end)..end)
    }
}

/// A capture zone that changed to a team, and the players whose capture counter
/// rose in the same packet.
#[derive(Debug, Clone, PartialEq)]
pub struct Capture {
    pub at: PacketProvenance,
    pub zone: ObjectiveId,
    pub team: Team,
    /// Players of the team whose [`Stat::CaptureZone`] rose in this packet. The
    /// counter names no zone. Empty if nobody was credited, as for a team without
    /// recorded statistics.
    pub credited: Arc<[PlayerId]>,
    /// Another zone changed to the same team in this packet, so the credits can
    /// belong to it.
    pub ambiguous: bool,
    /// Credits can be missing: the timeline ended before, a counter rose for a player
    /// without a known team or across a missing part, or the account at any slot was
    /// not recorded again since one.
    pub incomplete: bool,
}

impl Players<'_> {
    /// The recorded captures, if the mission was requested. No position is used,
    /// and a player in the zone without a credit is not listed.
    pub fn captures(&self) -> Option<Vec<Capture>> {
        let mission = self.report().mission.as_ref()?;
        let gaps = self.report().part_gaps.iter().filter_map(|gap| gap.next);
        let gaps: Vec<_> = gaps.map(|next| next.stream_packet_index).collect();
        // By packet and team.
        let mut credits = BTreeMap::<(u64, u8), Vec<PlayerId>>::new();
        // Packets in which a counter could have risen for somebody else.
        let mut uncertain = BTreeSet::new();
        for player in self.list() {
            let values = player.statistic(Stat::CaptureZone);
            // Without a record, the list begins with a change.
            if let Some(first) = values.first()
                && (first.value > 0 || player.record.is_none())
            {
                uncertain.insert(first.at.stream_packet_index);
            }
            for step in values.windows(2) {
                let [from, to] = [0, 1].map(|i| step[i].at.stream_packet_index);
                let next = gaps.partition_point(|&gap| gap <= from);
                let crosses = gaps.get(next).is_some_and(|&gap| gap <= to);
                match player.record.and_then(|r| r.team) {
                    _ if step[1].value <= step[0].value => {}
                    Some(team) if !crosses => {
                        credits.entry((to, team)).or_default().push(player.id);
                    }
                    _ => {
                        uncertain.insert(to);
                    }
                }
            }
        }
        let unconfirmed = self.unconfirmed();
        let is_confirmed = |packet: u64| {
            let next = unconfirmed.partition_point(|packets| packets.end <= packet);
            unconfirmed
                .get(next)
                .is_none_or(|packets| packet < packets.start)
        };
        let credits: BTreeMap<_, Arc<[_]>> =
            credits.into_iter().map(|(k, v)| (k, v.into())).collect();
        let zones = mission.objectives.iter();
        let zones = zones.filter(|o| matches!(o.kind, ObjectiveKind::CaptureZone(_)));
        let zones: BTreeSet<_> = zones.map(|o| o.id).collect();
        let ended = self.report().timeline.as_ref().and_then(|t| t.ended);
        let mut changes = BTreeMap::<(u64, u8), usize>::new();
        let mut captures = Vec::new();
        for (zone, change) in mission.owner_changes() {
            let Some(team) = change.value.after.filter(|_| zones.contains(&zone)) else {
                continue;
            };
            let key = (change.at.stream_packet_index, team.0);
            *changes.entry(key).or_default() += 1;
            captures.push(Capture {
                at: change.at,
                zone,
                team,
                credited: credits.get(&key).cloned().unwrap_or_default(),
                ambiguous: false,
                incomplete: uncertain.contains(&key.0)
                    || !is_confirmed(key.0)
                    || ended.is_some_and(|ended| ended.stream_packet_index <= key.0),
            });
        }
        for c in &mut captures {
            c.ambiguous = changes[&(c.at.stream_packet_index, c.team.0)] > 1;
        }
        Some(captures)
    }
}

/// What the recording says about the end of the match. The records are independent
/// of each other. The server's own message with the result is not recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Outcome {
    /// Teams whose last recorded tickets are 0 after a higher value, with the packet.
    /// It can be both. The game also sets the tickets of a team to 0 that cannot
    /// continue. By itself, this is no result.
    pub without_tickets: Vec<(Team, PacketProvenance)>,
    /// The packet of [`MissionEvent::Debriefing`]. In a client recording, the
    /// recorder can have left before the end of the match.
    pub debriefing: Option<PacketProvenance>,
    /// Client recordings only: the recorder's team and whether it won, from the
    /// final results.
    pub recorder: Option<(Team, ResultStatus)>,
    /// How many players of each team got the award [`WIN_AWARD`]. Awards for an
    /// account that was not recorded again since a missing part are not counted.
    pub win_awards: BTreeMap<Team, usize>,
}

/// An award that only players of the winning team get, at the end of the match.
/// Supported by recordings, not by the game's code.
pub const WIN_AWARD: &[u8] = b"hidden_win_streak";

/// Why an [`Outcome`] names no winner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutcomeGap {
    /// No record names a winner.
    NotRecorded,
    /// The records contradict each other.
    Conflict,
}

impl Outcome {
    /// The team that the results or the awards name as the winner. Tickets are not
    /// used. A failure of the recorder's team alone names none, because both teams
    /// can fail.
    pub fn winner(&self) -> Result<Team, OutcomeGap> {
        let result = match self.recorder {
            Some((team, ResultStatus::Success)) => Some(team),
            _ => None,
        };
        let failed = match self.recorder {
            Some((team, ResultStatus::Fail)) => Some(team),
            _ => None,
        };
        let mut named = self.win_awards.keys().copied().chain(result);
        let winner = named.next().ok_or(OutcomeGap::NotRecorded)?;
        match named.any(|other| other != winner) || failed == Some(winner) {
            true => Err(OutcomeGap::Conflict),
            false => Ok(winner),
        }
    }
}

impl Players<'_> {
    /// Collects what the recording says about the end of the match. `results` are
    /// those of [`Report::final_results`]. Results that are not final are not
    /// used. Without [`Report::mission`], tickets and debriefing are absent.
    pub fn outcome(&self, results: Option<&FinalResults>) -> Outcome {
        let report: &Report = self.report();
        let mission = report.mission.as_ref();
        let last = |team| {
            let all: Vec<_> = mission.iter().flat_map(|m| m.tickets(team)).collect();
            let last = all.last().filter(|last| last.value == 0)?;
            let had_some = all.iter().any(|t| t.value > 0);
            had_some.then_some((team, last.at))
        };
        let team_of = |id| {
            let player = self.get(id)?;
            player.record?.team.map(Team)
        };
        let mut winners = BTreeSet::new();
        for event in report.timeline.iter().flat_map(|t| &t.events) {
            let GameplayKind::Award(award) = &event.kind else {
                continue;
            };
            let slot = award.player.and_then(|p| u16::try_from(p).ok());
            if let (Some(WIN_AWARD), Some(slot), None) =
                (award.award.as_deref(), slot, event.repeat_of)
            {
                let packet = event.at.stream_packet_index;
                let slot = crate::PlayerSlot(slot);
                if let Ok(player) = self.at(slot, Moment::Packet(packet)) {
                    winners.insert(player.id);
                }
            }
        }
        let mut win_awards = BTreeMap::new();
        for team in winners.into_iter().filter_map(team_of) {
            *win_awards.entry(team).or_default() += 1;
        }
        let recorder = report.recorder.and_then(|slot| {
            let status = results.filter(|r| r.is_final)?.status?;
            // A recorder does not change its slot.
            let id = self.of_slot(slot).last()?.id;
            Some((team_of(id)?, status))
        });
        let debriefing = mission.and_then(|m| {
            let mut events = m.events.iter();
            events.find(|e| e.value == MissionEvent::Debriefing)
        });
        Outcome {
            without_tickets: Team::BOTH.into_iter().filter_map(last).collect(),
            debriefing: debriefing.map(|e| e.at),
            recorder,
            win_awards,
        }
    }
}

/// The last recorded value of each variable, for changes.
#[derive(Debug, Default, Clone)]
struct Latest {
    owner: Option<Option<Team>>,
    progress: Option<i8>,
    capturing: Option<Option<Team>>,
    integrity: Option<f32>,
    flags: Option<ZoneFlags>,
    active: Option<bool>,
    status: Option<ObjectiveStatus>,
}

#[derive(Debug, Default, Clone, Copy)]
struct TeamLatest {
    tickets: Option<u16>,
    zone_score: Option<u16>,
    team_score: Option<f32>,
}

/// The mission while the recording is walked.
#[derive(Debug)]
pub(crate) struct State {
    out: Mission,
    /// The highest clock so far.
    highest_ms: Option<u32>,
    /// The objective at each index, as a place in `out.objectives`.
    live: BTreeMap<(ObjectiveClass, u16), usize>,
    /// How many objectives an index had.
    occurrences: BTreeMap<(ObjectiveClass, u16), u32>,
    /// By place of the objective.
    latest: Vec<Latest>,
    teams: BTreeMap<Team, TeamLatest>,
    session: Option<SessionState>,
    time_left: Option<u16>,
    areas: BTreeMap<u16, Observation<Arc<Area>>>,
    left: bool,
    used: usize,
    limit: usize,
    budget: Budget,
}

/// An event with its clock and its place in the joins.
const EVENT_BYTES: usize = 2 * size_of::<Observation<MissionEvent>>()
    + size_of::<(usize, u32)>()
    + size_of::<(usize, Option<u32>)>()
    + JOINED_BYTES;
/// An objective without its name, with what is kept by its place and index.
const OBJECTIVE_BYTES: usize = 2 * (size_of::<Objective>() + size_of::<Latest>())
    + map_entry::<(ObjectiveClass, u16), usize>()
    + map_entry::<(ObjectiveClass, u16), u32>();
/// An area where it is known and at one zone.
const AREA_BYTES: usize = 4 * size_of::<Observation<Arc<Area>>>() + size_of::<Area>();

/// A value that a record carries for an objective.
pub(crate) enum Value {
    Owner(i32),
    Progress(i8),
    Capturing(i8),
    Integrity(f32),
    Flags(u16),
    Active(bool),
    Status(ObjectiveStatus),
}

/// 0 is no team.
fn side(raw: i32) -> Option<Option<Team>> {
    let raw = u8::try_from(raw).ok()?;
    Some((raw != 0).then_some(Team(raw)))
}

/// Replaces the last value and returns the change, if there is one.
fn change<T: Copy + PartialEq>(last: &mut Option<T>, after: T) -> Option<Change<T>> {
    let before = last.replace(after);
    (before != Some(after)).then_some(Change { before, after })
}

impl State {
    pub(crate) fn new(setup: MissionSetup, limit: usize, budget: Budget) -> Self {
        Self {
            out: Mission {
                setup,
                objectives: Vec::new(),
                events: Vec::new(),
                unresolved: 0,
                omitted: 0,
                ended: None,
                decode_errors: 0,
                clock: Clock::default(),
                clocked: 0,
                clocks: Vec::new(),
                untimed: Vec::new(),
            },
            highest_ms: None,
            live: BTreeMap::new(),
            occurrences: BTreeMap::new(),
            latest: Vec::new(),
            teams: BTreeMap::new(),
            session: None,
            time_left: None,
            areas: BTreeMap::new(),
            left: false,
            used: 0,
            limit,
            budget,
        }
    }

    /// Counts retained values against the limit, and their bytes against the budget.
    fn admit(&mut self, cost: usize, bytes: usize, at: PacketProvenance) -> bool {
        let used = self.used.saturating_add(cost);
        let fits = self.out.ended.is_none() && used <= self.limit && self.budget.take(bytes);
        if fits {
            self.used = used;
        } else {
            self.out.omitted += 1;
            self.out.ended.get_or_insert(at);
        }
        fits
    }

    fn push(&mut self, value: MissionEvent, first: bool, at: PacketProvenance) {
        if self.admit(1, EVENT_BYTES, at) {
            self.out.events.push(Observation {
                value,
                at,
                provenance: match first {
                    true => Provenance::Observed,
                    false => Provenance::Reconstructed,
                },
            });
        }
    }

    fn changed<T>(
        &mut self,
        change: Option<Change<T>>,
        event: impl FnOnce(Change<T>) -> MissionEvent,
        at: PacketProvenance,
    ) {
        if let Some(change) = change {
            let first = change.before.is_none();
            self.push(event(change), first, at);
        }
    }

    /// Ends everything at a missing part.
    pub(crate) fn lose(&mut self) {
        self.live.clear();
        self.teams.clear();
        self.areas.clear();
        (self.session, self.time_left) = (None, None);
    }

    /// The clock of a packet, after its events. An event belongs to the lowest
    /// clock in or after its packet, because from then on it is known.
    pub(crate) fn tick(&mut self, ms: u32) {
        self.note_untimed();
        self.highest_ms = self.highest_ms.max(Some(ms));
        let out = &mut self.out;
        let mut first = out.clocked;
        while let Some(&(start, clock)) = out.clocks.last()
            && clock > ms
        {
            first = start;
            out.clocks.pop();
        }
        out.clocked = out.events.len() + usize::from(out.ended.is_some());
        if first < out.clocked && out.clocks.last().is_none_or(|last| last.1 != ms) {
            out.clocks.push((first, ms));
        }
    }

    /// Keeps where a run of events without a clock begins that came since the last one.
    fn note_untimed(&mut self) {
        let out = &mut self.out;
        let first = out.events.get(out.clocked).map(|e| e.at);
        let is_new = out.clocked <= out.events.len();
        let first = first.or(out.ended.filter(|_| is_new));
        if first.is_some_and(|at| replay_time(at).is_none()) {
            out.untimed.push((out.clocked, self.highest_ms));
        }
    }

    pub(crate) fn error(&mut self) {
        self.out.decode_errors += 1;
    }

    pub(crate) fn session(&mut self, state: u8, at: PacketProvenance) {
        let change = change(&mut self.session, SessionState::from_wire(state));
        self.changed(change, MissionEvent::Session, at);
    }

    pub(crate) fn time_left(&mut self, seconds: u16, at: PacketProvenance) {
        let change = change(&mut self.time_left, seconds);
        self.changed(change, MissionEvent::TimeLeft, at);
    }

    pub(crate) fn tickets(&mut self, team: Team, tickets: u16, at: PacketProvenance) {
        let last = &mut self.teams.entry(team).or_default().tickets;
        let change = change(last, tickets);
        self.changed(change, |c| MissionEvent::Tickets(team, c), at);
    }

    pub(crate) fn zone_score(&mut self, team: Team, score: u16, at: PacketProvenance) {
        let last = &mut self.teams.entry(team).or_default().zone_score;
        let change = change(last, score);
        self.changed(change, |c| MissionEvent::ZoneScore(team, c), at);
    }

    pub(crate) fn team_score(&mut self, team: Team, score: f32, at: PacketProvenance) {
        if !score.is_finite() {
            return self.error();
        }
        let last = &mut self.teams.entry(team).or_default().team_score;
        let change = change(last, score);
        self.changed(change, |c| MissionEvent::TeamScore(team, c), at);
    }

    /// The server sends it to each client.
    pub(crate) fn debriefing(&mut self, at: PacketProvenance) {
        if !std::mem::replace(&mut self.left, true) {
            self.push(MissionEvent::Debriefing, true, at);
        }
    }

    pub(crate) fn zone_reset(&mut self, index: u16, at: PacketProvenance) {
        match self.live.get(&(ObjectiveClass::Zone, index)) {
            Some(&i) => {
                let id = self.out.objectives[i].id;
                self.push(MissionEvent::ZoneReset(id), true, at);
            }
            None => self.out.unresolved += 1,
        }
    }

    /// The parser's type of the zone at an index, which selects its variables.
    pub(crate) fn zone_type(&self, index: u16) -> Option<u8> {
        let &i = self.live.get(&(ObjectiveClass::Zone, index))?;
        match self.out.objectives.get(i)?.kind {
            ObjectiveKind::BombingZone(_) => Some(0),
            ObjectiveKind::CaptureZone(_) => Some(1),
            ObjectiveKind::OtherZone("RearmZone", _) => Some(2),
            ObjectiveKind::OtherZone("ExitZone", _) => Some(3),
            ObjectiveKind::OtherZone(..) => Some(4),
            _ => None,
        }
    }

    /// A variable that needs the type of its zone, which was not defined or has
    /// another type than the variables belong to.
    pub(crate) fn untyped(&mut self, index: u16) {
        match self.live.contains_key(&(ObjectiveClass::Zone, index)) {
            true => self.error(),
            false => self.out.unresolved += 1,
        }
    }

    pub(crate) fn area(&mut self, index: u16, area: Area, at: PacketProvenance) {
        let bytes = AREA_BYTES + size_of_val(&*area.corners);
        if self.areas.get(&index).is_some_and(|a| *a.value == area)
            || !self.admit(1 + area.corners.len(), bytes, at)
        {
            return;
        }
        let area = Observation::observed(Arc::new(area), at);
        let zones = (ObjectiveClass::Zone, 0)..=(ObjectiveClass::Zone, u16::MAX);
        let zones: Vec<_> = self.live.range(zones).map(|(_, &i)| i).collect();
        let mut changed = Vec::new();
        for i in zones {
            let of_zone = self.out.objectives[i].kind.zone_area();
            if of_zone.is_none_or(|zone| zone.index != index) || !self.admit(1, AREA_BYTES, at) {
                continue;
            }
            let objective = &mut self.out.objectives[i];
            if let Some(zone) = objective.kind.zone_area_mut() {
                if !zone.shapes.is_empty() {
                    changed.push(objective.id);
                }
                zone.shapes.push(area.clone());
            }
        }
        self.areas.insert(index, area);
        for id in changed {
            self.push(MissionEvent::AreaChanged(id), false, at);
        }
    }

    /// The area of a zone that is defined now.
    pub(crate) fn zone_area(&self, index: u16) -> ZoneArea {
        ZoneArea {
            index,
            shapes: self.areas.get(&index).cloned().into_iter().collect(),
        }
    }

    /// A definition with the values that it carries. A repeated one gives only the
    /// values, another one a new objective.
    pub(crate) fn define(
        &mut self,
        class: ObjectiveClass,
        index: u16,
        kind: ObjectiveKind,
        values: impl IntoIterator<Item = Value>,
        at: PacketProvenance,
    ) {
        let known = self.live.get(&(class, index));
        let same = known.is_some_and(|&i| same_kind(&self.out.objectives[i].kind, &kind));
        if !same {
            let shapes = kind.zone_area().map_or(0, |zone| zone.shapes.len());
            let bytes = OBJECTIVE_BYTES + kind.text_bytes() + shapes * AREA_BYTES;
            if !self.admit(1 + shapes, bytes, at) {
                // Values without this definition belong to no known objective.
                self.live.remove(&(class, index));
                return;
            }
            let next = self.occurrences.entry((class, index)).or_default();
            let id = ObjectiveId {
                class,
                index,
                occurrence: *next,
            };
            *next += 1;
            self.live.insert((class, index), self.out.objectives.len());
            self.latest.push(Latest::default());
            self.out.objectives.push(Objective {
                id,
                created: at,
                kind,
            });
            self.push(MissionEvent::Defined(id), true, at);
        }
        for value in values {
            self.value(class, index, value, at);
        }
    }

    pub(crate) fn value(
        &mut self,
        class: ObjectiveClass,
        index: u16,
        value: Value,
        at: PacketProvenance,
    ) {
        use MissionEvent as E;
        let Some(&i) = self.live.get(&(class, index)) else {
            // The definition can be among the omitted ones.
            match self.out.ended {
                Some(_) => self.out.omitted += 1,
                None => self.out.unresolved += 1,
            }
            return;
        };
        let (id, last) = (self.out.objectives[i].id, &mut self.latest[i]);
        match value {
            Value::Owner(raw) => match side(raw) {
                Some(team) => {
                    let change = change(&mut last.owner, team);
                    self.changed(change, |c| E::Owner(id, c), at);
                }
                None => self.error(),
            },
            Value::Capturing(raw) => match side(raw.into()) {
                Some(team) => {
                    let change = change(&mut last.capturing, team);
                    self.changed(change, |c| E::Capturing(id, c), at);
                }
                None => self.error(),
            },
            Value::Progress(percent) => {
                let change = change(&mut last.progress, percent);
                self.changed(change, |c| E::Progress(id, c), at);
            }
            Value::Integrity(share) if share.is_finite() => {
                let change = change(&mut last.integrity, share);
                self.changed(change, |c| E::Integrity(id, c), at);
            }
            Value::Integrity(_) => self.error(),
            Value::Flags(bits) => {
                let change = change(&mut last.flags, ZoneFlags(bits));
                self.changed(change, |c| E::Flags(id, c), at);
            }
            Value::Active(active) => {
                let change = change(&mut last.active, active);
                self.changed(change, |c| E::Active(id, c), at);
            }
            Value::Status(status) => {
                let change = change(&mut last.status, status);
                self.changed(change, |c| E::Status(id, c), at);
            }
        }
    }

    pub(crate) fn finish(mut self, clock: &Clock) -> Mission {
        self.note_untimed();
        Mission {
            clock: clock.clone(),
            ..self.out
        }
    }
}

/// Whether two definitions are of one objective. The areas of a zone can change.
fn same_kind(a: &ObjectiveKind, b: &ObjectiveKind) -> bool {
    use ObjectiveKind as K;
    match (a, b) {
        (K::CaptureZone(a), K::CaptureZone(b)) | (K::BombingZone(a), K::BombingZone(b)) => {
            a.index == b.index
        }
        (K::OtherZone(name, a), K::OtherZone(other, b)) => name == other && a.index == b.index,
        _ => a == b,
    }
}
