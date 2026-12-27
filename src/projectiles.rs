//! Projectile entities, their recorded trajectories and explosions
//! ([`crate::Options::max_projectile_samples`]).
//!
//! A projectile is one [`Episode`]: a reused ECS ID is another projectile.
//! Everything here is joined by full ECS ID at one packet. Nothing is joined by
//! distance or time, and no flight path is computed. See
//! `docs/combat.md` for the evidence.

use std::collections::BTreeMap;

use wrpl::ecs::{EntityId, Guidance, Message5EF9D823, Target};
use wrpl::projectile_sync::{self, Record};
use wrpl::recording::PacketProvenance;
use wrpl::spatial::Euler;
use wrpl::weapon::WeaponKey;

use crate::combat::OmittedLaunches;
use crate::state::{EntityGap, Episode, Observation, replay_time};

/// Projectiles of a recording. Both lists are in packet order.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Projectiles {
    /// Sorted by the packet of the creation.
    pub list: Vec<Projectile>,
    /// Places in `list` by ID, in packet order.
    by_entity: BTreeMap<EntityId, Vec<usize>>,
    /// First packets after missing parts, in which an ID can get another owner.
    lost: Vec<u64>,
    /// Observations whose entity was no known live projectile at their packet.
    /// They are never attached to an earlier or later one. A seek entry decodes
    /// no creation, so every observation of it is here.
    pub unattached: Vec<UnattachedProjectile>,
    /// Observations beyond the limit. Projectiles, samples, explosions, turret
    /// indexes and unattached observations share it.
    pub omitted: u64,
    /// The packet of the first of them. Later removals are still known.
    pub ended: Option<PacketProvenance>,
    /// The creations among them.
    pub omitted_launches: Option<OmittedLaunches>,
    /// Messages and records that did not decode, and descriptors outside a
    /// creation, which are not used.
    pub decode_errors: u64,
    /// Physics snapshots of projectiles (`0x230B73F1`, `0x494B5A6C`). Their
    /// layout is only partly known, so they add no sample.
    pub physics_snapshots: u64,
}

/// The ECS component that carried the creation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ProjectileClass {
    /// Guided missiles, unguided rockets and launched countermeasures.
    Rocket,
    /// Bombs, guided bombs and mines.
    Bomb,
    Torpedo,
    /// For example a dropped fuel tank.
    Payload,
    /// A store released without a launch.
    Jettisoned,
}

/// The type of a projectile's guidance object, by the game's names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum GuidanceKind {
    /// `optical` and `ir`.
    Optical,
    OpticalFlow,
    Laser,
    Radar,
    Sonar,
    /// `sns`, satellite navigation.
    Sns,
    Saclos,
    Mclos,
}

/// One projectile entity from its creation to its removal.
#[derive(Debug, Clone, PartialEq)]
pub struct Projectile {
    pub episode: Episode,
    pub class: ProjectileClass,
    /// The launching weapon. Its trigger is the game's weapon class.
    pub weapon: WeaponKey,
    /// Handle of the projectile's properties. Equal handles in one recording
    /// are the same ammunition. The recording does not name it.
    pub props: u32,
    /// `None` for an unguided projectile.
    pub guidance: Option<GuidanceKind>,
    /// The launching unit named by the creation, and its episode at that
    /// packet.
    pub launcher: EntityId,
    pub launcher_episode: Result<Episode, EntityGap>,
    /// The launcher's owner claim at the creation.
    pub launcher_slot: Option<i32>,
    pub created: ProjectileCreation,
    /// Synchronized samples in packet order. Without guidance, only mines and
    /// operated bombs have any.
    pub samples: Vec<ProjectileSample>,
    /// Explosion messages that name this projectile. Almost always at most one.
    pub explosions: Vec<ProjectileExplosion>,
    /// Turret indices in hit cameras that name this projectile, as recorded. See
    /// [`crate::combat::Combat::turret_of`].
    pub camera_turrets: Vec<Observation<CameraTurret>>,
    /// When the entity left the recording. Without an explosion this says
    /// nothing about how the flight ended.
    pub removed: Option<PacketProvenance>,
    /// Observations of this projectile beyond the limit.
    pub omitted: u64,
    /// An explosion message names it, kept or not.
    pub(crate) exploded: bool,
}

impl Projectile {
    /// A rocket with a guidance object.
    pub fn is_missile(&self) -> bool {
        self.class == ProjectileClass::Rocket && self.guidance.is_some()
    }

    pub fn end(&self) -> ProjectileEnd {
        match (self.exploded, self.removed) {
            (true, _) => ProjectileEnd::Explosion,
            (false, Some(_)) => ProjectileEnd::Removal,
            (false, None) => ProjectileEnd::Open,
        }
    }

