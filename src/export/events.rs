//! Gameplay in packet order.

use std::io::Write;

use serde::Serialize;
use wrpl::damage_model::PartHp;

use super::rows::{WeaponValue, at};
use super::value::{Check, entity_id, name, player_id, provenance};
use super::{ExportError, Exporter, Rows};
use crate::combat::{CombatEntry, CombatKind};
use crate::players::{PlayerEntry, PlayerEvent, PlayerId};
use crate::timeline::{
    DamageNotice, EntityTarget, GameplayKind, HitFlight, PartChange, UnitTarget,
};
use crate::weapons::Firing;
use crate::{EventKind, Observation, Provenance};

#[derive(Serialize)]
struct EventRow {
    event: u64,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    provenance: &'static str,
    repeat_of_packet: Option<u64>,
    projectile: Option<String>,
    projectile_incomplete: bool,
    vehicles: Vec<String>,
    players: Vec<PlayerValue>,
    #[serde(flatten)]
    data: Data,
    invalid: Option<String>,
}

/// What the record says about one player.
#[derive(Serialize)]
struct PlayerValue {
    player: String,
    role: &'static str,
    basis: String,
    vehicle: Option<String>,
    current_vehicle: Option<String>,
    current_gap: Option<String>,
    unconfirmed: bool,
}

/// A unit as a message names it.
#[derive(Serialize)]
struct Unit {
    raw: u16,
    vehicle: Option<String>,
    gap: Option<String>,
    owner_slot: Option<i32>,
}

/// The recipient of a message.
#[derive(Serialize)]
struct Target {
    entity: String,
    vehicle: Option<String>,
    gap: Option<String>,
    owner_slot: Option<i32>,
}

#[derive(Serialize)]
struct Part {
    part: u16,
    before: [u16; 2],
    after: [u16; 2],
}

#[derive(Serialize)]
struct Bullet {
    packet: u64,
    props: u32,
}

/// `kind` and `data` of an event.
#[derive(Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
enum Data {
    Kill {
        credited_slot: Option<i32>,
        offender: Option<Unit>,
        victim: Option<Unit>,
        victim_slot_hint: Option<i32>,
        projectile_kind: Option<u8>,
        death_reason: Option<i32>,
        offender_model: Option<String>,
        projectile_name: Option<String>,
        victim_name: Option<String>,
    },
    Award {
        slot: Option<i32>,
        award: Option<String>,
        stage: Option<i32>,
        wp: Option<i32>,
        exp: Option<i32>,
    },
    SevereDamage(Notice),
    CriticalDamage(Notice),
    Hit {
        victim: Target,
        offender: Option<Unit>,
        spawner: Option<Unit>,
        detail: Option<HitDetail>,
        parts: Vec<Part>,
    },
    ClientHit {
        victim: Target,
        detail: Option<ClientHitDetail>,
        parts: Vec<Part>,
    },
    PartKilled {
        target: Target,
        part: i16,
        global_part: i16,
    },
    PartRestored {
        target: Target,
        part: i16,
        global_part: i16,
        target_relative_hp: Option<f32>,
    },
    UnitRespawned {
        target: Target,
        position: Option<[f32; 3]>,
        in_air: Option<bool>,
        spawn_base: Option<i32>,
        spawn_area: Option<i32>,
    },
    Chat {
        code: u8,
        sender: Option<String>,
        text: Option<String>,
        text_bytes: usize,
    },
    PlayerIdentified {
        slot: u16,
        name: Option<String>,
        replaced: bool,
    },
    BotFlag {
        slot: u16,
        is_bot: bool,
    },
    UnitDead {
        target: Target,
    },
    DamageChanged {
        target: Target,
        unit_version: u8,
        part_count: u16,
        lowered: u16,
        raised: u16,
        zeroed: u16,
        left_zero: u16,
        state_changed: u16,
        parts: Vec<Part>,
    },
    StatChanged {
        slot: u16,
        stat: String,
        before: i32,
        after: i32,
    },
    VehicleIdentified {
        vehicle: String,
        owner_slot: Option<i32>,
    },
    UnitStatusObserved(Status),
    VehicleDied(Status),
    VehicleRevived(Status),
    VehicleRemoved(Status),
    OwnerClaimChanged {
        vehicle: String,
        owner_slot: Option<i32>,
        is_owner_current: Option<bool>,
    },
    OwnedUnitObserved {
        slot: u16,
        entity: Option<String>,
        vehicle: Option<String>,
        owner_slot: Option<i32>,
    },
    OwnedUnitBound {
        slot: u16,
        entity: String,
        vehicle: Option<String>,
        owner_slot: Option<i32>,
    },
    SingleShot {
        weapon_number: u8,
    },
    Trigger {
        trigger: u16,
        pressed: bool,
    },
    Bullets {
        position: Option<[f32; 3]>,
        velocity: Option<[f32; 3]>,
        indirect: bool,
        bullets: Vec<Bullet>,
    },
    Launch {
        weapon: WeaponValue,
        seconds: Option<f32>,
    },
    ProjectileCreated {},
    ProjectileExploded {
        position: Option<[f32; 3]>,
    },
    ProjectileRemoved {},
    /// A ledger event that the timeline does not list.
    Lifecycle {},
}

