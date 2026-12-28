//! Offline state reconstruction for WRPL recordings.
//!
//! [`reconstruct`] walks a recording in chronological order from part 0 and
//! returns a [`Report`]. This traversal is the reference.
//! [`reconstruct_from_seek`] enters at a server seek snapshot instead and is
//! partial by construction. [`wrpl`] decodes the wire. This crate applies the
//! decoded observations and never claims a complete world, infers a cause or
//! interpolates a value.
//!
//! | Question | Request | Answer |
//! |---|---|---|
//! | World at a time | [`Options::snapshot_times_ms`] | [`Report::snapshots`] |
//! | World at a packet boundary | [`Options::boundaries`] | [`Report::boundaries`] |
//! | Counts at a time | [`Options::summary_times_ms`] | [`Report::summaries`] |
//! | World at the end | always | [`Report::final_state`] |
//! | Entity identity and lifecycle | [`Options::max_events`] | [`Report::events`], [`Report::entity_history`] |
//! | Vehicle model, type and owner | always | [`Report::vehicles`], [`Report::vehicle`] |
//! | Player and vehicle association | always | [`WorldState::player`], [`Report::player_history`] |
//! | Movement | [`Options::max_track_points`] | [`Report::tracks`] |
//! | Turret angles, firing and sensor targets | [`Options::max_weapon_observations`] | [`Report::weapons`] |
//! | Projectile trajectories | [`Options::max_projectile_samples`] | [`Report::projectiles`] |
//! | Launches, hits and explosions with their vehicles and projectiles | the two options above and the timeline | [`Report::combat`] |
//! | Tickets, zones, airfields, tasks and the phases of the match | [`Options::max_mission_events`] | [`Report::mission`] |
//! | Captures with the credited players, and the result of the match | the timeline and the mission | [`players::Players::captures`], [`players::Players::outcome`] |
//! | Gameplay, damage, names, chat and statistics | [`Options::max_timeline_events`] | [`Report::timeline`] |
//! | History of one player | the timeline, and the options whose records it should hold | [`combat::Combat::players`] |
//! | Final results | always | [`Report::final_results`] |
//! | Missing context | always | [`Report::reached_end`], [`Report::coverage`], [`Report::is_partial`] |
//!
//! ```no_run
//! use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
//! use wrpl_reconstruct::{Options, reconstruct};
//!
//! let recording = Recording::from_paths(["0000.wrpl", "0001.wrpl"], Limits::default())?;
//! let options = Options {
//!     snapshot_times_ms: vec![60_000],
//!     ..Options::default()
//! };
//! let report = reconstruct(&recording, options)?;
//! if let Some(state) = &report.snapshots[0].state {
//!     println!("{} live vehicles", state.summary.live_vehicles);
//! }
//! # Ok::<(), wrpl_reconstruct::RecordingError>(())
//! ```

pub mod combat;
mod decode;
mod error;
pub mod mission;
pub mod players;
pub mod projectiles;
mod state;
pub mod stats;
pub mod timeline;
pub mod weapons;
mod world;

/// The parser whose types appear in this API. Use it through this re-export.
/// Cargo treats a separate `wrpl` dependency as another crate with other types.
pub use wrpl;

pub use error::RecordingError;
pub use state::{
    AircraftState, Association, AssociationGap, Coverage, CurrentClaim, EntityGap, EntityState,
    Episode, Event, EventKind, Freshness, GroundSource, GroundState, Issue, IssueCount,
    MODEL_MAX_BYTES, Metric, Moment, Motion, Observation, PlayerSlot, PlayerState, Pose,
    PositionFrame, Provenance, RemovalState, StateScope, Summary, Track, TrackPoint,
    UnattachedStatus, UnitIndex, UnitState, Vehicle, VehicleInfo, WorldState, replay_time,
};

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

use wrpl::ecs::EntityId;
use wrpl::recording::{
    BoundaryAnomaly, PacketProvenance, PartRole, PartSource, Recording, StreamCompletion,
    StreamEvent, StreamOutcome,
};
use wrpl::{Error, PacketType, Result};

use world::{Retention, World};

