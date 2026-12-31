//! Recorded states of vehicles. A value has one row with its first and last packet.

use std::io::Write;

use serde::Serialize;
use wrpl::ecs::{AmmoStowageAmount, AmmoStowageSlot};
use wrpl::recording::PacketProvenance;

use super::rows::Place;
use super::value::name;
use super::{ExportError, Exporter, Rows};
use crate::vehicle_state::{Countdown, Span, VehicleHistory, WeaponPlace};

#[derive(Serialize)]
struct StateRow<'a> {
    vehicle: &'a str,
    first: Place,
    last: Place,
    #[serde(flatten)]
    data: Data<'a>,
}

/// The reconstruction keeps only finite numbers.
#[derive(Serialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
enum Data<'a> {
    Load {
        turret_slot: Option<u8>,
        weapon_position: Option<u32>,
        rounds: Option<u32>,
        by_set: &'a [Option<u32>],
        bullet_set: Option<u8>,
        next_bullet_set: Option<u8>,
        start_seconds: Option<f32>,
        ready_seconds: Option<f32>,
    },
    Repair(Left),
    RepairEnd {
        completed: Option<bool>,
        restored_parts: usize,
    },
    PartRestored {
        part_id: i16,
        global_part_id: i16,
        relative_hp: f32,
    },
    Replenishment {
        weapons: String,
        #[serde(flatten)]
        left: Left,
        end: Option<String>,
    },
    Crew {
        alive: u16,
        healing_ready_seconds: Option<f32>,
        members: Vec<Member>,
    },
    Healing(Left),
    HealingPart {
        global_part_id: Option<i16>,
    },
    Regenerating {
        value: bool,
    },
    Fire {
        is_burning: bool,
        parts: Vec<Burning>,
    },
    Extinguisher {
        count: u32,
        seconds: Option<f32>,
        crew_busy_seconds: Option<f32>,
        ready_seconds: Option<f32>,
    },
    ExtinguishingEnd {
        completed: Option<bool>,
    },
    Stowage {
        timer_seconds: &'a [Option<f32>],
        places: Vec<Option<Stowed>>,
    },
}

/// A countdown at its first and last record.
#[derive(Serialize)]
struct Left {
    seconds: Option<f32>,
    last_seconds: Option<f32>,
}

impl From<Countdown> for Left {
    fn from(countdown: Countdown) -> Self {
        Self {
            seconds: countdown.seconds,
            last_seconds: countdown.last_seconds,
        }
    }
}

#[derive(Serialize)]
struct Member {
    /// `None` for a vacant position.
    occupant: Option<u8>,
    lost: bool,
    regenerating_flag: bool,
    replacement_seconds: Option<f32>,
}

#[derive(Serialize)]
struct Burning {
    part_id: i16,
    global_part_id: i16,
    fire_params_id: i32,
}

#[derive(Serialize)]
struct Stowed {
    raw_kind: u8,
    /// `None` for as many as the place holds, which is not recorded.
    amount: Option<i32>,
}

impl Exporter<'_> {
    pub(super) fn vehicle_states<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        let vehicles = self.report.vehicle_states.iter().flat_map(|s| &s.vehicles);
        for vehicle in vehicles.filter(|v| self.has_vehicle(v.episode)) {
            write_states(vehicle, rows)?;
        }
        Ok(())
    }
}

