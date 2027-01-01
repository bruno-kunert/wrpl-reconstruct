//! Recorded client camera poses and camera-list transitions
//! ([`crate::Options::max_client_camera_samples`]).
//!
//! Available **only in client recordings**: `0xD043` and `0xD045` do not
//! appear in server recordings (exception: server recordings can emit `0xD044`
//! with the `0xFFFFFFFF` clear sentinel, recorded as `None` in
//! [`ClientCamera::mode_changes`]).
//!
//! Client recordings write one local-player camera stream on `0x5803`:
//! - `0xD043` ([`wrpl::mpi::ReplayCameraState`], ~24 Hz): world-space camera
//!   orientation quaternion (`+Z` forward, `+Y` up, `+X` side), world-axis
//!   offset from the reference entity, vehicle-local arm offset, projection
//!   scale `wk = 1 / tan(angle / 2)`, world-space aim/look unit vector, and
//!   external entity-attachment flag + [`EntityId`].
//! - `0xD044` ([`wrpl::mpi::ReplayNoticeKind::StateWord`], on change): active
//!   slot index into the client's mission- and build-dependent camera list.
//! - `0xD045` ([`wrpl::mpi::ReplayLocalPlayer`]): recorded local player slot
//!   and initial hero unit index.
//!
//! This stream is a separate data source from server-only controller views
//! (`0xF0CC`, [`crate::weapons::View`]), with different semantics, and is kept
//! separate from vehicle orientation ([`crate::Pose::orientation`]) and
//! weapon/turret aim ([`crate::weapons::Turret`]). Nothing is interpolated and
//! no value is carried across a missing part.

use wrpl::ecs::EntityId;
use wrpl::mpi::{ReplayCameraState, ReplayLocalPlayer};
use wrpl::recording::PacketProvenance;

use crate::budget::Budget;
use crate::clock::{Clock, TimeGap};
use crate::state::{Episode, Moment, Observation, PlayerSlot, UnitIndex, UnitState, Untimed};

/// Recorded client camera stream of a recording.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct ClientCamera {
    /// Local player bindings (`0xD045`) in packet order. Normally one entry in
    /// a client recording, empty in server recordings.
    pub local_players: Vec<Observation<LocalPlayerBinding>>,
    /// Active camera-list slot index transitions (`0xD044`) in packet order.
    ///
    /// Indices address the client's mission- and build-dependent camera list
    /// rather than a fixed cross-version enum (observed slot numbers shift
    /// between `0x18C2D` and `0x18C37`). `Some(index)` marks an active slot and
    /// `None` marks a `0xFFFFFFFF` (`-1`) clear sentinel.
    pub mode_changes: Vec<Observation<Option<u32>>>,
    /// Recorded camera poses (`0xD043`) in packet order.
    pub samples: Vec<Observation<CameraSample>>,
    /// Records beyond [`crate::Options::max_client_camera_samples`] or
    /// [`crate::Options::max_retained_bytes`].
    pub omitted: u64,
    /// Packet of the first omitted record. All lists end there.
    pub ended: Option<PacketProvenance>,
    /// `0x5803` camera/mode/local-player records that failed to decode.
    pub decode_errors: u64,
    clock: Clock,
}

/// Recorded local-player binding from `0x5803 / 0xD045`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct LocalPlayerBinding {
    /// Validated player slot when `local_player_no` fits [`PlayerSlot`].
    pub player_slot: Option<PlayerSlot>,
    /// Validated 11-bit unit index when `local_unit_index` fits [`UnitIndex`].
    pub unit_index: Option<UnitIndex>,
    /// Raw field 1 (`local_player_no`, `i32` LE).
    pub raw_player_no: Option<i32>,
    /// Raw field 2 (`local_unit_index`, `i32` LE; `0` when absent at send time).
    pub raw_unit_index: Option<i32>,
}

