//! Reconstructed state and its vocabulary: observations, identities, vehicles,
//! events, motion and diagnostics. The rules that produce it are in `world`.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use crate::PartGap;
use crate::clock::{Clock, TimeGap};
use wrpl::ecs::EntityId;
use wrpl::recording::{PacketProvenance, TimestampOrigin};
use wrpl::{aircraft, ground_sync};

/// The replay packet clock, not the header wall clock or a payload tick.
/// The part-initial default zero is not a recorded time.
pub fn replay_time(at: PacketProvenance) -> Option<u32> {
    (at.timestamp_origin != TimestampOrigin::InitialPartDefault).then_some(at.time_ms)
}

/// How a value was obtained. Nothing is inferred or interpolated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provenance {
    /// Decoded from one complete record.
    Observed,
    /// Recovered from a delta, a registry join or two recorded snapshots.
    Reconstructed,
}

/// A moment of a recording, for lookups of a state. If the packet clock goes back over
/// a time ([`crate::Report::regressed_times`]), only a packet names one state then.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    /// After this packet.
    Packet(u64),
    /// After the last packet with a clock up to this time in milliseconds. A
    /// change in a packet without a clock can leave the value open.
    /// [`crate::Report::world_at`] includes it, and the mission knows it from the next
    /// clock on.
    /// [`crate::Report::resolve`] gives one packet for all lookups.
    Time(u32),
}

/// A packet without a clock can be before or after a time.
pub(crate) struct Untimed;

impl Moment {
    /// Whether a packet is up to this moment.
    pub(crate) fn includes(self, at: PacketProvenance) -> Result<bool, Untimed> {
        match self {
            Self::Packet(packet) => Ok(at.stream_packet_index <= packet),
            Self::Time(time) => replay_time(at).map(|ms| ms <= time).ok_or(Untimed),
        }
    }

    /// Whether the clock goes back over this time, so that it is before some packets and
    /// also after them.
    pub(crate) fn is_regressed(self, ranges: &[Range<u32>]) -> bool {
        let Self::Time(time) = self else {
            return false;
        };
        let next = ranges.partition_point(|times| times.end <= time);
        ranges.get(next).is_some_and(|times| times.start <= time)
    }

    /// The last of some values in packet order up to this moment. A value without
    /// a packet (`of`) is from before the first one.
    pub(crate) fn latest<T>(
        self,
        values: &[T],
        of: impl Fn(&T) -> Option<PacketProvenance>,
    ) -> Result<Option<&T>, Untimed> {
        let is_past = |value: &T| of(value).map_or(Ok(true), |at| self.includes(at));
        let includes = |value: &T| is_past(value).unwrap_or(false);
        let next = match self {
            Self::Packet(_) => values.partition_point(includes),
            Self::Time(_) => values.iter().rposition(includes).map_or(0, |i| i + 1),
        };
        if let Some(later) = values.get(next) {
            is_past(later)?;
        }
        Ok(next.checked_sub(1).map(|i| &values[i]))
    }

    /// Whether this is before a missing part and not also a time after it.
    pub(crate) fn is_before(self, gap: &PartGap) -> bool {
        match self {
            Self::Packet(packet) => gap.next.is_none_or(|at| packet < at.stream_packet_index),
            Self::Time(time) => {
                gap.last_ms.is_some_and(|last| time <= last)
                    && gap.lowest_ms.is_none_or(|next| time < next)
            }
        }
    }

    /// Whether this is a time in a missing part, or one from the lowest clock after it
    /// up to the highest one before.
    pub(crate) fn is_in_gap(self, gap: &PartGap) -> bool {
        let Self::Time(time) = self else {
            return false;
        };
        match gap.lowest_ms.is_some_and(|next| next <= time) {
            true => gap.highest_ms.is_some_and(|highest| time <= highest),
            false => gap.last_ms.is_none_or(|last| last < time),
        }
    }
}

/// Up to where the observations of one vehicle are known, for lookups by moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Extent {
    ended: Option<PacketProvenance>,
    clock: Clock,
    /// The first missing part since the creation.
    lost: Option<PartGap>,
}

/// Why the latest observation up to a moment need not be the latest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ExtentGap {
    MissingPart,
    Untimed,
    Removed,
    Ended,
}

impl From<TimeGap> for ExtentGap {
    fn from(gap: TimeGap) -> Self {
        match gap {
            TimeGap::MissingPart => Self::MissingPart,
            TimeGap::Regressed => Self::Untimed,
        }
    }
}

