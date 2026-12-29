//! Vehicles, their weapons and their projectiles together, over the timeline,
//! [`crate::weapons`] and [`crate::projectiles`] of one [`Report`].
//!
//! A [`Combat`] borrows the report and keeps places in it. It decodes nothing
//! and changes nothing. What was not requested in [`crate::Options`] is absent.
//!
//! | Relation | Basis |
//! |---|---|
//! | Projectile and launcher | recorded: the creation names the vehicle |
//! | Projectile and player | reconstructed: the launcher's owner claim at the creation |
//! | Projectile and explosion | recorded: the message names the projectile |
//! | Projectile and hit | recorded: the message names projectile and ammunition ([`Combat::hits_of`]) |
//! | Projectile and launch message | reconstructed: same vehicle, weapon and simulation time ([`Combat::launch_of`]) |
//! | Projectile and turret slot | recorded for few, supported for others of the same weapon ([`Combat::turret_of`]) |
//! | Projectile and kill, damage or death | none. No message names a projectile as the cause |
//! | Shot, bullet or trigger and turret slot | none |
//!
//! Nothing is joined by distance or by order in time. A relation that holds only
//! because nothing else fits is given as incomplete if the report left out or
//! could not read a record that could fit as well. The evidence is in
//! `docs/combat.md`.

use std::collections::{BTreeMap, BTreeSet};

use wrpl::ecs::{EntityId, bucketed_handle};
use wrpl::recording::PacketProvenance;

use crate::Report;
use crate::mission::MissionEvent;
use crate::players::PlayerEntry;
use crate::projectiles::{Projectile, ProjectileExplosion};
use crate::state::{Episode, Freshness, Issue, Moment, Observation, VehicleInfo, replay_time};
use crate::timeline::{GameplayEvent, GameplayKind, Hit, distinct};
use crate::weapons::{Firing, TurretSlot, TurretState, VehicleWeapons};

/// Unit types whose turret index is established: tanks by the direction of
/// their shots, ships by the native lookup (supported).
const WITH_TURRETS: [u8; 2] = [3, 5];

/// One simulation step in seconds.
const STEP: f64 = 1.0 / 48.0;
/// Far below a step, and above the rounding of `f32` seconds for hours.
const TOLERANCE: f64 = 0.1 * STEP;
/// The latest state in a creation after its launch message.
const LATEST: f64 = 2.0 * STEP + TOLERANCE;

/// Bytes that [`Combat`] and [`Combat::players`] add for a record of one vehicle: an
/// entry in each, with room to sort and look up.
pub(crate) const JOINED_BYTES: usize =
    size_of::<CombatEntry<'_>>() + size_of::<PlayerEntry<'_>>() + size_of::<[usize; 8]>();

/// Launch messages or creations of projectiles that are in no list: beyond its
/// limit, not decoded, or not attributed to a vehicle or projectile that is known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OmittedLaunches {
    /// The packet of the first one.
    pub first: PacketProvenance,
    /// The lowest simulation time among them. Negative infinity if one is not
    /// known.
    pub earliest_seconds: f32,
}

impl OmittedLaunches {
    pub(crate) fn add(all: &mut Option<Self>, seconds: f32, at: PacketProvenance) {
        let known = all.get_or_insert(Self {
            first: at,
            earliest_seconds: f32::INFINITY,
        });
        // Ignores NaN, which fits nothing.
        known.earliest_seconds = known.earliest_seconds.min(seconds);
    }
}

/// Joins of one report. Building it takes one pass over the report's lists.
#[derive(Debug, Clone)]
pub struct Combat<'r> {
    report: &'r Report,
    entries: Vec<CombatEntry<'r>>,
    /// Places of projectiles by launcher.
    launched: BTreeMap<Episode, Vec<usize>>,
    /// By place of the projectile. Empty without weapon observations.
    launches: Vec<Launch<'r>>,
    /// Hits by place of the projectile.
    hits: BTreeMap<usize, Vec<(&'r GameplayEvent, &'r Hit)>>,
    /// The turret that hit cameras name for a launcher's weapon. `None` if they
    /// disagree.
    turrets: BTreeMap<(Episode, u32), Option<Observation<TurretSlot>>>,
    conflicting_hits: u64,
    /// From which packet on hits can be missing, except at the timeline's limit.
    unread_hits: Option<u64>,
}