#[derive(Serialize)]
struct Notice {
    victim: Option<Unit>,
    credited_slot: Option<i32>,
    offender: Option<Unit>,
    offender_model: Option<String>,
}

#[derive(Serialize)]
struct Status {
    vehicle: String,
    state: String,
    owner_slot: Option<i32>,
}

#[derive(Serialize)]
struct HitDetail {
    mission_seconds: Option<f32>,
    projectile_uid: u32,
    props: u32,
    weapon_position: u32,
    position: Option<[f32; 3]>,
    flight: Flight,
    part_count: u16,
    parts_reduced: u16,
    parts_zeroed: u16,
}

#[derive(Serialize)]
struct ClientHitDetail {
    role: String,
    mission_seconds: Option<f32>,
    projectile_uid: u32,
    position: Option<[f32; 3]>,
    flight: Flight,
    part_count: u16,
    parts_reduced: u16,
    parts_zeroed: u16,
}

#[derive(Serialize)]
struct Flight {
    is_explosion: Option<bool>,
    direction: Option<[f32; 3]>,
    speed: Option<f32>,
    distance_from_launch: Option<f32>,
    start: Option<RoundStart>,
}

#[derive(Serialize)]
struct RoundStart {
    horizontal_speed: Option<f32>,
    vertical_speed: Option<f32>,
    altitude: Option<f32>,
}

impl Flight {
    fn new(flight: &HitFlight, check: &mut Check) -> Self {
        let mut number = |field, value: Option<f32>| value.and_then(|v| check.number(field, v));
        Self {
            is_explosion: flight.is_explosion,
            speed: number("speed", flight.speed),
            distance_from_launch: number("distance_from_launch", flight.distance_from_launch),
            start: flight.start.map(|start| RoundStart {
                horizontal_speed: number("horizontal_speed", Some(start.horizontal_speed)),
                vertical_speed: number("vertical_speed", Some(start.vertical_speed)),
                altitude: number("altitude", Some(start.altitude)),
            }),
            direction: check.vector("direction", flight.direction),
        }
    }
}

fn parts(changes: &[PartChange]) -> Vec<Part> {
    let range = |hp: PartHp| [*hp.hp_range().start(), *hp.hp_range().end()];
    let part = |change: &PartChange| Part {
        part: change.part,
        before: range(change.before),
        after: range(change.after),
    };
    changes.iter().map(part).collect()
}