/// Bounds on retained reconstruction state and requested cutoffs. End a literal
/// with `..Options::default()`, because fields can be added.
#[derive(Debug, Clone)]
pub struct Options {
    /// Inclusive packet-clock cutoffs in milliseconds for [`Summary`] counts.
    pub summary_times_ms: Vec<u32>,
    /// Inclusive packet-clock cutoffs for full [`WorldState`] snapshots. Each
    /// snapshot clones the live entity and player state at its cutoff.
    pub snapshot_times_ms: Vec<u32>,
    /// Packet boundaries for full [`WorldState`]s, independent of the clock
    /// and of stream ordinals, so that traversals entered at different parts
    /// can be compared at the same position.
    pub boundaries: Vec<Boundary>,
    /// Limit on entity, player and unattached states cloned across all
    /// snapshots and boundaries. Exceeding it is an error.
    pub max_snapshot_states: usize,
    /// Retain the first this many events. Totals and world state continue after
    /// the cap. Zero disables event retention.
    pub max_events: usize,
    /// Independent limit on simultaneously live entities, on distinct ECS
    /// slots tracked for reference diagnostics and, for a seek entry, on
    /// retained [`UnattachedStatus`]es. Exceeding any is an error. It also caps
    /// [`Report::vehicles`], whose excess is counted in
    /// [`Coverage::omitted_vehicles`].
    pub max_entities: usize,
    /// Retain the first this many resolved motion samples as [`Track`]
    /// points. Later samples still update world state and are counted in
    /// [`Coverage::omitted_track_points`]. Zero disables tracks.
    pub max_track_points: usize,
    /// Retain tracks only for these full ECS IDs (every episode of each).
    /// `None` keeps tracks for every vehicle.
    pub track_entities: Option<BTreeSet<EntityId>>,
    /// Retain the first this many [`timeline::GameplayEvent`]s, and displaced
    /// player records with as many statistics. Later ones are counted in
    /// [`timeline::Timeline`]. With zero, no gameplay message is decoded and
    /// [`Report::timeline`] is `None`. The timeline never changes another
    /// report field or whether the reconstruction succeeds. Its own decode and
    /// limit failures are counted in [`timeline::Timeline::issues`].
    pub max_timeline_events: usize,
    /// Retain the first this many weapon observations ([`weapons::Weapons`]).
    /// Each turret slot of a record counts as one. All lists end at the first that
    /// does not fit. Zero decodes none and leaves [`Report::weapons`] `None`. They
    /// never change another report field or whether the reconstruction succeeds.
    pub max_weapon_observations: usize,
    /// Retain projectiles and the first this many of their observations
    /// ([`projectiles::Projectiles`]). Zero decodes none and leaves
    /// [`Report::projectiles`] `None`. Projectiles never change another report
    /// field or whether the reconstruction succeeds.
    pub max_projectile_samples: usize,
    /// Retain the first this many mission events, objectives and areas
    /// ([`mission::Mission`]). Zero decodes none and leaves [`Report::mission`]
    /// `None`. The mission never changes another report field or whether the
    /// reconstruction succeeds.
    pub max_mission_events: usize,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            summary_times_ms: Vec::new(),
            snapshot_times_ms: Vec::new(),
            boundaries: Vec::new(),
            max_snapshot_states: 262_144,
            max_events: 65_536,
            max_entities: 65_536,
            max_track_points: 0,
            track_entities: None,
            max_timeline_events: 0,
            max_weapon_observations: 0,
            max_projectile_samples: 0,
            max_mission_events: 0,
        }
    }
}

/// Whether a requested cutoff can be located in the observed stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CutoffStatus {
    /// Prefix through every consecutively observed packet at or below the cutoff.
    ObservedPrefix,
    /// A packet that contributed state or a scoped gap has no replay clock.
    /// The included summary is still a wire-order prefix, not an exact cutoff.
    IncludesUntimedPackets,
    /// The recording never reached this cutoff. No state is extrapolated.
    BeyondObservedTime,
    /// The observed prefix has no packet clock.
    NoReplayTime,
    /// The stream ended without a complete ordinary chain at this cutoff.
    IncompleteTail,
    /// The packet clock decreased, so a single inclusive prefix is not defined.
    ClockRegression,
    /// Seek entry only: the cutoff precedes the snapshot's packet clock.
    BeforeEntry,
    /// The cutoff lies between the last clock before a missing part and the first
    /// one after it, or is equal to both ([`Report::part_gaps`]).
    MissingPart,
}

