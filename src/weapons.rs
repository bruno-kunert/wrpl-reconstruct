//! Turret angles, firing, controller views and sensor targets of vehicles
//! ([`crate::Options::max_weapon_observations`]).
//!
//! Every value is as recorded and belongs to the vehicle that was live at its
//! packet. Nothing is interpolated, and no message is joined to another by
//! time, place or direction. See `docs/combat.md` for the evidence.

use std::collections::BTreeMap;
use std::ops::Range;

use wrpl::aircraft::{Target, TargetMode};
use wrpl::ecs::EntityId;
use wrpl::ground_sync::{Rotation, TurretSample, WeaponSlots};
use wrpl::recording::PacketProvenance;
use wrpl::weapon::WeaponKey;

use crate::PartGap;
use crate::combat::OmittedLaunches;
use crate::state::{EntityGap, Episode, GroundSource, Issue, Moment, Observation, Provenance};
use crate::timeline::TargetGap;

/// Number of a weapon in the order in which its vehicle registered them, as
/// `0xF0B1` names it. The recording joins it to no other name of a weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeaponNumber(pub u8);

/// Place of a weapon in its vehicle's list, which is sorted by trigger, as hit
/// contexts name it. It can differ from the [`WeaponNumber`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WeaponPosition(pub u32);

/// Index of a turret slot, the place in [`VehicleWeapons::turrets`]. Several
/// weapons can share a turret.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TurretSlot(pub u8);

/// A trigger group, as in [`WeaponKey::trigger`]. Several weapons can share it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Trigger(pub u16);

/// Weapon observations of a recording.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct Weapons {
    /// Vehicles with at least one observation, sorted by episode.
    pub vehicles: Vec<VehicleWeapons>,
    /// Observations that name no live vehicle at their packet, by reason. They
    /// are not kept and never attached to an earlier or later vehicle.
    pub unresolved: BTreeMap<Issue, u64>,
    /// Observations beyond the limit.
    pub omitted: u64,
    /// The packet of the first of them. All lists end there.
    pub ended: Option<PacketProvenance>,
    /// Launch messages that are in no list.
    pub omitted_launches: Option<OmittedLaunches>,
    /// Messages that did not decode or lack a required field.
    pub decode_errors: u64,
}

impl Weapons {
    pub fn vehicle(&self, episode: Episode) -> Option<&VehicleWeapons> {
        let found = self.vehicles.binary_search_by_key(&episode, |v| v.episode);
        found.ok().map(|i| &self.vehicles[i])
    }
}

/// Observations of one vehicle episode. Every list is in packet order.
#[derive(Debug, Clone, PartialEq)]
pub struct VehicleWeapons {
    pub episode: Episode,
    /// When the entity left the recording.
    pub removed: Option<PacketProvenance>,
    ended: Option<PacketProvenance>,
    /// The times over which the clock goes back.
    regressed: Option<Range<u32>>,
    /// The last missing part before the creation.
    entered: Option<PartGap>,
    /// The first missing part since the creation.
    lost: Option<PartGap>,
    /// Turret angles, from the records that carry the motion of ground
    /// vehicles and ships. They continue after the vehicle's death.
    pub states: Vec<Observation<TurretState>>,
    turrets: Vec<Option<Turret>>,
    pub firings: Vec<Observation<Firing>>,
    /// Only server recordings have any.
    pub views: Vec<Observation<View>>,
    pub targets: Vec<Observation<TargetTrack>>,
}

impl VehicleWeapons {
    /// The firings, with the bullets of one shot together. Such bullets follow
    /// each other with the same time, position and velocity but have different
    /// `props`, as the parts of a fin-stabilised round do.
    pub fn shots(&self) -> impl Iterator<Item = &[Observation<Firing>]> {
        self.firings.chunk_by(|a, b| {
            let start = |f: &Observation<Firing>| match f.value {
                Firing::Bullet {
                    position, velocity, ..
                } => Some((f.time_ms(), position, velocity)),
                _ => None,
            };
            start(a).is_some_and(|a| start(b) == Some(a))
        })
    }

    /// The latest turret state at a moment, however old it is
    /// ([`Observation::freshness`]). `None` once the vehicle is removed, a part is
    /// missing or the lists have ended ([`Weapons::ended`]), as a later state could
    /// be omitted. By time, also `None` if the
    /// clock goes back over it, or if a later state, the removal or the end is
    /// in a packet without one.
    pub fn at(&self, at: Moment) -> Option<&Observation<TurretState>> {
        let is_lost = self.lost.is_some_and(|gap| !at.is_before(&gap))
            || self.entered.is_some_and(|gap| at.is_in_gap(&gap));
        let mut last = [self.removed, self.ended].into_iter().flatten();
        let is_ambiguous = at.is_ambiguous(self.regressed.as_ref());
        if is_ambiguous || is_lost || last.any(|last| at.includes(last).unwrap_or(true)) {
            return None;
        }
        at.latest(&self.states, |state| Some(state.at)).ok()?
    }