impl From<Untimed> for ExtentGap {
    fn from(_: Untimed) -> Self {
        Self::Untimed
    }
}

impl Extent {
    pub(crate) fn new(episode: Episode, ended: Option<PacketProvenance>, clock: &Clock) -> Self {
        let after = |at: PacketProvenance| at.stream_packet_index <= episode.first_packet;
        let first = clock
            .gaps
            .partition_point(|gap| gap.next.is_some_and(after));
        Self {
            ended,
            clock: clock.clone(),
            lost: clock.gaps.get(first).copied(),
        }
    }

    /// Whether the latest observation up to a moment is known to be the latest.
    pub(crate) fn known_at(
        &self,
        at: Moment,
        removed: Option<PacketProvenance>,
    ) -> Result<(), ExtentGap> {
        if self.lost.is_some_and(|gap| !at.is_before(&gap)) {
            return Err(ExtentGap::MissingPart);
        }
        self.clock.check(at)?;
        for (last, gap) in [
            (removed, ExtentGap::Removed),
            (self.ended, ExtentGap::Ended),
        ] {
            if let Some(last) = last
                && at.includes(last)?
            {
                return Err(gap);
            }
        }
        Ok(())
    }
}

/// A value with the packet that supplied it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Observation<T> {
    pub value: T,
    pub at: PacketProvenance,
    pub provenance: Provenance,
}

impl<T> Observation<T> {
    pub(crate) fn observed(value: T, at: PacketProvenance) -> Self {
        Self {
            value,
            at,
            provenance: Provenance::Observed,
        }
    }

    /// Converts the value and keeps its source.
    pub fn map<U>(self, f: impl FnOnce(T) -> U) -> Observation<U> {
        Observation {
            value: f(self.value),
            at: self.at,
            provenance: self.provenance,
        }
    }

    /// Packet clock of the observing packet, if it has one.
    pub fn time_ms(&self) -> Option<u32> {
        replay_time(self.at)
    }

    /// How old this retained value is at an exact-prefix cutoff. A value is
    /// never newer than a cutoff that includes it.
    pub fn freshness(&self, cutoff_ms: u32) -> Freshness {
        match self.time_ms() {
            None => Freshness::Untimed,
            Some(t) if t >= cutoff_ms => Freshness::AtCutoff,
            Some(t) => Freshness::LastKnown {
                age_ms: cutoff_ms - t,
            },
        }
    }
}

/// Recency of a retained value relative to a requested cutoff. An unavailable
/// value is `None` and has no freshness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Freshness {
    /// Recorded in a packet at the cutoff time.
    AtCutoff,
    /// Recorded earlier and not replaced since. No value is propagated.
    LastKnown { age_ms: u32 },
    /// Recorded in a packet without a replay clock.
    Untimed,
}

/// Session-local wire slot, not a person, account, or occupancy interval.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlayerSlot(pub u16);

/// Main unit-table index, not an ECS slot or a tagged MPI reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UnitIndex(u16);

impl UnitIndex {
    pub fn new(value: u16) -> Option<Self> {
        (value < 0x7ff).then_some(Self(value))
    }

    pub fn get(self) -> u16 {
        self.0
    }
}

/// One observed visibility episode within a recording. Even the full wire
/// ECS ID can be reused after removal. `first_packet` is the stream ordinal
/// of this creation, not a replay time or a recording-global identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Episode {
    pub entity: EntityId,
    pub first_packet: u64,
}

/// `INDEX:GENERATION@FIRST_PACKET`.
impl fmt::Display for Episode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (index, generation) = (self.entity.index(), self.entity.generation());
        write!(f, "{index}:{generation}@{}", self.first_packet)
    }
}

/// Why a full ECS ID names no live episode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntityGap {
    /// No entity of this ECS slot was created so far.
    NotObserved,
    /// The slot's latest entity had this ID and was removed.
    Removed,
    /// The slot's latest entity had another generation.
    DifferentGeneration,
    /// After a seek entry or a missing part only: no generation of the ECS slot
    /// was created or removed since then. The entity may have been live before,
    /// may be created later, or may never be replicated. The recording does not say
    /// which.
    BeforeEntry,
}

/// A recorded type-2 aircraft body, not the pose the receiver applied.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AircraftState {
    pub position: [f32; 3],
    pub orientation: aircraft::PackedOrientation,
    pub velocity: aircraft::PackedVelocity,
}

