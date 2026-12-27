//! Totals of the timeline entries by kind, with what each kind counts.
//!
//! The kinds count different things, so their totals are not expected to
//! agree. A life is the time of one vehicle between two respawn messages or
//! observed revivals.

use std::collections::{BTreeMap, BTreeSet};

use wrpl_reconstruct::timeline::{GameplayEvent, GameplayKind, TargetGap};
use wrpl_reconstruct::wrpl::ecs::EntityId;
use wrpl_reconstruct::{Episode, EventKind, RemovalState, Report};

use super::story::{GROUPS, kind_name};
use super::{Num, Text, list};

/// What one kind of entry counts.
struct Meaning {
    /// Its label in the entry details.
    name: &'static str,
    group: usize,
    basis: Basis,
    about: &'static str,
}

/// What one entry of a kind is, as the page numbers it.
#[derive(Clone, Copy)]
enum Basis {
    /// One recorded message.
    Message,
    /// A recorded value, listed only when it is the first or differs.
    Change,
    /// The result of comparing or joining records.
    Reconstructed,
}

const FIRST_DEAD: &str = "First observed dead";

const fn meaning(group: usize, basis: Basis, name: &'static str, about: &'static str) -> Meaning {
    Meaning {
        name,
        group,
        basis,
        about,
    }
}

const fn message(group: usize, name: &'static str, about: &'static str) -> Meaning {
    meaning(group, Basis::Message, name, about)
}

const fn change(group: usize, name: &'static str, about: &'static str) -> Meaning {
    meaning(group, Basis::Change, name, about)
}

const fn event(group: usize, name: &'static str, about: &'static str) -> Meaning {
    meaning(group, Basis::Reconstructed, name, about)
}

const MEANINGS: [Meaning; 23] = [
    event(
        0,
        "Vehicle identified",
        "One per vehicle entity in the recording. Includes placeholders and mission units. A vehicle without an owner claim is not thereby AI.",
    ),
    change(
        0,
        "State observed",
        "The first recorded state of a vehicle, and each later change. Unchanged states are not listed. A change to or from dead is also counted as died or revived.",
    ),
    event(
        0,
        "Vehicle died",
        "The recorded state changed from alive to dead. Counts lives, not vehicles or player deaths. The first state of a vehicle can already be dead, which is counted below.",
    ),
    change(
        0,
        FIRST_DEAD,
        "The first recorded state was already dead, so no change was observed. Also counted in State observed.",
    ),
    event(
        0,
        "Vehicle revived",
        "The recorded state changed from dead to alive in the same entity. With a respawn message, the vehicle was spawned again.",
    ),
    change(
        0,
        "Vehicle removed",
        "The entity left the recording. This is not a death.",
    ),
    event(
        0,
        "Owner claim changed",
        "A vehicle named another owner than before.",
    ),
    message(
        1,
        "Unit respawned",
        "A spawn of one unit. It is shown as a player's spawn only if the owner's reference names the vehicle, then or with its next change.",
    ),
    change(
        1,
        "Player reference",
        "The vehicle that a player slot names has changed. Not a spawn.",
    ),
    event(
        1,
        "Reference bound",
        "The vehicle of an earlier reference was created.",
    ),
    change(
        1,
        "Player identified",
        "The name or account of a slot was first recorded or changed.",
    ),
    message(
        2,
        "Kill",
        "One reported kill. Names a victim and can name a credited player. Not every destroyed vehicle has one, and a destroyed projectile has one without a vehicle.",
    ),
    message(
        2,
        "Unit dead notice",
        "A death notice for one unit. Aircraft can receive further ones in the same life, so this is not a number of deaths.",
    ),
    message(
        2,
        "Severe damage",
        "A severe damage notice. The criteria are unknown.",
    ),
    message(
        2,
        "Critical damage",
        "A critical damage notice. The criteria are unknown.",
    ),
    message(
        2,
        "Hit",
        "A recorded hit context. Server recordings usually hold two identical copies. Not every hit is recorded.",
    ),
    message(
        2,
        "Client hit",
        "The recording client's own copy of a hit context, with exact HP. It is not another hit.",
    ),
    event(
        3,
        "Damage changed",
        "Two successive health snapshots of a vehicle differ. One hit can change several, and a change need not have a recorded hit. Unchanged snapshots are not listed.",
    ),
    message(
        3,
        "Part killed",
        "One part of a vehicle was reported destroyed. This is not a vehicle death.",
    ),
    message(
        3,
        "Part restored",
        "One part of a vehicle was reported restored.",
    ),
    event(
        4,
        "Statistic changed",
        "One counter of a player differs between two recorded snapshots. One change can be more than one point.",
    ),
    message(
        4,
        "Award",
        "An award notice. Not a list of kills or assists.",
    ),
    message(4, "Chat", "A chat message."),
];