fn role(event: &PlayerEvent<'_>) -> &'static str {
    use PlayerEvent as P;
    match event {
        P::Identified { .. } => "identified",
        P::BotFlag { .. } => "bot_flag",
        P::VehicleEstablished { .. } => "vehicle_established",
        P::VehicleCleared => "vehicle_cleared",
        P::VehicleUnresolved { .. } => "vehicle_unresolved",
        P::ReferenceBound { .. } => "reference_bound",
        P::Respawned(_) => "respawned",
        P::VehicleCreated => "vehicle_created",
        P::VehicleState(_) => "vehicle_state",
        P::VehicleDied(_) => "vehicle_died",
        P::VehicleRevived(_) => "vehicle_revived",
        P::VehicleRemoved(_) => "vehicle_removed",
        P::OwnerGained => "owner_gained",
        P::OwnerLost => "owner_lost",
        P::DeathNotice => "death_notice",
        P::Fired(_) => "fired",
        P::ProjectileLaunched(_) => "projectile_launched",
        P::ProjectileExploded(..) => "projectile_exploded",
        P::ProjectileRemoved(_) => "projectile_removed",
        P::HitDealt(..) => "hit_dealt",
        P::HitReceived(_) => "hit_received",
        P::HitCopyReceived(_) => "hit_copy_received",
        P::DamageCredited(_) => "damage_credited",
        P::DamageNoticed(_) => "damage_noticed",
        P::HealthChanged(_) => "health_changed",
        P::PartKilled { .. } => "part_killed",
        P::PartRestored { .. } => "part_restored",
        P::KillCredited(_) => "kill_credited",
        P::KillWithoutCredit(_) => "kill_without_credit",
        P::VehicleKilled(_) => "vehicle_killed",
        P::Awarded(_) => "awarded",
        P::Statistic { .. } => "statistic",
    }
}

impl<'a> Exporter<'a> {
    /// The entries that are events, with their numbers. The mission has a collection
    /// of its own, so the numbers do not depend on whether it was requested.
    pub(super) fn numbered(&self) -> impl Iterator<Item = (u64, &'a CombatEntry<'a>)> {
        let entries = self.combat.entries().iter();
        let events = entries.filter(|e| !matches!(e.kind, CombatKind::Mission(_)));
        (0..).zip(events)
    }

    pub(super) fn events<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        // The entries of the players in the order of the events. A history refers to
        // entries of one slice, so their addresses have its order.
        let players = self
            .players
            .as_ref()
            .map_or(&[][..], |players| players.list());
        let mut histories: Vec<(*const CombatEntry<'_>, PlayerId, &PlayerEntry<'_>)> = Vec::new();
        for player in players {
            let entries = player.history.iter();
            histories.extend(entries.map(|e| (std::ptr::from_ref(e.source), player.id, e)));
        }
        histories.sort_by_key(|&(source, player, _)| (source, player));
        let mut histories = &histories[..];
        for (event, entry) in self.numbered() {
            let own = histories.partition_point(|h| h.0 <= std::ptr::from_ref(entry));
            let (own, rest) = histories.split_at(own);
            histories = rest;
            let is_selected = self.selection.is_none()
                || own.iter().any(|&(_, player, _)| self.has_player(player))
                || entry.vehicles().any(|v| self.has_vehicle(v));
            if !is_selected {
                continue;
            }
            let (packet, part, time_ms) = at(entry.at);
            let mut check = Check::default();
            let (provenance, repeat_of_packet, data) = self.data(entry, &mut check);
            let value = |&(_, player, entry): &(_, PlayerId, &PlayerEntry<'_>)| PlayerValue {
                player: player_id(player),
                role: role(&entry.event),
                basis: name(entry.event.basis()),
                vehicle: entry.vehicle.map(|v| v.to_string()),
                current_vehicle: entry.current.ok().map(|v| v.to_string()),
                current_gap: entry.current.err().map(name),
                unconfirmed: entry.unconfirmed,
            };
            let named = entry.vehicles();
            let named = named.filter_map(|v| self.vehicle_id(Ok::<_, ()>(v)).ok());
            rows.push(&EventRow {
                event,
                packet,
                part,
                time_ms,
                provenance,
                repeat_of_packet,
                projectile: entry.projectile.map(|p| p.episode.to_string()),
                projectile_incomplete: entry.incomplete,
                vehicles: named.collect(),
                players: own.iter().map(value).collect(),
                data,
                invalid: check.finish(),
            })?;
        }
        Ok(())
    }

    fn unit(&self, unit: UnitTarget) -> Unit {
        let vehicle = self.vehicle_id(unit.resolved);
        Unit {
            raw: unit.raw,
            vehicle: vehicle.as_ref().ok().cloned(),
            gap: vehicle.err(),
            owner_slot: unit.owner_slot,
        }
    }

    fn target(&self, target: EntityTarget) -> Target {
        let vehicle = self.vehicle_id(target.resolved);
        Target {
            entity: entity_id(target.entity),
            vehicle: vehicle.as_ref().ok().cloned(),
            gap: vehicle.err(),
            owner_slot: target.owner_slot,
        }
    }

    fn data(
        &self,
        entry: &CombatEntry<'_>,
        check: &mut Check,
    ) -> (&'static str, Option<u64>, Data) {
        let observed = provenance(Provenance::Observed);
        match entry.kind {
            CombatKind::Gameplay(event) => (
                provenance(event.provenance),
                event.repeat_of,
                self.gameplay(&event.kind, check),
            ),
            CombatKind::Firing { shot, .. } => {
                (provenance(shot[0].provenance), None, firing(shot, check))
            }
            CombatKind::Launched => (observed, None, Data::ProjectileCreated {}),
            CombatKind::Exploded(explosion) => {
                let position = check.vector("position", explosion.position);
                (observed, None, Data::ProjectileExploded { position })
            }
            CombatKind::Removed => (observed, None, Data::ProjectileRemoved {}),
            CombatKind::Mission(_) => (observed, None, Data::Lifecycle {}),
        }
    }

    fn notice(&self, notice: &DamageNotice, check: &mut Check) -> Notice {
        let model = notice.offender_vehicle.as_deref();
        Notice {
            victim: notice.victim.map(|u| self.unit(u)),
            credited_slot: notice.offender_player,
            offender: notice.offender.map(|u| self.unit(u)),
            offender_model: model.map(|bytes| check.text("offender_model", bytes)),
        }
    }

    fn lifecycle(&self, event: EventKind, owner_slot: Option<i32>) -> Data {
        use EventKind as E;
        let status = |episode: crate::Episode, state: String| Status {
            vehicle: episode.to_string(),
            state,
            owner_slot,
        };
        match event {
            E::VehicleIdentified(episode) => Data::VehicleIdentified {
                vehicle: episode.to_string(),
                owner_slot,
            },
            E::UnitStatusObserved { episode, state } => {
                Data::UnitStatusObserved(status(episode, name(state)))
            }
            E::VehicleDied { episode, state } => Data::VehicleDied(status(episode, name(state))),
            E::VehicleRevived { episode, state } => {
                Data::VehicleRevived(status(episode, name(state)))
            }
            E::VehicleRemoved { episode, state } => {
                Data::VehicleRemoved(status(episode, name(state)))
            }
            E::OwnerClaimChanged {
                episode,
                owner_slot,
                current,
            } => Data::OwnerClaimChanged {
                vehicle: episode.to_string(),
                owner_slot,
                is_owner_current: current,
            },
            E::OwnedUnitObserved {
                slot,
                entity,
                episode,
            } => Data::OwnedUnitObserved {
                slot: slot.0,
                entity: (entity.0 != 0).then(|| entity_id(entity)),
                vehicle: episode.and_then(|e| self.vehicle_id(Ok::<_, ()>(e)).ok()),
                owner_slot,
            },
            E::OwnedUnitBound { slot, episode } => Data::OwnedUnitBound {
                slot: slot.0,
                entity: entity_id(episode.entity),
                vehicle: self.vehicle_id(Ok::<_, ()>(episode)).ok(),
                owner_slot,
            },
            E::EntityCreated(_) | E::EntityRemoved(_) | E::UnitIndexChanged { .. } => {
                Data::Lifecycle {}
            }
        }
    }

    fn gameplay(&self, kind: &GameplayKind, check: &mut Check) -> Data {
        use GameplayKind as G;
        match kind {
            G::Kill(k) => {
                let mut text = |field, value: &Option<Box<[u8]>>| {
                    value.as_deref().map(|bytes| check.text(field, bytes))
                };
                Data::Kill {
                    credited_slot: k.offender_player,
                    offender: k.offender.map(|u| self.unit(u)),
                    victim: k.victim.map(|u| self.unit(u)),
                    victim_slot_hint: k.victim_player_hint,
                    projectile_kind: k.projectile_kind,
                    death_reason: k.death_reason,
                    offender_model: text("offender_model", &k.offender_vehicle),
                    projectile_name: text("projectile_name", &k.projectile_name),
                    victim_name: text("victim_name", &k.victim_name),
                }
            }
            G::Award(a) => Data::Award {
                slot: a.player,
                award: a.award.as_deref().map(|bytes| check.text("award", bytes)),
                stage: a.stage,
                wp: a.wp,
                exp: a.exp,
            },
            G::SevereDamage(d) => Data::SevereDamage(self.notice(d, check)),
            G::CriticalDamage(d) => Data::CriticalDamage(self.notice(d, check)),
            G::Hit(h) => Data::Hit {
                victim: self.target(h.victim),
                offender: h.offender.map(|u| self.unit(u)),
                spawner: h.spawner.map(|u| self.unit(u)),
                detail: h.detail.map(|d| HitDetail {
                    mission_seconds: check.number("mission_seconds", d.mission_seconds),
                    projectile_uid: d.projectile_uid,
                    props: d.props,
                    weapon_position: d.weapon.0,
                    position: check.vector("position", d.position),
                    flight: Flight::new(&d.flight, check),
                    part_count: d.part_count,
                    parts_reduced: d.parts_reduced,
                    parts_zeroed: d.parts_zeroed,
                }),
                parts: parts(&h.parts),
            },
            G::ClientHit(h) => Data::ClientHit {
                victim: self.target(h.recipient),
                detail: h.detail.map(|d| ClientHitDetail {
                    role: name(d.role),
                    mission_seconds: check.number("mission_seconds", d.mission_seconds),
                    projectile_uid: d.projectile_uid,
                    position: check.vector("position", d.position),
                    flight: Flight::new(&d.flight, check),
                    part_count: d.part_count,
                    parts_reduced: d.parts_reduced,
                    parts_zeroed: d.parts_zeroed,
                }),
                parts: parts(&h.parts),
            },
            G::PartKilled {
                target,
                part_id,
                global_part_id,
            } => Data::PartKilled {
                target: self.target(*target),
                part: *part_id,
                global_part: *global_part_id,
            },
            G::PartRestored {
                target,
                part_id,
                global_part_id,
                target_relative_hp,
            } => Data::PartRestored {
                target: self.target(*target),
                part: *part_id,
                global_part: *global_part_id,
                target_relative_hp: check.number("target_relative_hp", *target_relative_hp),
            },
            G::UnitRespawned(r) => Data::UnitRespawned {
                target: self.target(r.target),
                position: r.position.and_then(|p| check.vector("position", p)),
                in_air: r.in_air,
                spawn_base: r.spawn_base,
                spawn_area: r.spawn_area,
            },
            // Personal data, only on request.
            G::Chat(c) => Data::Chat {
                code: c.code,
                sender: self.options.names.then(|| check.text("sender", &c.sender)),
                text: self.options.chat.then(|| check.text("text", &c.text)),
                text_bytes: c.text.len(),
            },
            G::PlayerIdentified {
                slot,
                name,
                replaced,
            } => Data::PlayerIdentified {
                slot: slot.0,
                name: self.options.names.then(|| check.text("name", name)),
                replaced: *replaced,
            },
            G::BotFlag { slot, is_bot } => Data::BotFlag {
                slot: slot.0,
                is_bot: *is_bot,
            },
            G::UnitDead { target } => Data::UnitDead {
                target: self.target(*target),
            },
            G::DamageChanged(d) => Data::DamageChanged {
                target: self.target(d.target),
                unit_version: d.unit_version,
                part_count: d.part_count,
                lowered: d.lowered,
                raised: d.raised,
                zeroed: d.zeroed,
                left_zero: d.left_zero,
                state_changed: d.state_changed,
                parts: parts(&d.parts),
            },
            G::StatChanged {
                slot,
                stat,
                before,
                after,
            } => Data::StatChanged {
                slot: slot.0,
                stat: name(stat),
                before: *before,
                after: *after,
            },
            G::Lifecycle { event, owner_slot } => self.lifecycle(*event, *owner_slot),
        }
    }
}

fn firing(shot: &[Observation<Firing>], check: &mut Check) -> Data {
    match shot[0].value {
        Firing::SingleShot { weapon } => Data::SingleShot {
            weapon_number: weapon.0,
        },
        Firing::Trigger { trigger, pressed } => Data::Trigger {
            trigger: trigger.0,
            pressed,
        },
        Firing::Bullet {
            position,
            velocity,
            indirect,
            ..
        } => {
            let bullets = shot.iter().filter_map(|f| match f.value {
                Firing::Bullet { props, .. } => Some(Bullet {
                    packet: f.at.stream_packet_index,
                    props,
                }),
                _ => None,
            });
            Data::Bullets {
                position: check.vector("position", position),
                velocity: check.vector("velocity", velocity),
                indirect,
                bullets: bullets.collect(),
            }
        }
        Firing::Launch { weapon, seconds } => Data::Launch {
            weapon: weapon.into(),
            seconds: check.number("seconds", seconds),
        },
    }
}