/// Wire carrier, not recorder type. A client recording can contain both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroundSource {
    F074,
    F073,
}

/// A recorded ground-motion sample, not the pose the receiver applied. The
/// optional pose block of the record is not kept. The parser returns it in
/// [`ground_sync::Motion::poses`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GroundState {
    pub source: GroundSource,
    pub mission_seconds: f32,
    /// The full version byte carried by the sender, not receiver state.
    pub unit_version: u8,
    /// Packed positions are not absolute heights. The level datum is absent.
    pub position: ground_sync::Position,
    pub rotation: ground_sync::Rotation,
    pub velocity: ground_sync::Velocity,
}

/// A recorded motion sample of either carrier family.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Motion {
    /// Type-2 aircraft body.
    Aircraft(AircraftState),
    /// `0xF074` or `0xF073` ground state. See [`GroundState::source`].
    Ground(GroundState),
}

/// Reference of [`Pose::position`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PositionFrame {
    Absolute,
    /// `y` lacks the level's height datum, which the recording omits.
    DatumRelativeHeight,
}

/// Common units of a [`Motion`] sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pose {
    /// Metres, `y` up.
    pub position: [f32; 3],
    pub frame: PositionFrame,
    /// Quaternion `(x, y, z, w)`.
    pub orientation: [f32; 4],
    /// Metres per second.
    pub velocity: [f32; 3],
}

impl Motion {
    pub fn pose(&self) -> Pose {
        match self {
            Self::Aircraft(a) => Pose {
                position: a.position,
                frame: PositionFrame::Absolute,
                orientation: a.orientation.euler().quaternion(),
                velocity: a.velocity.vector(),
            },
            Self::Ground(g) => {
                let (frame, position) = match g.position {
                    ground_sync::Position::Absolute(p) => (PositionFrame::Absolute, p),
                    // `packed_meters` is `None` only for absolute positions.
                    ground_sync::Position::Packed(_) => (
                        PositionFrame::DatumRelativeHeight,
                        g.position.packed_meters().unwrap_or([f32::NAN; 3]),
                    ),
                };
                Pose {
                    position,
                    frame,
                    orientation: g.rotation.quaternion(),
                    velocity: g.velocity.mps(),
                }
            }
        }
    }
}

/// The latest observations for one vehicle inside a live ECS episode. Missing
/// fields are not defaults. Motion is last observed, not propagated.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Vehicle {
    pub unit_index: Option<Observation<UnitIndex>>,
    pub unit_type: Option<Observation<u8>>,
    /// `-1` is an explicit no-owner observation. Other raw values are kept.
    pub owner_slot: Option<Observation<i32>>,
    /// Whether the owner's current unit was this unit when the UnitStorage was
    /// gathered. This is a claim as of its observation, not live state. A
    /// later UnitStorage would replace or withdraw it, but every validated
    /// recording delivers UnitStorage only with the creation.
    pub is_owner_current: Option<Observation<bool>>,
    /// Reflected `unitState`, independent of ECS removal. The optional low
    /// byte in UnitStorage does not initialize it.
    pub state: Option<Observation<UnitState>>,
    /// UnitStorage field 4, the unit version when the UnitStorage was
    /// gathered. Not the receiver's current version. Ground states can carry a
    /// different one ([`GroundState::unit_version`]).
    pub unit_version: Option<Observation<u8>>,
    pub aircraft: Option<Observation<AircraftState>>,
    pub ground_f074: Option<Observation<GroundState>>,
    pub ground_f073: Option<Observation<GroundState>>,
}

impl Vehicle {
    /// The latest sample of each motion carrier. Carriers are not merged,
    /// because their histories are independent.
    pub fn motion(&self) -> impl Iterator<Item = Observation<Motion>> {
        [
            self.aircraft.map(|o| o.map(Motion::Aircraft)),
            self.ground_f074.map(|o| o.map(Motion::Ground)),
            self.ground_f073.map(|o| o.map(Motion::Ground)),
        ]
        .into_iter()
        .flatten()
    }

    /// Takes a sample as the latest of its carrier.
    pub(crate) fn observe(&mut self, sample: Observation<Motion>) {
        match sample.value {
            Motion::Aircraft(state) => self.aircraft = Some(sample.map(|_| state)),
            Motion::Ground(state) => {
                let latest = match state.source {
                    GroundSource::F074 => &mut self.ground_f074,
                    GroundSource::F073 => &mut self.ground_f073,
                };
                *latest = Some(sample.map(|_| state));
            }
        }
    }
}