/// A position between two packets of one part. Unlike a clock cutoff or a
/// stream ordinal, it identifies the same position in traversals entered at
/// different parts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Boundary {
    /// Before the first packet of the part.
    PartStart(u16),
    /// After the packet with this zero-based index in the part.
    AfterPacket { part: u16, index: u64 },
    /// After the last packet of the part.
    PartEnd(u16),
}

/// World state at a requested [`Boundary`]. `None` if the traversal did not
/// reach it.
#[derive(Debug, Clone, PartialEq)]
pub struct BoundaryState {
    pub boundary: Boundary,
    pub state: Option<WorldState>,
}

/// How the traversal began.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    /// Part 0, following continuation links: the reference reconstruction.
    Ordinary,
    /// A server seek snapshot, then its continuation links.
    Seek(SeekEntry),
}

/// An entry at a seek snapshot (an even server part `>= 2`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SeekEntry {
    pub anchor_part: u16,
    /// The snapshot's packet clock. Cutoffs before it are
    /// [`CutoffStatus::BeforeEntry`].
    pub time_ms: Option<u32>,
    /// Stream ordinal of the first packet after the snapshot part, if any.
    pub continuation_packet: Option<u64>,
}

/// A place where parts are missing in the middle: a part links to another one than
/// its successor. The successor of a server's part 0 is 1, of an odd part
/// the next odd one and of a seek snapshot the next part. No client recording
/// with several parts is known, so its successor is taken to be the next number. If a
/// client leaves out numbers for another reason, this reports too many gaps, not
/// too few.
///
/// Every state after it has [`StateScope::SinceMissingPart`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartGap {
    pub from_part: u16,
    pub to_part: u16,
    /// The first packet after the gap, if there is one.
    pub next: Option<PacketProvenance>,
    /// The packet clock before the gap.
    pub last_ms: Option<u32>,
    /// The first packet clock after it. It can come later than [`Self::next`].
    pub next_ms: Option<u32>,
    /// The highest clock before it. The clock can go back.
    pub(crate) highest_ms: Option<u32>,
    /// The lowest clock after it.
    pub(crate) lowest_ms: Option<u32>,
}

/// The state at a requested packet-clock cutoff. `state` is `None` when the
/// cutoff cannot be located (see [`CutoffStatus`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cutoff<T> {
    pub requested_ms: u32,
    pub status: CutoffStatus,
    pub state: Option<T>,
}

/// The result of one pass.
///
/// A seek entry's report is partial ([`Report::is_partial`]). Every state in
/// it carries [`StateScope::SinceSeekEntry`] and lacks what the skipped
/// prefix would have supplied.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct Report {
    pub entry: Entry,
    /// The slot of the recording client. `None` for a server.
    pub recorder: Option<PlayerSlot>,
    pub completion: StreamCompletion,
    /// Missing parts between visited ones, in the order of the traversal. A part that
    /// is missing where the links lead ends the traversal instead
    /// ([`StreamCompletion::outcome`]).
    pub part_gaps: Vec<PartGap>,
    pub coverage: Coverage,
    /// One per distinct [`Options::summary_times_ms`], in time order.
    pub summaries: Vec<Cutoff<Summary>>,
    /// One per distinct [`Options::snapshot_times_ms`], in time order.
    pub snapshots: Vec<Cutoff<WorldState>>,
    /// One per distinct requested boundary, in [`Boundary`] order.
    pub boundaries: Vec<BoundaryState>,
    /// State after the last packet, in wire order. It exists even for an
    /// incomplete stream or a regressing clock.
    pub final_state: WorldState,
    /// Semantic events in source-packet order, including ties. An event's
    /// clock may be absent or regress. Its provenance is never rewritten.
    pub events: Vec<Event>,
    /// Every identified vehicle episode, including removed ones, sorted by
    /// episode.
    pub vehicles: Vec<VehicleInfo>,
    /// Recorded motion by vehicle episode, sorted by episode. Empty unless
    /// [`Options::max_track_points`] is set.
    pub tracks: Vec<Track>,
    /// The times over which the clock goes back.
    regressed: Option<Range<u32>>,
    /// Gameplay timeline, if [`Options::max_timeline_events`] requested one.
    pub timeline: Option<timeline::Timeline>,
    /// Weapon observations, if [`Options::max_weapon_observations`] requested
    /// them.
    pub weapons: Option<weapons::Weapons>,
    /// Projectiles, if [`Options::max_projectile_samples`] requested them.
    pub projectiles: Option<projectiles::Projectiles>,
    /// The mission, if [`Options::max_mission_events`] requested it.
    pub mission: Option<mission::Mission>,
}