/// A vehicle with what the report holds about it.
#[derive(Debug, Clone, Copy)]
pub struct CombatVehicle<'r> {
    pub info: &'r VehicleInfo,
    /// `None` without any observation of its weapons.
    pub weapons: Option<&'r VehicleWeapons>,
}

/// One record or change, in packet order.
#[derive(Debug, Clone, Copy)]
pub struct CombatEntry<'r> {
    pub at: PacketProvenance,
    pub kind: CombatKind<'r>,
    /// The projectile that the record creates, ends or names, or that matches a
    /// launch message ([`Combat::launch_of`]).
    pub projectile: Option<&'r Projectile>,
    /// A hit or launch message without `projectile`, where a projectile or message
    /// that is omitted or not read could be the reason.
    pub incomplete: bool,
}

#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum CombatKind<'r> {
    /// An entry of the timeline, in its order.
    Gameplay(&'r GameplayEvent),
    /// A sign of firing. The bullets of one shot are together
    /// ([`VehicleWeapons::shots`]).
    Firing {
        vehicle: Episode,
        shot: &'r [Observation<Firing>],
    },
    /// The projectile's creation.
    Launched,
    Exploded(&'r ProjectileExplosion),
    /// The projectile left the recording. Alone, this does not say why.
    Removed,
    /// A value of the mission that is new or changed. It concerns no vehicle.
    Mission(&'r Observation<MissionEvent>),
}

/// The launch message (`UnitLaunchShell`) of a projectile. One belongs to a
/// creation if vehicle and weapon are equal and the state in the creation is 0,
/// 1 or 2 simulation steps younger.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Launch<'r> {
    /// A [`Firing::Launch`].
    Message(&'r Observation<Firing>),
    /// Several messages or projectiles fit, so none is chosen.
    Ambiguous,
    /// None was recorded or attributed to the vehicle.
    Missing,
    /// Messages or projectiles that are omitted ([`OmittedLaunches`]) or not read
    /// could fit. Holds the message that alone fits among the known ones, if any.
    Incomplete(Option<&'r Observation<Firing>>),
}

/// The turret slot that a projectile left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TurretLink {
    /// A hit camera names this projectile and the slot.
    Recorded(Observation<TurretSlot>),
    /// A hit camera names the slot for another projectile of the same weapon of
    /// the same vehicle. A weapon belongs to one turret (supported).
    SameWeapon(Observation<TurretSlot>),
    /// Like [`Self::SameWeapon`], but hit cameras that are omitted or do not decode
    /// could disagree.
    Incomplete(Observation<TurretSlot>),
}

impl Report {
    /// Joins vehicles, weapons, projectiles and gameplay entries.
    pub fn combat(&self) -> Combat<'_> {
        Combat::new(self)
    }
}

impl<'r> Combat<'r> {
    fn new(report: &'r Report) -> Self {
        let unread = unread_from(
            report,
            &[
                Issue::AfterPartBoundary,
                Issue::MissingMessageClasses,
                Issue::EcsDecode,
                Issue::EcsConstruction,
                Issue::EcsComponent,
                Issue::DuplicateEntityCreation,
            ],
        );
        let mut this = Self {
            report,
            entries: Vec::new(),
            launched: BTreeMap::new(),
            launches: launches(report, unread),
            hits: BTreeMap::new(),
            turrets: BTreeMap::new(),
            conflicting_hits: 0,
            unread_hits: unread_from(report, &[Issue::AfterPartBoundary, Issue::MpiEnvelope]),
        };
        let created = report.projectiles.as_ref();
        let created = created.and_then(|p| p.omitted_launches);
        for event in report.timeline.iter().flat_map(|t| &t.events) {
            let hit = match &event.kind {
                GameplayKind::Hit(hit) => Some(hit),
                _ => None,
            };
            let place = hit.and_then(|hit| this.named(event, hit));
            let packet = event.at.stream_packet_index;
            let incomplete = hit.is_some_and(|h| h.detail.is_some())
                && place.is_none()
                && report.projectiles.is_some()
                && (created.is_some_and(|c| c.first.stream_packet_index < packet)
                    || unread.is_some_and(|unread| unread < packet));
            if let (Some(i), Some(hit), None) = (place, hit, event.repeat_of) {
                this.hits.entry(i).or_default().push((event, hit));
            }
            this.entries.push(CombatEntry {
                at: event.at,
                kind: CombatKind::Gameplay(event),
                projectile: place.map(|i| &this.list()[i]),
                incomplete,
            });
        }
        let undecided = this.launches.iter().filter_map(|launch| match launch {
            Launch::Incomplete(Some(m)) => Some(m.at.stream_packet_index),
            _ => None,
        });
        let undecided: BTreeSet<_> = undecided.collect();
        let matched = this.launches.iter().zip(this.list());
        let matched: BTreeMap<_, _> = matched
            .filter_map(|(launch, p)| match launch {
                Launch::Message(m) => Some((m.at.stream_packet_index, p)),
                _ => None,
            })
            .collect();
        for v in report.weapons.iter().flat_map(|w| &w.vehicles) {
            this.entries.extend(v.shots().map(|shot| {
                let packet = shot[0].at.stream_packet_index;
                let (projectile, incomplete) = match shot[0].value {
                    Firing::Launch { seconds, .. } if report.projectiles.is_some() => {
                        let projectile = matched.get(&packet).copied();
                        let hidden = undecided.contains(&packet)
                            || hides_creation(created, unread, seconds.into());
                        (projectile, projectile.is_none() && hidden)
                    }
                    _ => (None, false),
                };
                CombatEntry {
                    at: shot[0].at,
                    kind: CombatKind::Firing {
                        vehicle: v.episode,
                        shot,
                    },
                    projectile,
                    incomplete,
                }
            }));
        }
        for (i, p) in this.list().iter().enumerate() {
            let explosions = p.explosions.iter().map(|e| (e.at, CombatKind::Exploded(e)));
            let records = [(p.created.at, CombatKind::Launched)]
                .into_iter()
                .chain(explosions)
                .chain(p.removed.map(|at| (at, CombatKind::Removed)));
            this.entries.extend(records.map(|(at, kind)| CombatEntry {
                at,
                kind,
                projectile: Some(p),
                incomplete: false,
            }));
            let Ok(launcher) = p.launcher_episode else {
                continue;
            };
            this.launched.entry(launcher).or_default().push(i);
            let unit_type = report.vehicle(launcher).and_then(|v| v.unit_type);
            if !unit_type.is_some_and(|t| WITH_TURRETS.contains(&t)) {
                continue;
            }
            for slot in own_turrets(p) {
                this.turrets
                    .entry((launcher, p.weapon.0))
                    .and_modify(|known| *known = known.filter(|k| k.value == slot.value))
                    .or_insert(Some(slot));
            }
        }
        let mission = report.mission.iter().flat_map(|m| &m.events);
        this.entries.extend(mission.map(|e| CombatEntry {
            at: e.at,
            kind: CombatKind::Mission(e),
            projectile: None,
            incomplete: false,
        }));
        // Stable, so the timeline keeps its order.
        this.entries.sort_by_key(|e| e.at.stream_packet_index);
        this
    }

    pub(crate) fn report(&self) -> &'r Report {
        self.report
    }

    fn list(&self) -> &'r [Projectile] {
        let projectiles = self.report.projectiles.as_ref();
        projectiles.map_or(&[], |p| &p.list)
    }

    fn place(&self, projectile: &Projectile) -> Option<usize> {
        let all = self.report.projectiles.as_ref()?;
        let episode = projectile.episode;
        let i = all.position(episode.entity, episode.first_packet)?;
        (all.list[i].episode == episode).then_some(i)
    }

    /// The projectile that a hit names. The number of a gun's round could equal
    /// the ID of an entity, so the ammunition has to agree. The client's copy of
    /// a hit holds no ammunition handle and is not joined.
    fn named(&mut self, event: &GameplayEvent, hit: &Hit) -> Option<usize> {
        let detail = hit.detail?;
        let all = self.report.projectiles.as_ref()?;
        let packet = event.at.stream_packet_index;
        let i = all.position(EntityId(detail.projectile_uid), packet)?;
        if detail.props != all.list[i].props {
            self.conflicting_hits += u64::from(event.repeat_of.is_none());
            return None;
        }
        Some(i)
    }

    /// Every vehicle of the recording, sorted by episode.
    pub fn vehicles(&self) -> impl Iterator<Item = CombatVehicle<'r>> {
        let weapons = self.report.weapons.as_ref();
        self.report.vehicles.iter().map(move |info| CombatVehicle {
            info,
            weapons: weapons.and_then(|w| w.vehicle(info.episode)),
        })
    }

    /// The projectiles whose creation names this vehicle, in packet order.
    pub fn projectiles_of(&self, vehicle: Episode) -> impl Iterator<Item = &'r Projectile> {
        let places = self.launched.get(&vehicle).into_iter().flatten();
        let list = self.list();
        places.map(move |&i| &list[i])
    }

    /// The launch message of a projectile. `None` if firing was not requested
    /// ([`crate::weapons::WeaponRecords`]), or if this report has no such projectile.
    ///
    /// A link that nothing omitted or unread could change stays
    /// [`Launch::Message`]. For what is beyond a limit, that follows from the
    /// recorded packets and simulation times. How long after its message a creation
    /// can be recorded has no known bound. So if any part is missing, the recording
    /// ends early or a packet that could hold a creation does not decode, no link
    /// is certain and each is [`Launch::Incomplete`] with its message.
    pub fn launch_of(&self, projectile: &Projectile) -> Option<Launch<'r>> {
        self.launches.get(self.place(projectile)?).copied()
    }

    /// The latest turret state of the launcher before the creation, however old
    /// it is, and its age. It is not the direction at the launch. The age is
    /// [`Freshness::Untimed`] if a clock is missing or went backwards. `None` also
    /// if a later state could be omitted ([`VehicleWeapons::at`]).
    pub fn turrets_before_launch(
        &self,
        projectile: &Projectile,
    ) -> Option<(&'r Observation<TurretState>, Freshness)> {
        let weapons = self.report.weapons.as_ref()?;
        let vehicle = weapons.vehicle(projectile.launcher_episode.ok()?)?;
        let at = projectile.created.at;
        let state = vehicle.at(Moment::Packet(at.stream_packet_index))?;
        let age = match (state.time_ms(), replay_time(at)) {
            (Some(before), Some(ms)) if before <= ms => state.freshness(ms),
            _ => Freshness::Untimed,
        };
        Some((state, age))
    }

    /// The launcher's turret slot, if a hit camera with the launcher as offender
    /// names it for this projectile or for its weapon. `None` also if they
    /// disagree, and for aircraft, whose index has no known meaning
    /// ([`Projectile::camera_turrets`]). An omitted hit camera cannot change what
    /// another one records for this projectile, only what follows for its weapon.
    pub fn turret_of(&self, projectile: &Projectile) -> Option<TurretLink> {
        let launcher = projectile.launcher_episode.ok()?;
        let of_weapon = (*self.turrets.get(&(launcher, projectile.weapon.0))?)?;
        let all = self.report.projectiles.as_ref()?;
        Some(match own_turrets(projectile).next() {
            Some(own) => TurretLink::Recorded(own),
            None if all.omitted + all.decode_errors > 0 || self.unread_hits.is_some() => {
                TurretLink::Incomplete(of_weapon)
            }
            None => TurretLink::SameWeapon(of_weapon),
        })
    }

    /// The hit contexts that name this projectile and its ammunition, without
    /// identical copies. The offender can be another vehicle than the launcher,
    /// as it is the one that the player controls at the hit.
    pub fn hits_of(
        &self,
        projectile: &Projectile,
    ) -> impl Iterator<Item = (&'r GameplayEvent, &'r Hit)> + use<'_, 'r> {
        let hits = self.place(projectile).and_then(|i| self.hits.get(&i));
        hits.into_iter().flatten().copied()
    }

    /// Whether [`Self::hits_of`] can lack hits of this projectile, because the
    /// timeline was not requested or ended, or a part of the recording is
    /// missing or not read, before the projectile was removed. Hit contexts that
    /// do not decode are counted in [`crate::timeline::TimelineIssue`] only.
    pub fn hits_incomplete(&self, projectile: &Projectile) -> bool {
        let Some(timeline) = &self.report.timeline else {
            return true;
        };
        let ended = timeline.ended.map(|at| at.stream_packet_index);
        let unread = self.unread_hits;
        let removed = projectile.removed.map(|at| at.stream_packet_index);
        let known = ended.into_iter().chain(unread).min();
        known.is_some_and(|known| removed.is_none_or(|removed| known <= removed))
    }

    /// Hits whose number is the ID of a live projectile with other ammunition.
    /// They are not joined.
    pub fn conflicting_hits(&self) -> u64 {
        self.conflicting_hits
    }

    /// All entries in packet order. A launch can have two, the message and the
    /// creation of the projectile. They are two records of one launch.
    pub fn entries(&self) -> &[CombatEntry<'r>] {
        &self.entries
    }

    /// The entries that concern a vehicle ([`CombatEntry::vehicles`]).
    pub fn vehicle_entries(&self, vehicle: Episode) -> impl Iterator<Item = &CombatEntry<'r>> {
        let entries = self.entries.iter();
        entries.filter(move |e| e.vehicles().any(|v| v == vehicle))
    }

    /// The entries that concern a projectile.
    pub fn projectile_entries(
        &self,
        projectile: &Projectile,
    ) -> impl Iterator<Item = &CombatEntry<'r>> + use<'_, 'r> {
        let (entries, episode) = (self.entries.iter(), projectile.episode);
        entries.filter(move |e| e.projectile.is_some_and(|p| p.episode == episode))
    }
}