/// What UnitStorage says about one vehicle episode. It outlives the episode,
/// so it also describes vehicles that no requested [`WorldState`] contains.
/// The fields are the latest valid values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VehicleInfo {
    pub episode: Episode,
    /// The latest UnitStorage of the episode.
    pub at: PacketProvenance,
    pub unit_type: Option<u8>,
    /// UnitStorage field 6, the native model path as recorded, such as
    /// `wheeled_vehicles/germ_sdKfz_25`. Not a display name, and not
    /// necessarily UTF-8.
    pub model: Option<Arc<[u8]>>,
    /// The owner claim, as in [`Vehicle::owner_slot`].
    pub owner_slot: Option<i32>,
}

/// Longest retained [`VehicleInfo::model`]. A longer one is dropped and counts
/// [`Issue::ModelTooLong`].
pub const MODEL_MAX_BYTES: usize = 256;

/// The game's `UnitState` enum. A dead state does not end the ECS episode, the
/// vehicle's ownership or a player's current association. A destroyed vehicle
/// can remain visible, keep receiving motion and change back to
/// [`UnitState::Alive`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum UnitState {
    Alive,
    ReadyToDie,
    Dead,
    Destroyed,
    Exploded,
    /// A value outside the native enum.
    Unknown(u16),
}

impl UnitState {
    pub fn from_wire(value: u16) -> Self {
        match value {
            0 => Self::Alive,
            1 => Self::ReadyToDie,
            2 => Self::Dead,
            3 => Self::Destroyed,
            4 => Self::Exploded,
            other => Self::Unknown(other),
        }
    }

    /// The recorded word. Inverse of [`Self::from_wire`].
    pub fn wire(self) -> u16 {
        match self {
            Self::Alive => 0,
            Self::ReadyToDie => 1,
            Self::Dead => 2,
            Self::Destroyed => 3,
            Self::Exploded => 4,
            Self::Unknown(other) => other,
        }
    }

    /// The game runs its death handling when the value changes from below 2
    /// to 2 or more (unsigned). Unknown values meet this threshold without a
    /// known meaning.
    pub fn is_dead(self) -> bool {
        self.wire() >= 2
    }
}

/// How an ECS removal relates to the vehicle's last observed state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RemovalState {
    Alive,
    Dead,
    NoState,
}

/// Why a player-side reference has no corroborated current vehicle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssociationGap {
    /// The reference named no live entity when it was observed.
    EntityAtObservation(EntityGap),
    /// The referenced episode has ended.
    EpisodeEnded,
    /// The entity is not known to be a vehicle.
    MissingUnitStorage,
    /// The vehicle has no owner claim.
    MissingOwner,
    /// The vehicle's owner claim names another slot.
    DifferentOwner,
    /// The vehicle does not claim to be its owner's current one.
    CurrentNotConfirmed,
}

/// Latest bidirectional current-unit evidence, not an inferred account join.
///
/// A nonempty player reference is pinned to the live episode visible when it
/// was observed. Later reuse of the ID cannot turn an old reference into a new
/// association. A reference to a full ID never created so far stays pending,
/// and the first later creation of exactly that ID binds it. A reference to an
/// earlier-created, ended ID is never rebound. A bound reference still needs
/// the vehicle-side owner and current claims.
///
/// A seek entry never binds a pending reference. A full ID without an episode
/// since the entry may name an entity removed before it, and a later creation
/// may reuse that ID ([`Issue::ReferenceIdentityBeforeEntry`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Association {
    Cleared,
    Resolved(Episode),
    Unresolved(AssociationGap),
}

/// How the player side relates to a vehicle-side current-owner claim. Only
/// packet order is compared. No association is inferred from the owner slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CurrentClaim {
    /// The owner's player-side reference resolves to this episode.
    Matched,
    /// The owner's latest player-side reference was observed after the claim
    /// and does not resolve to this episode.
    Superseded,
    /// The owner slot has not supplied a player-side reference.
    Unreferenced,
    /// The player side disagrees without being newer than the claim.
    Conflicting,
}