    /// The turret slots of one of this vehicle's [`Self::states`]. The place in
    /// the slice is the turret index. `None` is a slot without angles.
    pub fn turrets(&self, state: &TurretState) -> &[Option<Turret>] {
        let first = state.first;
        self.turrets
            .get(first..first + state.count)
            .unwrap_or_default()
    }

    /// One turret slot of a state. `None` without angles.
    pub fn turret(&self, state: &TurretState, slot: TurretSlot) -> Option<Turret> {
        *self.turrets(state).get(usize::from(slot.0))?
    }
}

/// The turret slots of one ground record.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurretState {
    pub source: GroundSource,
    /// The version byte of the record. See [`crate::GroundState::unit_version`].
    pub unit_version: u8,
    /// Hull orientation in the same record.
    pub hull: Option<Rotation>,
    first: usize,
    count: usize,
}

/// Recorded angles of one turret slot.
///
/// They are relative to the turret's mount. For slot 0 of a tank that is the
/// hull. A slot can also be mounted on another turret, as a coaxial gun is, or
/// rest in another direction than forward, as rear turrets of ships do. The
/// recording does not say which, so only slot 0 of a tank has an established
/// world direction ([`TurretAngles::direction`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Turret(TurretSample);

impl Turret {
    /// Largest difference between the current angle and [`Self::current`],
    /// which is truncated towards zero.
    pub const CURRENT_STEP_DEGREES: f32 = 180.0 / 127.0;

    /// Where the sender's turret points.
    pub fn current(self) -> TurretAngles {
        let [yaw_degrees, elevation_degrees] = self.0.angles_degrees();
        TurretAngles {
            yaw_degrees,
            elevation_degrees,
        }
    }

    /// Where the sender's turret is being driven to, in steps of 0.0055°. The
    /// sender limits it to about half a second of travel from the current
    /// angle, so it is not the final aim while the turret still turns.
    pub fn commanded(self) -> TurretAngles {
        let [yaw_degrees, elevation_degrees] = self.0.fine_angles_degrees();
        TurretAngles {
            yaw_degrees,
            elevation_degrees,
        }
    }

    /// The words of the record, with an optional angle of unknown role.
    pub fn raw(self) -> TurretSample {
        self.0
    }
}

/// Angles relative to a turret's mount.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TurretAngles {
    /// Positive from the mount's `+x` towards its `-z`, like a heading.
    pub yaw_degrees: f32,
    /// Positive towards the mount's `+y`.
    pub elevation_degrees: f32,
}

impl TurretAngles {
    /// Unit vector in world axes, for the world orientation `(x, y, z, w)` of
    /// the turret's mount. It is a direction only. The place of the muzzle is
    /// not recorded.
    pub fn direction(self, mount: [f32; 4]) -> [f32; 3] {
        let (yaw_sin, yaw_cos) = self.yaw_degrees.to_radians().sin_cos();
        let (sin, cos) = self.elevation_degrees.to_radians().sin_cos();
        let v = [cos * yaw_cos, sin, -cos * yaw_sin];
        let [x, y, z, w] = mount;
        let cross = |a: [f32; 3], b: [f32; 3]| {
            [
                a[1] * b[2] - a[2] * b[1],
                a[2] * b[0] - a[0] * b[2],
                a[0] * b[1] - a[1] * b[0],
            ]
        };
        let t = cross([x, y, z], v).map(|c| 2.0 * c);
        let u = cross([x, y, z], t);
        std::array::from_fn(|i| v[i] + w * t[i] + u[i])
    }
}

/// A recorded sign of firing. The messages name weapons in different ways, and
/// none of them names a turret slot.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub enum Firing {
    /// One shot of a weapon that fires single shots (`0xF0B1`).
    SingleShot { weapon: WeaponNumber },
    /// A trigger group of a ground vehicle was pressed or released (`0xF01B`,
    /// `0xF01C`). It does not count shots.
    Trigger { trigger: Trigger, pressed: bool },
    /// A bullet or shell appeared (`SpawnBullet`). One shot can have several,
    /// see [`VehicleWeapons::shots`].
    Bullet {
        /// World metres. At the vehicle, except for `indirect`.
        position: [f32; 3],
        /// World m/s.
        velocity: [f32; 3],
        /// Handle of the ammunition, valid within the recording.
        props: u32,
        /// The bullet begins far from the vehicle that it names, as artillery
        /// does.
        indirect: bool,
    },
    /// A missile, rocket, bomb or similar was launched (`UnitLaunchShell`).
    Launch {
        weapon: WeaponKey,
        /// Simulation seconds, as in
        /// [`crate::projectiles::ProjectileCreation::seconds`].
        seconds: f32,
    },
}