impl CombatEntry<'_> {
    /// Packet clock of the entry, if it has one.
    pub fn time_ms(&self) -> Option<u32> {
        replay_time(self.at)
    }

    /// The vehicles that the record names and the launcher of its projectile,
    /// each once.
    pub fn vehicles(&self) -> impl Iterator<Item = Episode> + use<> {
        let mut named = [None; 4];
        match self.kind {
            CombatKind::Gameplay(e) => {
                for (place, vehicle) in named.iter_mut().zip(e.kind.episodes()) {
                    *place = Some(vehicle);
                }
            }
            CombatKind::Firing { vehicle, .. } => named[0] = Some(vehicle),
            CombatKind::Launched
            | CombatKind::Exploded(_)
            | CombatKind::Removed
            | CombatKind::Mission(_) => {}
        }
        named[3] = self.projectile.and_then(|p| p.launcher_episode.ok());
        distinct(named)
    }
}

/// The turret slots that hit cameras name for the launcher. The offender can be
/// another vehicle, and the ammunition has to agree as for hits.
fn own_turrets(p: &Projectile) -> impl Iterator<Item = Observation<TurretSlot>> {
    let own = p.camera_turrets.iter().filter(|t| {
        let named = t.value;
        named.offender.is_some_and(|o| Ok(o) == p.launcher_episode)
            && named
                .props
                .is_some_and(|props| bucketed_handle(p.props) == Some(props))
    });
    own.map(|t| t.map(|named| TurretSlot(named.index)))
}