/// A lifecycle, ownership or reference transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum EventKind {
    EntityCreated(Episode),
    EntityRemoved(Episode),
    VehicleIdentified(Episode),
    UnitIndexChanged {
        episode: Episode,
        index: Option<UnitIndex>,
    },
    OwnerClaimChanged {
        episode: Episode,
        owner_slot: Option<i32>,
        current: Option<bool>,
    },
    OwnedUnitObserved {
        slot: PlayerSlot,
        entity: EntityId,
        episode: Option<Episode>,
    },
    /// A pending player reference bound to the creation of exactly its full ID.
    OwnedUnitBound {
        slot: PlayerSlot,
        episode: Episode,
    },
    /// Every observed change of the reflected `unitState`, including the
    /// first observation.
    UnitStatusObserved {
        episode: Episode,
        state: UnitState,
    },
    /// The observed state changed from alive (below 2) to dead. This is the
    /// packet that reported the change, not the physical death instant. A
    /// vehicle first observed dead has no death event. One episode can die
    /// again after a [`Self::VehicleRevived`]. Not evidence of a player's
    /// death: mission units and units deployed by a player die as well.
    VehicleDied {
        episode: Episode,
        state: UnitState,
    },
    /// The observed state changed from dead back to alive in the same
    /// episode. It can come with a
    /// [`crate::timeline::GameplayKind::UnitRespawned`] at the same packet
    /// clock: 33 of 33 measured in server recordings, 1 of 15 in client ones.
    VehicleRevived {
        episode: Episode,
        state: UnitState,
    },
    /// The ECS episode of a vehicle ended. Removal is visibility, not death.
    /// `state` is the last observed lifecycle state.
    VehicleRemoved {
        episode: Episode,
        state: RemovalState,
    },
}

/// A transition with its source packet.
pub type Event = Observation<EventKind>;

impl EventKind {
    /// The vehicle or entity episode this event concerns, if any.
    pub fn episode(&self) -> Option<Episode> {
        match *self {
            Self::EntityCreated(e) | Self::EntityRemoved(e) | Self::VehicleIdentified(e) => Some(e),
            Self::UnitIndexChanged { episode, .. }
            | Self::OwnerClaimChanged { episode, .. }
            | Self::OwnedUnitBound { episode, .. }
            | Self::UnitStatusObserved { episode, .. }
            | Self::VehicleDied { episode, .. }
            | Self::VehicleRevived { episode, .. }
            | Self::VehicleRemoved { episode, .. } => Some(episode),
            Self::OwnedUnitObserved { episode, .. } => episode,
        }
    }

    /// The full ECS ID this event names, including a player reference to an
    /// entity that is not live.
    pub fn entity(&self) -> Option<EntityId> {
        match *self {
            Self::OwnedUnitObserved { entity, .. } => (entity.0 != 0).then_some(entity),
            _ => self.episode().map(|e| e.entity),
        }
    }

    /// The session-local player slot of a player-side reference event.
    pub fn player_slot(&self) -> Option<PlayerSlot> {
        match *self {
            Self::OwnedUnitObserved { slot, .. } | Self::OwnedUnitBound { slot, .. } => Some(slot),
            _ => None,
        }
    }
}

/// Counted reconstruction steps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Metric {
    EntityCreated,
    EntityRemoved,
    EntityRemovedAcrossParts,
    VehicleIdentified,
    /// A UnitStorage value applied to an already identified vehicle.
    VehicleStorageUpdated,
    VehicleRemoved,
    VehicleRemovedAlive,
    VehicleRemovedDead,
    VehicleRemovedWithoutState,
    UnitBindingChanged,
    OwnerClaimChanged,
    PlayerRefCleared,
    PlayerRefResolved,
    PlayerRefUnresolved,
    PlayerRefBoundOnCreation,
    UnitStatusChanged,
    VehicleDied,
    VehicleRevived,
    VehicleFirstObservedDead,
    /// Seek entry only: a reflected `unitState` retained by full ECS ID
    /// because no identified vehicle can receive it ([`UnattachedStatus`]).
    UnattachedStatusObserved,
    /// Seek entry only: removal of a full ID with no episode since the entry,
    /// i.e. of an entity created before it.
    PreEntryEntityRemoved,
    Type2Record,
    AircraftNoBody,
    AircraftSampleResolved,
    AircraftSampleUnresolved,
    GroundRecordF074,
    GroundRecordF073,
    GroundNoPayload,
    GroundNoMotion,
    GroundSampleResolved,
    GroundSampleUnresolved,
}

