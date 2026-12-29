//! What a recording says about the player of one slot, in its order.
//!
//! Usage: `player_timeline SLOT PART.wrpl...`
//!
//! Each line has the time, the kind of evidence, the player's vehicle and the
//! event. Frequent events are only counted.

use std::error::Error;

use wrpl_reconstruct::players::{Player, PlayerEvent as E};
use wrpl_reconstruct::weapons::{Firing, WeaponRecords};
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Episode, Options, PlayerSlot, RecordingError, Report, reconstruct};

const USAGE: &str = "usage: player_timeline SLOT PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let slot = args.next().and_then(|a| a.to_str()?.parse().ok());
    let slot = PlayerSlot(slot.ok_or(USAGE)?);
    if args.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(args, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        // Required for player histories.
        max_timeline_events: 1_000_000,
        // Optional: firing and projectiles.
        max_weapon_observations: 10_000_000,
        // Without turret angles, which are most observations of ships.
        weapon_records: WeaponRecords {
            firings: true,
            ..WeaponRecords::NONE
        },
        max_projectile_samples: 2_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let combat = report.combat();
    let players = combat.players().ok_or("requested above")?;
    let of_slot = players.of_slot(slot);
    if of_slot.is_empty() {
        let known: Vec<u16> = players.list().iter().map(|p| p.id.slot.0).collect();
        return Err(format!("nothing about slot {}, known: {known:?}", slot.0).into());
    }
    // One player for each account that held the slot.
    for player in of_slot {
        print(&report, player);
    }
    if !players.sources.are_whole() {
        println!("records can be missing: {:?}", players.sources);
    }
    Ok(())
}

fn print(report: &Report, player: &Player<'_>) {
    println!("player {}", player.id);
    let mut other = 0;
    for entry in &player.history {
        // An identical copy of a message.
        if entry.repeat_of().is_some() {
            other += 1;
            continue;
        }
        // An older vehicle of the player can still cause records.
        let own = entry
            .vehicle
            .map_or("slot".to_owned(), |v| model(report, v));
        let text = match entry.event {
            E::VehicleEstablished { .. } => format!("vehicle {own}"),
            E::Respawned(_) => format!("respawn of {own}"),
            E::VehicleDied(state) => format!("{own} is {state:?}"),
            E::Fired(shot) => match shot[0].value {
                Firing::Launch { .. } => "launch message".to_owned(),
                _ => {
                    other += 1;
                    continue;
                }
            },
            E::ProjectileLaunched(p) => format!("launched {:?} {}", p.class, p.episode),
            E::ProjectileExploded(p, _) => format!("{} exploded", p.episode),
            E::HitDealt(hit, _) => {
                let victim = hit.victim.episode().map(|v| model(report, v));
                format!("hit {}", victim.unwrap_or("an unknown unit".to_owned()))
            }
            E::HitReceived(_) => format!("{own} was hit"),
            E::KillCredited(_) => "credited with a kill".to_owned(),
            E::VehicleKilled(_) => format!("{own} was killed"),
            E::Statistic {
                stat,
                before,
                after,
            } => format!("{stat:?} {before} to {after}"),
            _ => {
                other += 1;
                continue;
            }
        };
        let time = match entry.time_ms() {
            Some(ms) => format!("{:.3}", f64::from(ms) / 1000.0),
            None => "untimed".to_owned(),
        };
        let vehicle = match entry.current {
            Ok(vehicle) => vehicle.to_string(),
            Err(gap) => format!("({gap:?})"),
        };
        let doubt = match entry.unconfirmed {
            true => " [perhaps another account since the missing part]",
            false => "",
        };
        let basis = format!("{:?}", entry.event.basis());
        println!("{time:>9}  {basis:<10}  {vehicle:<12}  {text}{doubt}");
    }
    println!("{other} other entries");
}

/// The last part of the recorded model path.
fn model(report: &Report, vehicle: Episode) -> String {
    let path = report.vehicle(vehicle).and_then(|v| v.model.as_deref());
    let name = path.and_then(|p| p.rsplit(|&b| b == b'/').next());
    name.unwrap_or(b"unknown model").escape_ascii().to_string()
}