    /// The longest time in ms between two records from the creation over the
    /// samples to the first explosion or else the removal. `None` without
    /// samples, if a record has no clock or if records are omitted. A flight that is still open can
    /// miss more than this.
    pub fn longest_gap_ms(&self) -> Option<u32> {
        let end = self.explosions.first().map(|e| e.at).or(self.removed);
        let rest = self.samples.iter().map(|s| s.at).chain(end);
        let mut last = replay_time(self.created.at)?;
        let mut longest = None;
        let known = self.omitted == 0 && !self.samples.is_empty();
        for at in rest.filter(|_| known) {
            let ms = replay_time(at)?;
            longest = longest.max(Some(ms.saturating_sub(last)));
            last = ms;
        }
        longest
    }
}

/// How the record of a projectile ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProjectileEnd {
    /// An explosion message names it. Beyond the limit, the message is not in
    /// [`Projectile::explosions`].
    Explosion,
    /// It was removed, and no explosion message names it. Client recordings
    /// hold none.
    Removal,
    /// It is still there when the recording ends or the traversal stops.
    Open,
}

/// State in the creation message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileCreation {
    pub at: PacketProvenance,
    /// Simulation seconds of the state, one step of 1/48 s after the launch.
    pub seconds: f32,
    /// World metres, `y` up.
    pub position: [f32; 3],
    /// Unit quaternion `(x, y, z, w)`, body to world, `+x` forward.
    pub orientation: [f32; 4],
    /// World m/s.
    pub velocity: [f32; 3],
}

/// One synchronized state (`0xF11A`, or `0xF0DB` in client recordings).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileSample {
    pub at: PacketProvenance,
    /// World metres, `y` up.
    pub position: [f32; 3],
    /// `None` for a record with only a position, as mines have.
    pub motion: Option<ProjectileMotion>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct ProjectileMotion {
    /// Simulation tick of 1/48 s. It orders samples more finely than the
    /// packet clock.
    pub tick: i32,
    pub orientation: Euler,
    /// World m/s.
    pub velocity: [f32; 3],
    /// Seconds since the guidance lost its track. Zero while it tracks.
    pub lost_seconds: Option<f32>,
    pub target: Option<GuidanceTarget>,
}

/// The target as the guidance estimates it. The recording does not say which
/// entity it is, and the estimate can be far from every aircraft, for example
/// at a decoy or without updates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuidanceTarget {
    /// World metres.
    pub position: [f32; 3],
    /// World m/s.
    pub velocity: [f32; 3],
}