/// The camera and the aim of the client that controls the vehicle (`0xF0CC`),
/// as the server passed them on. Neither is an input event or the direction of
/// a barrel.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct View {
    /// Camera orientation `(x, y, z, w)` in world axes. The camera looks along
    /// `+z`.
    pub camera: [f32; 4],
    /// Camera place in world axes, relative to the vehicle, or to
    /// `relative_to`.
    pub offset: [f32; 3],
    /// Unit vector in world axes. It differs from the camera's direction where
    /// the sight is not in the middle of the picture.
    pub aim: [f32; 3],
    /// Place in the client's list of cameras. The list depends on the version.
    pub camera_index: Option<u16>,
    pub zoom: Option<f32>,
    pub relative_to: Option<EntityId>,
}

/// A target of the vehicle's sensors or sights, from the vehicle's motion
/// record. It is not evidence of what the player aims at.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct TargetTrack {
    /// Two codes for the origin of the track. Their values are not named.
    pub source: [u8; 2],
    /// Packet clock seconds of the measurement. It can be minutes old in a
    /// record that repeats it.
    pub measured_seconds: f32,
    /// World metres. Some records have two unidentified vectors instead of this
    /// and the velocity.
    pub position: Option<[f32; 3]>,
    /// World m/s relative to the vehicle. `None` where `position` is. Observed for
    /// aircraft. Ground vehicles are too slow to tell.
    pub relative_velocity: Option<[f32; 3]>,
    /// World metres. At the vehicle for a fresh measurement.
    pub origin: Option<[f32; 3]>,
    /// The tracked object, if the record names one.
    pub object: Option<TrackedObject>,
}