/// Counted gaps, conflicts and undecodable input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Issue {
    AfterPartBoundary,
    ClockRegression,
    UntimedStatePacket,
    EcsDecode,
    EcsConstruction,
    EcsComponent,
    MissingMessageClasses,
    MpiEnvelope,
    MpiDecode,
    ReflectionDecode,
    ReflectionReference,
    AircraftDecode,
    GroundDecode,
    MissingGroundBase,
    MissingGroundHeightDatum,
    DuplicateEntityCreation,
    ConcurrentEntityGenerations,
    UnobservedRemoval,
    EntityNotObserved,
    EntityRemoved,
    EntityGenerationMismatch,
    /// A UnitStorage without a unit index, and none known before.
    MissingUnitIndex,
    /// A unit index outside the table.
    InvalidUnitIndex,
    /// A UnitStorage field that is present but does not decode.
    MalformedUnitIndex,
    MalformedUnitType,
    MalformedOwnerSlot,
    MalformedOwnerCurrent,
    MalformedUnitVersion,
    /// A model path longer than [`MODEL_MAX_BYTES`].
    ModelTooLong,
    /// A record addressed an index that no live vehicle has.
    UnitIndexUnbound,
    /// Several live vehicles have the index.
    UnitIndexAmbiguous,
    MissingUnitStorage,
    UnknownOwnerSlot,
    MissingOwner,
    PlayerOwnerDisagrees,
    PlayerCurrentNotConfirmed,
    /// After a seek entry or a missing part, as the following ones: a reference to
    /// a full ID with no episode since then ([`EntityGap::BeforeEntry`]).
    EntityBeforeEntry,
    /// An ECS construction or replication block was not
    /// decoded. Its template and component definitions may predate the entry,
    /// and the wire distinguishes a definition from a reference only by the
    /// receiver's registry size, which the snapshot does not carry. After a missing
    /// part, only templates from before it are decoded.
    EcsRegistryBeforeEntry,
    /// A motion sample's unit index has no binding observed
    /// since the entry (bindings come from UnitStorage, see
    /// [`Issue::EcsRegistryBeforeEntry`]).
    UnitIndexBeforeEntry,
    /// A ground delta's base sequence is not in the history accumulated since the
    /// entry.
    GroundBaseBeforeEntry,
    /// A full ID that a player reference named without an
    /// episode since the entry was created. The reference may name an
    /// entity from before the entry whose ID is now reused, so it is not
    /// bound. Its association keeps the gap from its observation
    /// ([`EntityGap::BeforeEntry`], or [`EntityGap::DifferentGeneration`]
    /// after another generation of the slot appeared). Counted per reference.
    ReferenceIdentityBeforeEntry,
}

/// Occurrences of an [`Issue`] and its first packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssueCount {
    pub count: u64,
    pub first: PacketProvenance,
}

/// Diagnostics of one pass. They cover missing context and omitted output.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub metrics: BTreeMap<Metric, u64>,
    /// One example per issue. Counts are occurrences.
    pub issues: BTreeMap<Issue, IssueCount>,
    pub omitted_events: u64,
    /// Resolved motion samples not retained in tracks beyond the point cap.
    pub omitted_track_points: u64,
    /// Vehicle episodes without a [`VehicleInfo`], beyond
    /// [`crate::Options::max_entities`].
    pub omitted_vehicles: u64,
}

/// What a state was reconstructed from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateScope {
    /// Chronological traversal from part 0, the reference reconstruction.
    FromStart,
    /// Only what the seek snapshot `anchor_part` and the packets after it
    /// supply. Entities, vehicles, unit bindings, templates and ground delta
    /// bases from before the entry are absent, so this is never the complete
    /// world at its cutoff. See [`crate::reconstruct_from_seek`].
    SinceSeekEntry { anchor_part: u16 },
    /// Only what `part` and the packets after it supply, because the links between
    /// the parts leave one out before it ([`crate::Report::part_gaps`]). Entities,
    /// vehicles, unit bindings and player references from before it can have
    /// ended, changed or been reused, so none is kept.
    SinceMissingPart { part: u16 },
}