impl<T> Cutoff<T> {
    /// A regressed clock defines no inclusive prefix, so earlier cutoffs lose
    /// their state too.
    fn withdraw(&mut self) {
        if self.status != CutoffStatus::BeforeEntry {
            self.status = CutoffStatus::ClockRegression;
            self.state = None;
        }
    }
}

/// Withdraws the last cutoff if it has a time that is also after a missing part.
fn hide<T>(cutoffs: &mut [Cutoff<T>], time: u32) {
    if let Some(last) = cutoffs.last_mut()
        && last.requested_ms == time
        && last.status != CutoffStatus::BeforeEntry
    {
        last.status = CutoffStatus::MissingPart;
        last.state = None;
    }
}

impl Report {
    /// Whether this is a complete chronological traversal without anomalies.
    /// Always false for a seek entry, whose state is partial by construction.
    /// See [`Report::visited_stream_is_clean`]. A complete recording can still
    /// have an anomaly, such as a clock regression. To detect a missing
    /// ordinary part, use [`Report::reached_end`].
    pub fn is_clean(&self) -> bool {
        self.entry == Entry::Ordinary && self.visited_stream_is_clean()
    }

    /// Whether the state lacks everything from before a seek snapshot.
    pub fn is_partial(&self) -> bool {
        matches!(self.entry, Entry::Seek(_))
    }

    /// Whether the traversal followed the recording to its end marker without
    /// leaving out an ordinary part after the entry. False when one is missing
    /// ([`Self::part_gaps`]) or the recording stops early. Unread seek snapshots
    /// do not count.
    pub fn reached_end(&self) -> bool {
        self.part_gaps.is_empty() && self.tail_is_complete()
    }

    /// Whether the last packet read is the end of the recording.
    pub(crate) fn tail_is_complete(&self) -> bool {
        let anchor = match self.entry {
            Entry::Ordinary => None,
            Entry::Seek(seek) => Some(seek.anchor_part),
        };
        tail_complete(&self.completion, anchor)
    }

    /// Whether the parts this traversal visited completed without anomalies.
    /// For a seek entry, the ordinary parts before the anchor are unvisited by
    /// design. This says nothing about the state they would have supplied.
    pub fn visited_stream_is_clean(&self) -> bool {
        let done = &self.completion;
        match self.entry {
            Entry::Ordinary => done.is_clean_complete() && self.part_gaps.is_empty(),
            Entry::Seek(_) => {
                self.reached_end()
                    && done.omitted_anomalies == 0
                    && done
                        .anomalies
                        .iter()
                        .all(|a| matches!(a, BoundaryAnomaly::UnvisitedOrdinaryParts { .. }))
            }
        }
    }

    /// The snapshot requested for this cutoff.
    pub fn snapshot(&self, requested_ms: u32) -> Option<&Cutoff<WorldState>> {
        self.snapshots
            .iter()
            .find(|s| s.requested_ms == requested_ms)
    }

    /// Whether a time is before the seek entry, so that nothing was read of it.
    pub(crate) fn is_before_entry(&self, time: u32) -> bool {
        matches!(self.entry, Entry::Seek(seek) if seek.time_ms.is_some_and(|first| time < first))
    }

    /// The model, type and owner of one vehicle episode.
    pub fn vehicle(&self, episode: Episode) -> Option<&VehicleInfo> {
        self.vehicles
            .binary_search_by_key(&episode, |v| v.episode)
            .ok()
            .map(|i| &self.vehicles[i])
    }