/// The packet from which on the report can lack records, because one was not read
/// or a part is missing. [`u64::MAX`] is after the last packet. `kinds` are the
/// issues that leave a packet unread.
fn unread_from(report: &Report, kinds: &[Issue]) -> Option<u64> {
    // A seek entry reads no creation. Whether the parts follow each other in the
    // order of their numbers is not known if one is missing.
    if report.is_partial() || !report.part_gaps.is_empty() {
        return Some(0);
    }
    let issues = kinds
        .iter()
        .filter_map(|issue| report.coverage.issues.get(issue));
    let first = issues.map(|i| i.first.stream_packet_index).min();
    first.or_else(|| (!report.reached_end()).then_some(u64::MAX))
}

/// Whether a creation that is omitted or not read could fit a launch message. One
/// that was not read can have any time.
fn hides_creation(omitted: Option<OmittedLaunches>, unread: Option<u64>, launched: f64) -> bool {
    omitted.is_some_and(|o| f64::from(o.earliest_seconds) <= launched + LATEST) || unread.is_some()
}

/// The launch messages and creations of one weapon of one vehicle, by simulation
/// time in seconds.
#[derive(Default)]
struct Launches<'r> {
    messages: Vec<(f64, &'r Observation<Firing>)>,
    /// With the packet of the creation.
    created: Vec<(f64, u64)>,
}