/// Established reference entity for [`CameraSample::world_offset`] at a packet.
///
/// Episode identity (`Episode { entity, first_packet }`) prevents conflating a
/// reused wire [`EntityId`] across respawns or destroyed entities.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CameraReference {
    /// `flag_6` is clear and the recording's local player has an established
    /// live vehicle episode that is not known dead at this packet.
    ///
    /// Note that in killcam or spectator modes before death/removal is
    /// reflected, `world_offset` can still reflect a large offset from this
    /// vehicle or another camera target; inspect [`CameraSample::camera_index`]
    /// and [`CameraSample::world_offset`] magnitude as needed.
    Hero(Episode),
    /// `flag_6` is clear and the local player's vehicle episode is still in
    /// ECS, but its recorded [`UnitState`] is dead/destroyed (for example
    /// during crash cam, killcam, or spectator transitions). Treated as
    /// ambiguous for [`CameraSample::world_position`].
    HeroNonAlive { episode: Episode, state: UnitState },
    /// `flag_6` is set (`Some(true)`) and names a non-zero external entity
    /// whose live ECS episode (vehicle, projectile, or other live entity,
    /// independent of [`crate::Options::max_projectile_samples`]) is
    /// established at this packet.
    Attached(Episode),
    /// `flag_6` is set (`Some(true)`), but the external entity is zero
    /// (`EntityId(0)`), not live at this packet, or already removed. Never
    /// substitute the hero vehicle's position.
    AttachedUnresolved(Option<EntityId>),
    /// Either `flag_6` was omitted in the wire packet (`None`), or `flag_6` is
    /// clear (`Some(false)`) with no established live vehicle episode for the
    /// local player at this packet (before spawn, after removal, during a
    /// respawn gap, or after a missing part).
    Unavailable,
}

impl CameraReference {
    /// Returns the unambiguous active reference episode (`Hero` or `Attached`),
    /// or `None` when the reference is unavailable, non-alive, or unresolved.
    pub const fn episode(self) -> Option<Episode> {
        match self {
            Self::Hero(ep) | Self::Attached(ep) => Some(ep),
            Self::HeroNonAlive { .. } | Self::AttachedUnresolved(_) | Self::Unavailable => None,
        }
    }
}

/// One recorded client camera snapshot (`0x5803 / 0xD043`).
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct CameraSample {
    /// World-space camera orientation quaternion `[x, y, z, w]` (`+Z` forward,
    /// `+Y` up, `+X` side). Kept distinct from vehicle orientation and aim.
    pub rotation: Option<[f32; 4]>,
    /// World-axis camera offset in meters relative to the reference entity
    /// (`cam_world_pos - ref_world_pos`).
    pub world_offset: Option<[f32; 3]>,
    /// Camera arm offset in meters in the reference vehicle's local body frame
    /// (`-X` behind, `+Y` above; `[0, 0, 0]` in fixed optic/sight modes).
    pub local_offset: Option<[f32; 3]>,
    /// Camera projection scale `wk = 1 / tan(angle / 2)` (`scalar_3`).
    pub projection_scale: Option<f32>,
    /// World-space unit aim/look direction (`vector_5`, `[1, 0, 0]` when inactive).
    pub aim_direction: Option<[f32; 3]>,
    /// Resolved reference entity for [`Self::world_offset`] at this packet.
    pub reference: CameraReference,
    /// Latest `0xD044` camera-list slot index observed at or before this packet
    /// in the same continuous part.
    pub camera_index: Option<u32>,
}

impl CameraSample {
    /// World-space camera forward unit vector (`R * [0, 0, 1]`), or `None` if
    /// [`Self::rotation`] is absent, non-finite, or degenerate.
    pub fn forward(&self) -> Option<[f32; 3]> {
        self.as_wire().forward()
    }

    /// World-space camera up unit vector (`R * [0, 1, 0]`), or `None` if
    /// [`Self::rotation`] is absent, non-finite, or degenerate.
    pub fn up(&self) -> Option<[f32; 3]> {
        self.as_wire().up()
    }

    /// World-space camera side unit vector (`R * [1, 0, 0]`, proper basis with
    /// `dot(right × up, forward) = +1`), or `None` if [`Self::rotation`] is
    /// absent, non-finite, or degenerate.
    pub fn right(&self) -> Option<[f32; 3]> {
        self.as_wire().right()
    }

    /// Camera angle in degrees (`2 * atan(1 / projection_scale)`), or `None`
    /// if [`Self::projection_scale`] is absent, non-finite, or `<= 0.0`.
    ///
    /// Whether this angle represents horizontal, vertical, or aspect-normalized
    /// reference FOV across different display aspect ratios is unresolved.
    pub fn fov_degrees(&self) -> Option<f32> {
        self.as_wire().fov_degrees()
    }