    /// The retained track of one episode.
    pub fn track(&self, episode: Episode) -> Option<&Track> {
        self.tracks
            .binary_search_by_key(&episode, |t| t.episode)
            .ok()
            .map(|i| &self.tracks[i])
    }

    /// Tracks of every episode of one full ECS ID, in creation order.
    pub fn tracks_of(&self, entity: EntityId) -> impl Iterator<Item = &Track> {
        self.tracks
            .iter()
            .filter(move |t| t.episode.entity == entity)
    }

    /// Retained events that name this full ECS ID, including player references.
    pub fn entity_history(&self, entity: EntityId) -> impl Iterator<Item = &Event> {
        self.events
            .iter()
            .filter(move |e| e.value.entity() == Some(entity))
    }

    /// Retained player-side reference events of one session-local slot.
    pub fn player_history(&self, slot: PlayerSlot) -> impl Iterator<Item = &Event> {
        self.events
            .iter()
            .filter(move |e| e.value.player_slot() == Some(slot))
    }
}

/// Walk a recording from part 0, carrying wire context and state across linked
/// ordinary parts. Never enters a seek snapshot. Nonfatal coverage gaps are
/// counted in the report. Framing and resource-limit errors stop the pass
/// without a report. Requests beyond the observed packet clock never receive
/// fabricated state.
///
/// Fails with [`Error::UnsupportedLayout`] unless the recording has format
/// `0x18C2D` or `0x18C37`.
pub fn reconstruct<S: PartSource>(
    recording: &Recording<S>,
    options: Options,
) -> std::result::Result<Report, RecordingError> {
    run(recording, options, None)
}

/// Enter at the server seek snapshot `anchor_part` and follow its
/// continuation links, without any earlier part. The ordinary traversal of
/// [`reconstruct`] remains the reference. This one is partial by construction,
/// so [`Report::is_clean`] is false and every [`Summary`] has
/// [`StateScope::SinceSeekEntry`].
///
/// The snapshot carries reflected object state (player `ownedUnitRef`,
/// unit `unitState` and other reflectables), replicas and session state, but
/// no ECS packet, aircraft packet or ground sync. Consequently:
///
/// - Player references and reflected unit lifecycle start at the snapshot.
///   Statuses without an identified vehicle are kept as [`UnattachedStatus`].
/// - Entity episodes exist only for creations after the entry. References to
///   other IDs report [`EntityGap::BeforeEntry`], and a removal of such an ID
///   is counted as [`Metric::PreEntryEntityRemoved`].
/// - A player reference to such an ID is never bound to a later creation of
///   that ID, which may reuse the ID of an entity removed before the entry
///   ([`Issue::ReferenceIdentityBeforeEntry`]). Use
///   [`PlayerState::association`], not a lookup of the raw reference.
/// - No ECS construction or replication block is decoded
///   ([`Issue::EcsRegistryBeforeEntry`]), so no vehicle is identified, no unit
///   index is bound and no association resolves. Motion samples are
///   [`Issue::UnitIndexBeforeEntry`].
/// - Ground histories start empty ([`Issue::GroundBaseBeforeEntry`]).
/// - Weapon observations need a vehicle, so all of them are counted in
///   [`weapons::Weapons::unresolved`].
/// - No projectile is known, so [`projectiles::Projectiles::unattached`] holds
///   every sample and explosion.
///
/// Fails with [`Error::BadLayout`] unless `anchor_part` is one of
/// [`Recording::seek_snapshots`].
pub fn reconstruct_from_seek<S: PartSource>(
    recording: &Recording<S>,
    anchor_part: u16,
    options: Options,
) -> std::result::Result<Report, RecordingError> {
    if recording.part(anchor_part).map(|p| p.role()) != Some(PartRole::SeekSnapshot) {
        return Err(Error::BadLayout("seek entry requires a present seek snapshot part").into());
    }
    run(recording, options, Some(anchor_part))
}

/// Where a pass is, for its error.
#[derive(Default)]
struct Place {
    part: Option<u16>,
    last_packet: Option<PacketProvenance>,
}