/// The launch message of every projectile. A message and a projectile belong
/// together if they fit each other and nothing else fits or could fit either.
fn launches(report: &Report, unread: Option<u64>) -> Vec<Launch<'_>> {
    let weapons = report.weapons.as_ref().filter(|w| w.records.firings);
    let (Some(weapons), Some(projectiles)) = (weapons, &report.projectiles) else {
        return Vec::new();
    };
    let mut all = BTreeMap::<_, Launches<'_>>::new();
    for v in &weapons.vehicles {
        for f in &v.firings {
            if let Firing::Launch { weapon, seconds } = f.value
                && seconds.is_finite()
            {
                let of_weapon = all.entry((v.episode, weapon.0)).or_default();
                of_weapon.messages.push((f64::from(seconds), f));
            }
        }
    }
    let key = |p: &Projectile| Some((p.launcher_episode.ok()?, p.weapon.0));
    for p in &projectiles.list {
        let packet = p.created.at.stream_packet_index;
        // The launcher can be gone since the message. Its latest vehicle up to
        // here then has this creation as another candidate.
        let launcher = p.launcher_episode.ok().or_else(|| {
            let latest = Episode {
                entity: p.launcher,
                first_packet: packet,
            };
            let (&(vehicle, _), _) = all.range(..=(latest, u32::MAX)).next_back()?;
            (vehicle.entity == p.launcher).then_some(vehicle)
        });
        if let Some(of_weapon) = launcher.and_then(|v| all.get_mut(&(v, p.weapon.0)))
            && p.created.seconds.is_finite()
        {
            let seconds = f64::from(p.created.seconds);
            of_weapon.created.push((seconds, packet));
        }
    }
    for of_weapon in all.values_mut() {
        of_weapon.messages.sort_by(|a, b| a.0.total_cmp(&b.0));
        of_weapon.created.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    let none = Launches::default();
    let of = |p: &Projectile| {
        let Some(key) = key(p).filter(|_| p.created.seconds.is_finite()) else {
            return Launch::Missing;
        };
        let packet = p.created.at.stream_packet_index;
        let hides_message = weapons.omitted_launches.is_some_and(|o| {
            let earliest = f64::from(o.earliest_seconds);
            o.first.stream_packet_index < packet
                && earliest <= f64::from(p.created.seconds) + TOLERANCE
        }) || unread.is_some_and(|unread| unread < packet);
        let launch = launch_message(p, all.get(&key).unwrap_or(&none));
        match launch {
            Launch::Missing if hides_message => Launch::Incomplete(None),
            Launch::Message(m) => {
                let launched = match m.value {
                    Firing::Launch { seconds, .. } => f64::from(seconds),
                    _ => return launch,
                };
                let omitted = projectiles.omitted_launches;
                match hides_message || hides_creation(omitted, unread, launched) {
                    true => Launch::Incomplete(Some(m)),
                    false => launch,
                }
            }
            _ => launch,
        }
    };
    projectiles.list.iter().map(of).collect()
}