    /// Unambiguous active reference episode (`Hero` or `Attached`), or `None`
    /// when the reference is unavailable, dead/non-alive, or unresolved.
    pub const fn reference_episode(&self) -> Option<Episode> {
        self.reference.episode()
    }

    /// Derives world-space camera position (`reference_position + world_offset`)
    /// only when [`Self::reference`] resolves to an unambiguous active episode
    /// matching `reference_episode`.
    ///
    /// Returns `None` if [`Self::reference_episode`] is `None` (unavailable,
    /// non-alive hero, or unresolved external entity), if it does not equal
    /// `reference_episode` (preventing cross-vehicle or reused-ID errors), if
    /// [`Self::world_offset`] is absent, or if either vector contains
    /// non-finite coordinates. Nothing is interpolated here.
    pub fn world_position(
        &self,
        reference_episode: Episode,
        reference_position: [f32; 3],
    ) -> Option<[f32; 3]> {
        if self.reference_episode() != Some(reference_episode) {
            return None;
        }
        let offset = self.world_offset?;
        if !reference_position.iter().all(|v| v.is_finite())
            || !offset.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let pos = [
            reference_position[0] + offset[0],
            reference_position[1] + offset[1],
            reference_position[2] + offset[2],
        ];
        pos.iter().all(|v| v.is_finite()).then_some(pos)
    }

    fn as_wire(&self) -> ReplayCameraState<'static> {
        ReplayCameraState {
            rotation: self.rotation,
            vector_2: self.world_offset,
            scalar_3: self.projection_scale,
            vector_4: self.local_offset,
            vector_5: self.aim_direction,
            flag_6: None,
            entity: None,
            other: Vec::new(),
        }
    }
}

/// Why no client camera state is known at a moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum CameraGap {
    /// The reconstruction was made with [`crate::Options::max_client_camera_samples`] == 0.
    NotRequested,
    /// No record was observed up to the moment. Server recordings have none.
    NotObserved,
    /// A limit ended the camera stream before the moment ([`ClientCamera::ended`]).
    Ended,
    /// A missing part lies at the moment or between the latest record and the moment.
    MissingPart,
    /// The requested time is after the highest observed packet clock.
    AfterEnd,
    /// The packet clock does not identify a unique point (clock regression or untimed packet).
    Untimed,
}

impl From<Untimed> for CameraGap {
    fn from(_: Untimed) -> Self {
        Self::Untimed
    }
}

impl From<TimeGap> for CameraGap {
    fn from(gap: TimeGap) -> Self {
        match gap {
            TimeGap::MissingPart => Self::MissingPart,
            TimeGap::Regressed => Self::Untimed,
        }
    }
}

impl ClientCamera {
    /// Latest recorded camera pose at a moment, however old it is
    /// ([`Observation::freshness`]).
    ///
    /// Refuses regressed or untimed moments ([`CameraGap::Untimed`]), missing
    /// parts between the observation and the moment ([`CameraGap::MissingPart`]),
    /// moments at or after truncation ([`CameraGap::Ended`]), and times past
    /// the highest observed clock ([`CameraGap::AfterEnd`]).
    pub fn at(&self, at: Moment) -> Result<&Observation<CameraSample>, CameraGap> {
        self.lookup(&self.samples, at)
    }

    /// Latest recorded `0xD044` camera-list slot index at a moment (`Some(index)`
    /// when active, `None` after an `0xFFFFFFFF` clear sentinel).
    pub fn mode_at(&self, at: Moment) -> Result<&Observation<Option<u32>>, CameraGap> {
        self.lookup(&self.mode_changes, at)
    }