/// A turret of the offender in a hit camera. The offender can be another vehicle
/// than the launcher. Hit cameras also name index 0 for flares and rockets of
/// aircraft, where its meaning is unknown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CameraTurret {
    pub offender: Option<Episode>,
    pub index: u8,
    /// [`wrpl::ecs::bucketed_handle`] of [`Projectile::props`]. `None` if the
    /// message holds the properties instead.
    pub props: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectileExplosion {
    pub at: PacketProvenance,
    /// World metres.
    pub position: [f32; 3],
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnattachedProjectile {
    pub at: PacketProvenance,
    pub entity: EntityId,
    pub position: [f32; 3],
    /// An explosion rather than a sample.
    pub explosion: bool,
}

impl Projectiles {
    /// The projectile with this full ECS ID at a packet. Hit contexts name
    /// theirs by this ID ([`crate::timeline::HitDetail::projectile_uid`]). It is
    /// also set for hits without a projectile entity, which find nothing here.
    /// The hit's offender need not be the launcher.
    pub fn at(&self, entity: EntityId, packet: u64) -> Option<&Projectile> {
        self.list.get(self.position(entity, packet)?)
    }

    /// Like [`Self::at`], as a place in [`Self::list`]. Both need the list as
    /// it was returned.
    pub fn position(&self, entity: EntityId, packet: u64) -> Option<usize> {
        let places = self.by_entity.get(&entity)?;
        let next = places.partition_point(|&i| {
            let projectile = self.list.get(i);
            projectile.is_some_and(|p| p.episode.first_packet <= packet)
        });
        let i = places[next.checked_sub(1)?];
        let projectile = self.list.get(i)?;
        let created = projectile.episode.first_packet;
        let lost = self.lost.partition_point(|&lost| lost <= created);
        let lost = self.lost.get(lost).copied();
        let removed = projectile.removed.map(|at| at.stream_packet_index);
        let end = lost.into_iter().chain(removed).min();
        end.is_none_or(|end| packet < end).then_some(i)
    }
}

/// The projectiles while the recording is walked.
#[derive(Debug, Default)]
pub(crate) struct State {
    out: Projectiles,
    live: BTreeMap<EntityId, usize>,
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

    /// Counts one retained value against the limit.
    fn admit(&mut self, at: PacketProvenance) -> bool {
        let fits = self.used < self.limit;
        if fits {
            self.used += 1;
        } else {
            self.out.omitted += 1;
            self.out.ended.get_or_insert(at);
        }
        fits
    }

    /// Like [`Self::admit`] for an observation of an entity. Returns the place of
    /// its live projectile, if it has one.
    fn admit_of(&mut self, entity: EntityId, at: PacketProvenance) -> Option<Option<usize>> {
        let place = self.live.get(&entity).copied();
        let fits = self.admit(at);
        if let (false, Some(i)) = (fits, place) {
            self.out.list[i].omitted += 1;
        }
        fits.then_some(place)
    }

    pub(crate) fn create(&mut self, projectile: Projectile) {
        let entity = projectile.episode.entity;
        if self.live.contains_key(&entity) {
            // A second descriptor of one entity never replaces the first.
            self.unused(projectile.created.seconds, projectile.created.at);
        } else if self.admit(projectile.created.at) {
            let place = self.out.list.len();
            self.live.insert(entity, place);
            self.out.by_entity.entry(entity).or_default().push(place);
            self.out.list.push(projectile);
        } else {
            let ProjectileCreation { at, seconds, .. } = projectile.created;
            OmittedLaunches::add(&mut self.out.omitted_launches, seconds, at);
        }
    }

    pub(crate) fn remove(&mut self, entity: EntityId, at: PacketProvenance) {
        if let Some(i) = self.live.remove(&entity) {
            self.out.list[i].removed = Some(at);
        }
    }

    /// After a missing part, no known projectile is certain to be the one with
    /// its ID.
    pub(crate) fn lose(&mut self, packet: u64) {
        self.live.clear();
        self.out.lost.push(packet);
    }

    pub(crate) fn is_live(&self, entity: EntityId) -> bool {
        self.live.contains_key(&entity)
    }

    pub(crate) fn camera(&mut self, entity: EntityId, turret: CameraTurret, at: PacketProvenance) {
        if self.live.contains_key(&entity)
            && let Some(Some(i)) = self.admit_of(entity, at)
        {
            let named = Observation::observed(turret, at);
            self.out.list[i].camera_turrets.push(named);
        }
    }

    pub(crate) fn sample(&mut self, record: &Record<'_>, at: PacketProvenance) {
        let (entity, position) = (EntityId(record.entity), record.position.meters());
        let Some(place) = self.admit_of(entity, at) else {
            return;
        };
        let Some(i) = place else {
            self.out.unattached.push(UnattachedProjectile {
                at,
                entity,
                position,
                explosion: false,
            });
            return;
        };
        let motion = record.state.as_ref().map(motion);
        self.out.list[i].samples.push(ProjectileSample {
            at,
            position,
            motion,
        });
    }

    pub(crate) fn explode(&mut self, message: &Message5EF9D823<'_>, at: PacketProvenance) {
        let entity = message.entity_1c;
        if let Some(&i) = self.live.get(&entity) {
            self.out.list[i].exploded = true;
        }
        let Some(place) = self.admit_of(entity, at) else {
            return;
        };
        let (words, _) = message.bytes_20.as_chunks();
        let position = std::array::from_fn(|i| f32::from_le_bytes(words[i]));
        match place {
            Some(i) => {
                let explosion = ProjectileExplosion { at, position };
                self.out.list[i].explosions.push(explosion);
            }
            None => self.out.unattached.push(UnattachedProjectile {
                at,
                entity,
                position,
                explosion: true,
            }),
        }
    }

    pub(crate) fn error(&mut self) {
        self.out.decode_errors += 1;
    }

    /// A descriptor that gives no projectile.
    pub(crate) fn unused(&mut self, seconds: f32, at: PacketProvenance) {
        self.error();
        OmittedLaunches::add(&mut self.out.omitted_launches, seconds, at);
    }

    pub(crate) fn physics_snapshot(&mut self) {
        self.out.physics_snapshots += 1;
    }

    pub(crate) fn finish(self) -> Projectiles {
        self.out
    }
}

fn motion(state: &projectile_sync::State<'_>) -> ProjectileMotion {
    let attached = state.attached();
    let target = attached.and_then(|a| match a.guidance()? {
        Guidance::Optical(g) => g.target,
        Guidance::OpticalFlow(g) => g.target,
        Guidance::Laser(g) => g.target,
        Guidance::Radar(g) => g.target,
        Guidance::Sonar(_) | Guidance::Sns(_) | Guidance::Saclos { .. } | Guidance::Mclos => None,
    });
    ProjectileMotion {
        tick: state.simulation_tick,
        orientation: state.orientation,
        velocity: state.velocity_mps(),
        lost_seconds: attached.map(|a| a.timer_secs()),
        target: target.and_then(estimate),
    }
}

/// The third vector is not identified.
fn estimate(target: Target) -> Option<GuidanceTarget> {
    let [position, velocity, _] = target.vectors?.vectors;
    Some(GuidanceTarget { position, velocity })
}

pub(crate) fn guidance_kind(guidance: &Guidance) -> GuidanceKind {
    match guidance {
        Guidance::Optical(_) => GuidanceKind::Optical,
        Guidance::OpticalFlow(_) => GuidanceKind::OpticalFlow,
        Guidance::Laser(_) => GuidanceKind::Laser,
        Guidance::Radar(_) => GuidanceKind::Radar,
        Guidance::Sonar(_) => GuidanceKind::Sonar,
        Guidance::Sns(_) => GuidanceKind::Sns,
        Guidance::Saclos { .. } => GuidanceKind::Saclos,
        Guidance::Mclos => GuidanceKind::Mclos,
    }
}