/// What a [`TargetTrack`] names, resolved at its packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackedObject {
    /// A unit index.
    Unit {
        index: u16,
        episode: Result<Episode, TrackGap>,
    },
    /// An ECS entity, for example a missile.
    Entity {
        id: EntityId,
        episode: Result<Episode, EntityGap>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrackGap {
    Unresolved(TargetGap),
    /// The index's present vehicle was created after the measurement, so it can
    /// be a later user of the index.
    CreatedLater,
}

/// The observations while the recording is walked.
#[derive(Debug, Default)]
pub(crate) struct State {
    vehicles: BTreeMap<Episode, VehicleWeapons>,
    unresolved: BTreeMap<Issue, u64>,
    omitted: u64,
    ended: Option<PacketProvenance>,
    omitted_launches: Option<OmittedLaunches>,
    decode_errors: u64,
    used: usize,
    limit: usize,
}

impl State {
    pub(crate) fn new(limit: usize) -> Self {
        Self {
            limit,
            ..Self::default()
        }
    }

    /// The vehicle's lists, if `values` more fit the limit. After the first
    /// that does not fit, none does, so that all lists end together.
    fn admit(
        &mut self,
        vehicle: Result<Episode, Issue>,
        values: usize,
        at: PacketProvenance,
    ) -> Option<&mut VehicleWeapons> {
        let episode = match vehicle {
            Ok(episode) => episode,
            Err(issue) => {
                *self.unresolved.entry(issue).or_default() += 1;
                return None;
            }
        };
        if self.ended.is_some() || values > self.limit - self.used {
            self.ended.get_or_insert(at);
            self.omitted += 1;
            return None;
        }
        self.used += values;
        let new = || VehicleWeapons {
            episode,
            removed: None,
            ended: None,
            regressed: None,
            entered: None,
            lost: None,
            states: Vec::new(),
            turrets: Vec::new(),
            firings: Vec::new(),
            views: Vec::new(),
            targets: Vec::new(),
        };
        Some(self.vehicles.entry(episode).or_insert_with(new))
    }

    /// Each slot counts against the limit.
    pub(crate) fn turrets(
        &mut self,
        vehicle: Result<Episode, Issue>,
        slots: WeaponSlots<'_>,
        (source, unit_version, hull): (GroundSource, u8, Option<Rotation>),
        at: PacketProvenance,
        provenance: Provenance,
    ) {
        let count = slots.iter().count();
        if !slots.iter().any(|s| s.turret.is_some()) {
            return;
        }
        let Some(v) = self.admit(vehicle, count, at) else {
            return;
        };
        let value = TurretState {
            source,
            unit_version,
            hull,
            first: v.turrets.len(),
            count,
        };
        v.turrets.extend(slots.iter().map(|s| s.turret.map(Turret)));
        v.states.push(Observation {
            value,
            at,
            provenance,
        });
    }

    pub(crate) fn firing(
        &mut self,
        vehicle: Result<Episode, Issue>,
        firing: Firing,
        at: PacketProvenance,
    ) {
        if let Some(v) = self.admit(vehicle, 1, at) {
            v.firings.push(Observation::observed(firing, at));
        } else if let Firing::Launch { seconds, .. } = firing
            && matches!(vehicle, Ok(_) | Err(Issue::MissingUnitStorage))
        {
            OmittedLaunches::add(&mut self.omitted_launches, seconds, at);
        }
    }

    /// A launch message that does not decode, so its time is unknown.
    pub(crate) fn unread_launch(&mut self, at: PacketProvenance) {
        self.error();
        OmittedLaunches::add(&mut self.omitted_launches, f32::NEG_INFINITY, at);
    }

    pub(crate) fn view(
        &mut self,
        vehicle: Result<Episode, Issue>,
        view: View,
        at: PacketProvenance,
    ) {
        if let Some(v) = self.admit(vehicle, 1, at) {
            v.views.push(Observation::observed(view, at));
        }
    }

    pub(crate) fn target(
        &mut self,
        vehicle: Result<Episode, Issue>,
        track: TargetTrack,
        at: PacketProvenance,
        provenance: Provenance,
    ) {
        if let Some(v) = self.admit(vehicle, 1, at) {
            v.targets.push(Observation {
                value: track,
                at,
                provenance,
            });
        }
    }

    pub(crate) fn remove(&mut self, episode: Episode, at: PacketProvenance) {
        if let Some(v) = self.vehicles.get_mut(&episode) {
            v.removed = Some(at);
        }
    }

    pub(crate) fn error(&mut self) {
        self.decode_errors += 1;
    }

    pub(crate) fn finish(self, gaps: &[PartGap], regressed: Option<&Range<u32>>) -> Weapons {
        let ended = self.ended;
        let vehicles = self.vehicles.into_values().map(|v| {
            let created = v.episode.first_packet;
            let after = |at: PacketProvenance| at.stream_packet_index <= created;
            let first = gaps.partition_point(|gap| gap.next.is_some_and(after));
            let entered = first.checked_sub(1).map(|last| gaps[last]);
            let lost = gaps.get(first).copied();
            VehicleWeapons {
                ended,
                regressed: regressed.cloned(),
                entered,
                lost,
                ..v
            }
        });
        Weapons {
            vehicles: vehicles.collect(),
            unresolved: self.unresolved,
            omitted: self.omitted,
            ended,
            omitted_launches: self.omitted_launches,
            decode_errors: self.decode_errors,
        }
    }
}

/// The recorded values of a target, without the object that it names.
pub(crate) fn track(target: &Target) -> TargetTrack {
    let vector = |raw: &[u8; 12]| -> [f32; 3] {
        let (words, _) = raw.as_chunks();
        std::array::from_fn(|i| f32::from_le_bytes(words[i]))
    };
    let (position, relative_velocity) = match &target.mode {
        TargetMode::Compact {
            block,
            vector: codes,
        } => {
            let velocity = codes.map(|c| f32::from(c.max(-32_767)) * (4000.0 / 32_767.0));
            (Some(vector(block)), Some(velocity))
        }
        TargetMode::Full { .. } => (None, None),
    };
    TargetTrack {
        source: target.bytes,
        measured_seconds: f32::from_bits(target.word),
        position,
        relative_velocity,
        origin: target.block_a.as_ref().map(vector),
        object: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unidentified_target_vectors_are_no_position_or_velocity() {
        let target = Target {
            bytes: [1, 0],
            block_a: None,
            mode: TargetMode::Full {
                block_a: [1; 12],
                block_b: [1; 12],
            },
            word: 2.5_f32.to_bits(),
            bits_a: [false; 2],
            byte_a: None,
            bits_b: [false; 2],
            byte_b: None,
            word_b: None,
            tail_var_u16: None,
        };
        let track = track(&target);
        assert_eq!((track.position, track.relative_velocity), (None, None));
        assert_eq!(track.measured_seconds, 2.5);
    }
}