    fn lookup<'a, T>(
        &self,
        list: &'a [Observation<T>],
        at: Moment,
    ) -> Result<&'a Observation<T>, CameraGap> {
        self.clock.check(at)?;
        if let Moment::Time(ms) = at
            && self.clock.highest_ms.is_none_or(|highest| ms > highest)
        {
            return Err(CameraGap::AfterEnd);
        }
        // Cap the visible prefix at the first missing part strictly after `at`
        // so untimed packets in a resumed part cannot poison pre-gap lookups.
        let until = self
            .clock
            .gaps
            .iter()
            .find(|gap| at.is_before(gap))
            .and_then(|gap| gap.next)
            .map(|next| next.stream_packet_index);
        if let Some(ended) = self.ended
            && until.is_none_or(|limit| ended.stream_packet_index < limit)
            && at.includes(ended)?
        {
            return Err(CameraGap::Ended);
        }
        let visible = match until {
            Some(limit) => {
                &list[..list.partition_point(|item| item.at.stream_packet_index < limit)]
            }
            None => list,
        };
        let Some(obs) = at.latest(visible, |item| Some(item.at))? else {
            if self.clock.entered_ms.is_some()
                || !self.clock.gaps.iter().all(|gap| at.is_before(gap))
            {
                return Err(CameraGap::MissingPart);
            }
            return Err(CameraGap::NotObserved);
        };
        if self.clock.gaps.iter().any(|gap| {
            gap.next
                .is_some_and(|next| next.stream_packet_index > obs.at.stream_packet_index)
                && !at.is_before(gap)
        }) {
            return Err(CameraGap::MissingPart);
        }
        Ok(obs)
    }
}

#[derive(Debug)]
pub(crate) struct State {
    out: ClientCamera,
    header_recorder: Option<PlayerSlot>,
    current_local_player: Option<PlayerSlot>,
    current_camera_index: Option<u32>,
    used: usize,
    limit: usize,
    budget: Budget,
}

impl State {
    pub(crate) fn new(limit: usize, budget: Budget, header_recorder: Option<PlayerSlot>) -> Self {
        Self {
            out: ClientCamera::default(),
            header_recorder,
            current_local_player: None,
            current_camera_index: None,
            used: 0,
            limit,
            budget,
        }
    }

    pub(crate) fn lose(&mut self) {
        self.current_camera_index = None;
        self.current_local_player = None;
    }

    pub(crate) fn local_player_slot(&self) -> Option<PlayerSlot> {
        self.current_local_player.or(self.header_recorder)
    }

    pub(crate) fn local_player(&mut self, msg: &ReplayLocalPlayer<'_>, at: PacketProvenance) {
        let player_slot = msg
            .local_player_no
            .and_then(|raw| u16::try_from(raw).ok())
            .map(PlayerSlot);
        let unit_index = msg
            .local_unit_index
            .and_then(|raw| u16::try_from(raw).ok())
            .and_then(UnitIndex::new);
        if player_slot.is_some() {
            self.current_local_player = player_slot;
        }
        let binding = LocalPlayerBinding {
            player_slot,
            unit_index,
            raw_player_no: msg.local_player_no,
            raw_unit_index: msg.local_unit_index,
        };
        if self.can_keep(at)
            && self.budget.push(
                &mut self.out.local_players,
                Observation::observed(binding, at),
                0,
            )
        {
            self.used += 1;
        } else {
            self.omit(at);
        }
    }

    pub(crate) fn mode(&mut self, camera_index: u32, at: PacketProvenance) {
        let value = (camera_index != u32::MAX).then_some(camera_index);
        self.current_camera_index = value;
        if self.can_keep(at)
            && self.budget.push(
                &mut self.out.mode_changes,
                Observation::observed(value, at),
                0,
            )
        {
            self.used += 1;
        } else {
            self.omit(at);
        }
    }

    pub(crate) fn sample(
        &mut self,
        wire: &ReplayCameraState<'_>,
        reference: CameraReference,
        at: PacketProvenance,
    ) {
        let sample = CameraSample {
            rotation: wire.rotation,
            world_offset: wire.vector_2,
            local_offset: wire.vector_4,
            projection_scale: wire.scalar_3,
            aim_direction: wire.vector_5,
            reference,
            camera_index: self.current_camera_index,
        };
        if self.can_keep(at)
            && self
                .budget
                .push(&mut self.out.samples, Observation::observed(sample, at), 0)
        {
            self.used += 1;
        } else {
            self.omit(at);
        }
    }

    pub(crate) fn error(&mut self) {
        self.out.decode_errors += 1;
    }

    pub(crate) fn finish(mut self, clock: &Clock) -> ClientCamera {
        self.out.clock = clock.clone();
        self.out
    }

    fn can_keep(&self, _at: PacketProvenance) -> bool {
        self.out.ended.is_none() && self.used < self.limit
    }

    fn omit(&mut self, at: PacketProvenance) {
        self.out.ended.get_or_insert(at);
        self.out.omitted += 1;
    }
}