fn run<S: PartSource>(
    recording: &Recording<S>,
    options: Options,
    anchor: Option<u16>,
) -> std::result::Result<Report, RecordingError> {
    let mut place = Place::default();
    pass(recording, options, anchor, &mut place).map_err(|cause| RecordingError {
        cause,
        part: place.part,
        last_packet: place.last_packet,
    })
}

fn pass<S: PartSource>(
    recording: &Recording<S>,
    options: Options,
    anchor: Option<u16>,
    place: &mut Place,
) -> Result<Report> {
    let mut decoder = decode::Decoder::new(
        recording.identity().version,
        recording.limits(),
        anchor.is_some(),
    )
    .ok_or(Error::UnsupportedLayout(
        "recording format, supported are 0x18C2D and 0x18C37",
    ))?;
    let mut world = World::new(Retention {
        max_entities: options.max_entities,
        max_events: options.max_events,
        max_track_points: options.max_track_points,
        track_entities: options.track_entities,
    });
    let mut entry = anchor.map(|anchor_part| SeekEntry {
        anchor_part,
        time_ms: None,
        continuation_packet: None,
    });
    if let Some(anchor_part) = anchor {
        world.enter_seek(anchor_part);
    }
    if options.max_timeline_events > 0 {
        world.enable_timeline(options.max_timeline_events);
    }
    if options.max_weapon_observations > 0 {
        world.weapons = Some(weapons::State::new(options.max_weapon_observations));
    }
    if options.max_projectile_samples > 0 {
        world.projectiles = Some(projectiles::State::new(options.max_projectile_samples));
    }
    if options.max_mission_events > 0
        && let Some(first) = recording.parts().next()
    {
        let setup = mission::MissionSetup::new(first.header());
        world.mission = Some(mission::State::new(setup, options.max_mission_events));
    }
    // Cutoff -> (summary requested, snapshot requested).
    let mut cutoffs = BTreeMap::<u32, (bool, bool)>::new();
    for &t in &options.summary_times_ms {
        cutoffs.entry(t).or_default().0 = true;
    }
    for &t in &options.snapshot_times_ms {
        cutoffs.entry(t).or_default().1 = true;
    }
    let mut cutoffs = cutoffs.into_iter().peekable();
    let mut summaries = Vec::new();
    let mut snapshots = Vec::new();
    let mut budget = SnapshotBudget {
        used: 0,
        limit: options.max_snapshot_states,
    };
    let mut boundaries: BTreeMap<Boundary, Option<WorldState>> =
        options.boundaries.iter().map(|&b| (b, None)).collect();
    let mut stream = match anchor {
        None => recording.stream(),
        Some(part) => recording.stream_from(part),
    };
    place.part = Some(anchor.unwrap_or(0));
    let mut clock = None;
    let mut clock_regressed = false;
    // The highest clock so far, and the times over which it goes back.
    let mut highest = 0;
    let mut regressed = None::<Range<u32>>;
    let mut terminated_part = false;
    let mut part_gaps = Vec::<PartGap>::new();
    // Between a missing part and the first clock after it.
    let mut in_gap = false;
    let completion = loop {
        let reached = match stream.next_event()? {
            Some(StreamEvent::PartStart(start)) => {
                decoder.begin_part();
                terminated_part = false;
                Boundary::PartStart(start.part.part_number())
            }
            Some(StreamEvent::Packet(packet)) => {
                let at = packet.provenance;
                place.last_packet = Some(at);
                // Several gaps if a part between them is empty.
                let open = part_gaps.iter_mut().rev();
                for gap in open.take_while(|gap| gap.next.is_none()) {
                    gap.next = Some(at);
                }
                let reached = Boundary::AfterPacket {
                    part: at.part_number,
                    index: at.packet_index_in_part,
                };
                if terminated_part {
                    world.issue(Issue::AfterPartBoundary, at);
                    capture(reached, clock, &world, &mut budget, &mut boundaries)?;
                    continue;
                }
                // Only packets that are applied set the anchor clock.
                if let Some(entry) = &mut entry
                    && entry.continuation_packet.is_none()
                {
                    if at.part_number == entry.anchor_part {
                        entry.time_ms = entry.time_ms.or(replay_time(at));
                    } else {
                        entry.continuation_packet = Some(at.stream_packet_index);
                    }
                }
                let kind = packet.packet.packet_type();
                if let Some(time) = replay_time(at) {
                    if clock.is_some_and(|last| time < last) {
                        world.issue(Issue::ClockRegression, at);
                        clock_regressed = true;
                    }
                    highest = highest.max(time);
                    if time < highest {
                        let from = regressed.map_or(time, |times| times.start.min(time));
                        regressed = Some(from..highest);
                    }
                    while !clock_regressed && cutoffs.peek().is_some_and(|&(t, _)| t < time) {
                        if let Some(cutoff) = cutoffs.next() {
                            let anchor_ms = entry.and_then(|e| e.time_ms);
                            let refused = if anchor_ms.is_some_and(|anchor| cutoff.0 < anchor) {
                                Some(CutoffStatus::BeforeEntry)
                            } else {
                                in_gap.then_some(CutoffStatus::MissingPart)
                            };
                            if let Some(status) = refused {
                                unlocatable(cutoff, status, &mut summaries, &mut snapshots);
                            } else {
                                prefix(
                                    cutoff,
                                    clock,
                                    &world,
                                    &mut budget,
                                    &mut summaries,
                                    &mut snapshots,
                                )?;
                            }
                        }
                    }
                    if in_gap && clock == Some(time) {
                        hide(&mut summaries, time);
                        hide(&mut snapshots, time);
                    }
                    clock = Some(time);
                    if let Some(gap) = part_gaps.last_mut() {
                        gap.lowest_ms = Some(gap.lowest_ms.map_or(time, |low| low.min(time)));
                    }
                    let open = part_gaps.iter_mut().rev();
                    for gap in open.take_while(|gap| gap.next_ms.is_none()) {
                        gap.next_ms = Some(time);
                    }
                    in_gap = false;
                }
                decoder.apply(packet, &mut world)?;
                if let (Some(mission), Some(time)) = (&mut world.mission, replay_time(at)) {
                    mission.tick(time);
                }
                terminated_part =
                    matches!(kind, Some(PacketType::EndMarker | PacketType::NextSegment));
                reached
            }
            Some(StreamEvent::PartEnd(end)) => Boundary::PartEnd(end.part_number),
            Some(StreamEvent::StreamEnd(done)) => break done,
            Some(StreamEvent::Continuation(next)) => {
                place.part = Some(next.to_part);
                let successor = next.expected_server_target;
                let successor = successor.or_else(|| next.from_part.checked_add(1));
                if successor != Some(next.to_part) {
                    while !clock_regressed
                        && let Some(cutoff) = cutoffs.next_if(|&(t, _)| Some(t) <= clock)
                    {
                        prefix(
                            cutoff,
                            clock,
                            &world,
                            &mut budget,
                            &mut summaries,
                            &mut snapshots,
                        )?;
                    }
                    in_gap = true;
                    let last = place.last_packet;
                    let packet = last.map_or(0, |at| at.stream_packet_index + 1);
                    decoder.enter_after_gap();
                    world.enter_after_gap(next.to_part, packet);
                    part_gaps.push(PartGap {
                        from_part: next.from_part,
                        to_part: next.to_part,
                        next: None,
                        last_ms: clock,
                        next_ms: None,
                        highest_ms: clock.map(|_| highest),
                        lowest_ms: None,
                    });
                }
                continue;
            }
            None => {
                return Err(Error::BadLayout(
                    "recording traversal ended without completion",
                ));
            }
        };
        capture(reached, clock, &world, &mut budget, &mut boundaries)?;
    };
    place.part = None;
    if clock_regressed {
        summaries.iter_mut().for_each(Cutoff::withdraw);
        snapshots.iter_mut().for_each(Cutoff::withdraw);
    }
    for cutoff in cutoffs {
        let status = if clock_regressed {
            CutoffStatus::ClockRegression
        } else if clock.is_none() {
            CutoffStatus::NoReplayTime
        } else if Some(cutoff.0) > clock {
            CutoffStatus::BeyondObservedTime
        } else if !tail_complete(&completion, anchor) {
            CutoffStatus::IncompleteTail
        } else {
            prefix(
                cutoff,
                clock,
                &world,
                &mut budget,
                &mut summaries,
                &mut snapshots,
            )?;
            continue;
        };
        unlocatable(cutoff, status, &mut summaries, &mut snapshots);
    }
    let final_state = world.snapshot(clock);
    let mut lowest: Option<u32> = None;
    for gap in part_gaps.iter_mut().rev() {
        lowest = lowest.into_iter().chain(gap.lowest_ms).min();
        gap.lowest_ms = lowest;
    }
    let entered_ms = entry.and_then(|entry| entry.time_ms);
    let output = world.finish(&part_gaps, regressed.as_ref(), entered_ms);
    Ok(Report {
        entry: entry.map_or(Entry::Ordinary, Entry::Seek),
        recorder: u16::try_from(recording.identity().player_no)
            .ok()
            .map(PlayerSlot),
        completion,
        part_gaps,
        coverage: output.coverage,
        summaries,
        snapshots,
        boundaries: boundaries
            .into_iter()
            .map(|(boundary, state)| BoundaryState { boundary, state })
            .collect(),
        final_state,
        events: output.events,
        vehicles: output.vehicles,
        tracks: output.tracks,
        regressed,
        timeline: output.timeline,
        weapons: output.weapons,
        projectiles: output.projectiles,
        mission: output.mission,
    })
}