fn write_states<W: Write>(v: &VehicleHistory, rows: &mut Rows<W>) -> Result<(), ExportError> {
    let vehicle = &v.episode.to_string();
    let mut put = |first: PacketProvenance, last: PacketProvenance, data| {
        rows.push(&StateRow {
            vehicle,
            first: first.into(),
            last: last.into(),
            data,
        })
    };
    for weapon in &v.weapons {
        let (turret_slot, weapon_position) = match weapon.weapon {
            WeaponPlace::Turret(slot) => (Some(slot.0), None),
            WeaponPlace::List(position) => (None, Some(position.0)),
        };
        for Span { value, first, last } in &weapon.loads {
            let loading = value.loading;
            let data = Data::Load {
                turret_slot,
                weapon_position,
                rounds: value.rounds,
                by_set: &value.by_set,
                bullet_set: loading.map(|l| l.bullet_set),
                next_bullet_set: loading.map(|l| l.next_bullet_set),
                start_seconds: loading.and_then(|l| l.start_seconds),
                ready_seconds: loading.and_then(|l| l.ready_seconds),
            };
            put(*first, *last, data)?;
        }
    }
    for span in &v.repair {
        put(span.first, span.last, Data::Repair(span.value.into()))?;
    }
    for repair in v.repairs() {
        if let Some(end) = repair.end {
            let data = Data::RepairEnd {
                completed: repair.is_completed(),
                restored_parts: repair.restored.len(),
            };
            put(end, end, data)?;
        }
    }
    for part in &v.restored {
        let data = Data::PartRestored {
            part_id: part.value.part_id,
            global_part_id: part.value.global_part_id,
            relative_hp: part.value.target_relative_hp,
        };
        put(part.at, part.at, data)?;
    }
    for group in &v.replenishment {
        let mut ends = group.ends().peekable();
        for span in &group.countdown {
            let end = ends.next_if(|(running, _)| std::ptr::eq(*running, span));
            let data = Data::Replenishment {
                weapons: name(group.kind),
                left: span.value.into(),
                end: end.and_then(|(_, end)| end).map(name),
            };
            put(span.first, span.last, data)?;
        }
    }
    for Span { value, first, last } in &v.crew {
        let members = value.members.iter().map(|m| Member {
            occupant: Some(m.occupant_slot).filter(|&slot| slot != u8::MAX),
            lost: m.incapacitated,
            regenerating_flag: m.regenerating(),
            replacement_seconds: m.replacement_seconds.filter(|s| *s >= 0.0),
        });
        let data = Data::Crew {
            alive: value.alive,
            healing_ready_seconds: value.healing_ready_seconds,
            members: members.collect(),
        };
        put(*first, *last, data)?;
    }
    for span in &v.healing {
        put(span.first, span.last, Data::Healing(span.value.into()))?;
    }
    for span in &v.healing_part {
        let global_part_id = span.value;
        put(span.first, span.last, Data::HealingPart { global_part_id })?;
    }
    for span in &v.regenerating {
        let value = span.value;
        put(span.first, span.last, Data::Regenerating { value })?;
    }
    for Span { value, first, last } in &v.fire {
        let parts = value.parts.iter().map(|part| Burning {
            part_id: part.part_id,
            global_part_id: part.global_part_id,
            fire_params_id: part.fire_params_id,
        });
        let data = Data::Fire {
            is_burning: value.is_burning,
            parts: parts.collect(),
        };
        put(*first, *last, data)?;
    }
    for Span { value, first, last } in &v.extinguisher {
        let data = Data::Extinguisher {
            count: value.count,
            seconds: value.seconds,
            crew_busy_seconds: value.crew_busy_seconds,
            ready_seconds: value.ready_seconds,
        };
        put(*first, *last, data)?;
    }
    for used in v.extinguishings() {
        if let Some(end) = used.end {
            let completed = used.is_completed();
            put(end.first, end.first, Data::ExtinguishingEnd { completed })?;
        }
    }
    for Span { value, first, last } in &v.stowage {
        let places = value.places.iter().map(|place| match *place {
            AmmoStowageSlot::Empty => None,
            AmmoStowageSlot::NonEmpty { slot_byte, amount } => Some(Stowed {
                raw_kind: slot_byte,
                amount: match amount {
                    AmmoStowageAmount::AtCapacity => None,
                    AmmoStowageAmount::Explicit(amount) => Some(amount),
                },
            }),
        });
        let data = Data::Stowage {
            timer_seconds: &value.timer_seconds,
            places: places.collect(),
        };
        put(*first, *last, data)?;
    }
    Ok(())
}