/// Parts of a total. They add up to it, without the identical repeats.
type Split = BTreeMap<(usize, &'static str), usize>;

#[derive(Default)]
struct Count {
    total: usize,
    repeats: usize,
    vehicles: BTreeSet<Episode>,
    /// By split, then by label.
    splits: [Split; 2],
}

impl Count {
    fn split(&mut self, which: usize, order: usize, label: &'static str) {
        *self.splits[which].entry((order, label)).or_default() += 1;
    }
}

/// One vehicle between two respawn messages or revivals.
#[derive(Default)]
struct Life {
    owned: bool,
    /// The count of its death: died or first observed dead.
    dead: Option<&'static str>,
    killed: bool,
    noticed: bool,
    parts: BTreeSet<i16>,
}

#[derive(Default)]
pub struct Counts(BTreeMap<&'static str, Count>);

impl Counts {
    /// `spawns` are the respawn messages told as a player's spawn, by position
    /// in the timeline.
    pub fn new(report: &Report, spawns: &BTreeSet<usize>) -> Self {
        let events = report.timeline.as_ref().map_or(&[][..], |t| &t.events);
        let known = Known::new(events);
        let mut counts = Self::default();
        let mut lives = BTreeMap::<Episode, Life>::new();
        let mut stated = BTreeSet::new();
        for (i, e) in events.iter().enumerate() {
            let name = kind_name(&e.kind);
            let count = counts.0.entry(name).or_default();
            count.total += 1;
            count.repeats += usize::from(e.repeat_of.is_some());
            let vehicle = subject(&e.kind);
            count.vehicles.extend(vehicle);
            if e.repeat_of.is_some() {
                continue;
            }
            let owned = |owner: Option<i32>| owner.is_some_and(|o| o >= 0);
            match &e.kind {
                GameplayKind::Lifecycle { event, owner_slot } => {
                    let owned = owned(*owner_slot);
                    match *event {
                        EventKind::VehicleIdentified(v) => {
                            let info = report.vehicle(v);
                            let model = info.and_then(|i| i.model.as_deref());
                            let (order, label) = match owned {
                                true if model == Some(b"dummy_plane") => {
                                    (1, "of a player slot, model dummy_plane")
                                }
                                true if known.referenced.contains(&v) => {
                                    (0, "of a player slot and named by its reference")
                                }
                                true => (2, "of a player slot, never named by its reference"),
                                false => (3, "without an owner"),
                            };
                            count.split(0, order, label);
                        }
                        EventKind::UnitStatusObserved { episode, state } => {
                            let first = stated.insert(episode);
                            // The change entry directly follows its state.
                            let next = events.get(i + 1).map(|n| &n.kind);
                            let (order, label) = match next {
                                _ if first && state.is_dead() => (1, "first state, dead"),
                                _ if first => (0, "first state, alive"),
                                Some(GameplayKind::Lifecycle {
                                    event: EventKind::VehicleDied { episode: v, .. },
                                    ..
                                }) if *v == episode => (2, "to dead"),
                                Some(GameplayKind::Lifecycle {
                                    event: EventKind::VehicleRevived { episode: v, .. },
                                    ..
                                }) if *v == episode => (3, "to alive"),
                                _ => (4, "other change"),
                            };
                            count.split(0, order, label);
                            if first && state.is_dead() {
                                let dead = counts.0.entry(FIRST_DEAD).or_default();
                                dead.total += 1;
                                dead.vehicles.insert(episode);
                                let life = lives.entry(episode).or_default();
                                (life.dead, life.owned) = (Some(FIRST_DEAD), owned);
                            }
                        }
                        EventKind::VehicleDied { episode, .. } => {
                            let life = lives.entry(episode).or_default();
                            (life.dead, life.owned) = (Some(name), owned);
                        }
                        EventKind::VehicleRevived { episode, .. } => {
                            let spawned = known.respawned_at.contains(&(episode, e.time_ms()));
                            match spawned && e.time_ms().is_some() {
                                true => count.split(0, 0, "with a respawn message at that time"),
                                false => count.split(0, 1, "without one"),
                            }
                            counts.end(lives.remove(&episode));
                        }
                        EventKind::VehicleRemoved { episode, state } => {
                            let (order, label) = match state {
                                RemovalState::Dead => (0, "last state dead"),
                                RemovalState::Alive if known.respawned.contains(&episode) => {
                                    (1, "last state alive, after a respawn message")
                                }
                                RemovalState::Alive => (2, "last state alive, no respawn message"),
                                RemovalState::NoState => (3, "no state recorded"),
                            };
                            count.split(0, order, label);
                            counts.end(lives.remove(&episode));
                        }
                        EventKind::OwnedUnitObserved {
                            entity, episode, ..
                        } => match episode {
                            Some(_) => count.split(0, 0, "to a live vehicle"),
                            None if entity.0 == 0 => count.split(0, 2, "to no vehicle"),
                            None => count.split(0, 1, "to a vehicle that is not live"),
                        },
                        _ => {}
                    }
                }
                GameplayKind::UnitRespawned(r) => {
                    let later = known.identified.get(&r.target.entity);
                    let (order, label) = match vehicle {
                        Some(_) if spawns.contains(&i) => {
                            (0, "of a vehicle that its owner's reference names")
                        }
                        Some(_) => (1, "of another vehicle"),
                        None if later.is_some_and(|&last| last > i) => {
                            (2, "of a vehicle that is created later")
                        }
                        None => (3, "of an unrecorded vehicle"),
                    };
                    count.split(0, order, label);
                    if let Some(vehicle) = vehicle {
                        counts.end(lives.remove(&vehicle));
                    }
                }
                GameplayKind::Kill(k) => {
                    let victim = k.victim.map(|v| (v.resolved, owned(v.owner_slot)));
                    let (order, label) = match victim {
                        Some((Ok(v), true)) if known.referenced.contains(&v) => {
                            (0, "of a vehicle that a player's reference named")
                        }
                        Some((Ok(_), true)) => (1, "of another vehicle of a player slot"),
                        Some((Ok(_), false)) => (2, "of a vehicle without an owner"),
                        Some((Err(TargetGap::NoUnit), _)) => (3, "of no vehicle (projectile)"),
                        _ => (4, "of an unknown vehicle"),
                    };
                    count.split(0, order, label);
                    match owned(k.offender_player) {
                        true => count.split(1, 0, "with a credited player"),
                        false => count.split(1, 1, "without one"),
                    }
                    if let Some(vehicle) = vehicle {
                        lives.entry(vehicle).or_default().killed = true;
                    }
                }
                GameplayKind::UnitDead { .. } => {
                    let Some(vehicle) = vehicle else {
                        count.split(0, 2, "for an unknown vehicle");
                        continue;
                    };
                    let life = lives.entry(vehicle).or_default();
                    match std::mem::replace(&mut life.noticed, true) {
                        false => count.split(0, 0, "first in the vehicle's life"),
                        true => count.split(0, 1, "further in the same life"),
                    }
                }
                GameplayKind::Hit(h) => {
                    count.hit(h.detail.map(|d| d.parts_reduced));
                }
                GameplayKind::ClientHit(h) => {
                    count.hit(h.detail.map(|d| d.parts_reduced));
                }
                GameplayKind::DamageChanged(d) => match (d.lowered > 0, d.raised > 0) {
                    (true, false) => count.split(0, 0, "with lowered parts"),
                    (false, true) => count.split(0, 1, "with raised parts"),
                    (true, true) => count.split(0, 2, "with both"),
                    (false, false) => count.split(0, 3, "without an HP change"),
                },
                GameplayKind::PartKilled { part_id, .. } => {
                    let Some(vehicle) = vehicle else {
                        count.split(0, 2, "of an unknown vehicle");
                        continue;
                    };
                    let life = lives.entry(vehicle).or_default();
                    match life.parts.insert(*part_id) {
                        true => count.split(0, 0, "first for the part in this life"),
                        false => count.split(0, 1, "again without a restore between"),
                    }
                }
                GameplayKind::PartRestored { part_id, .. } => {
                    if let Some(life) = vehicle.and_then(|v| lives.get_mut(&v)) {
                        life.parts.remove(part_id);
                    }
                }
                // The total says it all.
                _ => {}
            }
        }
        for life in lives.into_values() {
            counts.end(Some(life));
        }
        counts
    }

    /// Counts how a life ended.
    fn end(&mut self, life: Option<Life>) {
        let Some(life) = life else { return };
        let Some(count) = life.dead.and_then(|name| self.0.get_mut(name)) else {
            return;
        };
        let (order, label) = match (life.killed, life.owned) {
            (true, _) => (0, "with a Kill message in that life"),
            (false, true) => (1, "without one, vehicle of a player slot"),
            (false, false) => (2, "without one, vehicle without an owner"),
        };
        count.split(0, order, label);
    }

    /// `[group, name, basis, total, repeats, vehicles, splits, explanation]`,
    /// where a split is a list of `[count, label]`.
    pub fn write(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        write!(out, ",\"groups\":{}", list(GROUPS.map(Text)))?;
        let rows = MEANINGS.iter().filter_map(|m| {
            let c = self.0.get(m.name)?;
            let splits = c.splits.iter().filter(|s| !s.is_empty());
            let splits = splits.map(|s| {
                let parts = s.iter();
                list(parts.map(|((_, label), n)| format!("[{n},{}]", Text(label))))
            });
            let vehicles = Some(c.vehicles.len()).filter(|&n| n > 0);
            Some(format!(
                "[{},{},{},{},{},{},{},{}]",
                m.group,
                Text(m.name),
                m.basis as u8,
                c.total,
                c.repeats,
                Num(vehicles),
                list(splits),
                Text(m.about),
            ))
        });
        write!(out, ",\"counts\":{}", list(rows))
    }
}

impl Count {
    fn hit(&mut self, reduced: Option<u16>) {
        match reduced {
            Some(0) => self.split(0, 1, "without a lowered part"),
            Some(_) => self.split(0, 0, "with lowered parts"),
            None => self.split(0, 2, "without damage detail"),
        }
    }
}

/// Facts that a later entry can establish about an earlier one.
#[derive(Default)]
struct Known {
    /// Vehicles that a player reference named.
    referenced: BTreeSet<Episode>,
    respawned: BTreeSet<Episode>,
    respawned_at: BTreeSet<(Episode, Option<u32>)>,
    /// The last identification of each full ID, by position in the timeline.
    identified: BTreeMap<EntityId, usize>,
}

impl Known {
    fn new(events: &[GameplayEvent]) -> Self {
        let mut known = Self::default();
        for (i, e) in events.iter().enumerate() {
            match &e.kind {
                GameplayKind::Lifecycle { event, .. } => match *event {
                    EventKind::VehicleIdentified(v) => {
                        known.identified.insert(v.entity, i);
                    }
                    EventKind::OwnedUnitObserved { episode, .. } => {
                        known.referenced.extend(episode);
                    }
                    EventKind::OwnedUnitBound { episode, .. } => {
                        known.referenced.insert(episode);
                    }
                    _ => {}
                },
                GameplayKind::UnitRespawned(r) => {
                    let vehicle = r.target.episode();
                    known.respawned.extend(vehicle);
                    known.respawned_at.extend(vehicle.map(|v| (v, e.time_ms())));
                }
                _ => {}
            }
        }
        known
    }
}

/// The vehicle an entry is about: never the offender.
fn subject(kind: &GameplayKind) -> Option<Episode> {
    match kind {
        GameplayKind::Kill(k) => k.victim?.episode(),
        GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => d.victim?.episode(),
        GameplayKind::Hit(h) => h.victim.episode(),
        _ => kind.episodes().next(),
    }
}