/// Whether the followed chain reached its end marker with every ordinary part
/// after the entry visited. Ordinary parts before a seek entry are expected
/// to be unvisited.
fn tail_complete(completion: &StreamCompletion, anchor: Option<u16>) -> bool {
    completion.outcome == StreamOutcome::Completed
        && completion
            .unvisited_ordinary_parts
            .iter()
            .all(|&part| anchor.is_some_and(|a| part < a))
}

fn unlocatable(
    (wanted, (summary, snapshot)): (u32, (bool, bool)),
    status: CutoffStatus,
    summaries: &mut Vec<Cutoff<Summary>>,
    snapshots: &mut Vec<Cutoff<WorldState>>,
) {
    if summary {
        summaries.push(Cutoff {
            requested_ms: wanted,
            status,
            state: None,
        });
    }
    if snapshot {
        snapshots.push(Cutoff {
            requested_ms: wanted,
            status,
            state: None,
        });
    }
}

fn capture(
    reached: Boundary,
    clock: Option<u32>,
    world: &World,
    budget: &mut SnapshotBudget,
    boundaries: &mut BTreeMap<Boundary, Option<WorldState>>,
) -> Result<()> {
    if let Some(slot) = boundaries.get_mut(&reached)
        && slot.is_none()
    {
        budget.charge(world)?;
        *slot = Some(world.snapshot(clock));
    }
    Ok(())
}