/// The launch message among the known messages and projectiles.
fn launch_message<'r>(projectile: &Projectile, of_weapon: &Launches<'r>) -> Launch<'r> {
    let fits = |launched: f64, message: u64, created: f64, creation: u64| {
        let steps = (created - launched) / STEP;
        (steps - steps.round()).abs() * STEP <= TOLERANCE && message < creation
    };
    let created = f64::from(projectile.created.seconds);
    let creation = projectile.created.at.stream_packet_index;
    let Some(near) = between(&of_weapon.messages, created - LATEST, created + TOLERANCE) else {
        return Launch::Ambiguous;
    };
    let mut near = near
        .iter()
        .filter(|m| fits(m.0, m.1.at.stream_packet_index, created, creation));
    let (launched, message) = match (near.next(), near.next()) {
        (Some(only), None) => *only,
        (Some(_), Some(_)) => return Launch::Ambiguous,
        (None, _) => return Launch::Missing,
    };
    let packet = message.at.stream_packet_index;
    let others = between(&of_weapon.created, launched - TOLERANCE, launched + LATEST);
    let only = others.is_some_and(|others| {
        let fitting = others.iter().filter(|c| fits(launched, packet, c.0, c.1));
        fitting.count() == 1
    });
    if only {
        Launch::Message(message)
    } else {
        Launch::Ambiguous
    }
}

/// The values in a range of seconds. `None` if there are too many: a weapon
/// launches at most once a step, so these are malformed and not worth a search
/// for each projectile.
fn between<T>(sorted: &[(f64, T)], from: f64, to: f64) -> Option<&[(f64, T)]> {
    const MOST: usize = 8;
    let first = sorted.partition_point(|v| v.0 < from);
    let last = sorted.partition_point(|v| v.0 <= to);
    // A creation without a usable time has an empty or inverted range.
    let near = sorted.get(first..last).unwrap_or_default();
    (near.len() <= MOST).then_some(near)
}