/// Counts over a [`WorldState`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Summary {
    /// Counts below cover only this scope.
    pub scope: StateScope,
    /// The last packet clock read. If the clock went back before, an earlier one can be
    /// higher.
    pub through_ms: Option<u32>,
    pub live_entities: usize,
    pub live_vehicles: usize,
    pub vehicles_with_aircraft: usize,
    pub vehicles_with_ground: usize,
    pub vehicles_without_motion: usize,
    /// Live vehicles by last observed [`UnitState`]. Dead vehicles still exist.
    pub vehicles_alive: usize,
    pub vehicles_dead: usize,
    pub vehicles_without_state: usize,
    /// Slots observed in the scoped `ownedUnitRef` field, not roster size.
    pub player_slots: usize,
    pub resolved_associations: usize,
    /// Nonempty player-side references without a corroborated current unit.
    pub unresolved_associations: usize,
    /// Vehicle-side current-owner claims not corroborated by the player side,
    /// by [`CurrentClaim`]. A disagreement can be counted in both directions.
    /// Do not sum these with unresolved player-side references.
    pub superseded_current_claims: usize,
    pub unreferenced_current_claims: usize,
    pub conflicting_current_claims: usize,
}

/// A live ECS episode.
#[derive(Debug, Clone, PartialEq)]
pub struct EntityState {
    pub episode: Episode,
    pub created: PacketProvenance,
    /// `None` until a UnitStorage identifies the entity as a vehicle.
    /// Boxed because most live entities are not vehicles.
    pub vehicle: Option<Box<Vehicle>>,
    /// `None` unless the UnitStorage claims to be its valid owner slot's
    /// current unit.
    pub current_claim: Option<CurrentClaim>,
}

/// A player's current-unit evidence.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PlayerState {
    pub slot: PlayerSlot,
    /// The recorded reference. Zero is a clear, not a vehicle ID. Use
    /// `association` for the episode it names. The raw ID can be reused.
    pub owned_unit: Observation<EntityId>,
    pub association: Association,
}

/// Seek entry only: the latest reflected `unitState` of a full ECS ID that no
/// identified vehicle can receive. `episode` is the episode opened since the
/// entry, if one is live. Otherwise the ID was referenced without an episode
/// since the entry and may belong to an entity created before it. The status
/// is not attached to UnitStorage, a unit index or motion.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnattachedStatus {
    pub entity: EntityId,
    pub episode: Option<Episode>,
    pub state: Observation<UnitState>,
}

/// World state after a packet prefix: every entity whose ECS episode is open,
/// the players' current-unit evidence and their associations. An entity
/// missing here was not observed live at this point. That does not mean it was
/// absent from the game. Entities are never synthesized from unit updates,
/// player references or the results table.
#[derive(Debug, Clone, PartialEq)]
pub struct WorldState {
    pub summary: Summary,
    /// Sorted by full ECS ID.
    pub entities: Vec<EntityState>,
    /// Sorted by slot.
    pub players: Vec<PlayerState>,
    /// Seek entry only, sorted by full ECS ID. Always empty for ordinary
    /// traversal.
    pub unattached: Vec<UnattachedStatus>,
}

impl WorldState {
    pub fn entity(&self, id: EntityId) -> Option<&EntityState> {
        self.entities
            .binary_search_by_key(&id, |e| e.episode.entity)
            .ok()
            .map(|i| &self.entities[i])
    }

    /// `None` if the slot has not supplied an owned-unit field.
    pub fn player(&self, slot: PlayerSlot) -> Option<&PlayerState> {
        self.players
            .binary_search_by_key(&slot, |p| p.slot)
            .ok()
            .map(|i| &self.players[i])
    }

    /// Live vehicles with their entity state.
    pub fn vehicles(&self) -> impl Iterator<Item = (&EntityState, &Vehicle)> {
        self.entities
            .iter()
            .filter_map(|e| Some((e, e.vehicle.as_deref()?)))
    }
}

/// One recorded motion sample of a vehicle, from the packet that carried it.
/// Points are never interpolated or synthesized. An episode's points are in
/// packet order and each carrier keeps its own history.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackPoint {
    pub at: PacketProvenance,
    /// `Reconstructed` for a ground state recovered from a delta.
    pub provenance: Provenance,
    /// The unit-table index the record addressed.
    pub unit_index: UnitIndex,
    pub motion: Motion,
}

impl TrackPoint {
    /// Packet clock of the sample, if it has one.
    pub fn time_ms(&self) -> Option<u32> {
        replay_time(self.at)
    }
}

/// Recorded motion of one vehicle episode.
#[derive(Debug, Clone, PartialEq)]
pub struct Track {
    pub episode: Episode,
    pub points: Vec<TrackPoint>,
}