struct SnapshotBudget {
    used: usize,
    limit: usize,
}

impl SnapshotBudget {
    fn charge(&mut self, world: &World) -> Result<()> {
        let used = self.used.saturating_add(world.state_count());
        if used > self.limit {
            return Err(Error::LimitExceeded {
                what: "reconstruction snapshot states",
                size: used as u64,
                limit: self.limit as u64,
            });
        }
        self.used = used;
        Ok(())
    }
}

fn prefix(
    (wanted, (summary, snapshot)): (u32, (bool, bool)),
    clock: Option<u32>,
    world: &World,
    budget: &mut SnapshotBudget,
    summaries: &mut Vec<Cutoff<Summary>>,
    snapshots: &mut Vec<Cutoff<WorldState>>,
) -> Result<()> {
    let status = if world.has_untimed_state() {
        CutoffStatus::IncludesUntimedPackets
    } else {
        CutoffStatus::ObservedPrefix
    };
    if summary {
        summaries.push(Cutoff {
            requested_ms: wanted,
            status,
            state: Some(world.summary(clock)),
        });
    }
    if snapshot {
        budget.charge(world)?;
        snapshots.push(Cutoff {
            requested_ms: wanted,
            status,
            state: Some(world.snapshot(clock)),
        });
    }
    Ok(())
}
