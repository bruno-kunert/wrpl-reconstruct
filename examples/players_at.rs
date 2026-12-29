//! What is recorded about every player at one time: the game's bot flag, camera, aim
//! and gun of the vehicle, and the hits in the seconds before.
//!
//! Usage: `players_at TIME_MS PART.wrpl...`
//!
//! A flag, camera or aim that is not known is printed with its reason.

use std::error::Error;

use wrpl_reconstruct::players::{Player, PlayerEvent};
use wrpl_reconstruct::timeline::HitFlight;
use wrpl_reconstruct::weapons::{TurretSlot, WeaponRecords};
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Moment, Options, RecordingError, Report, reconstruct};

const USAGE: &str = "usage: players_at TIME_MS PART.wrpl...";
/// Hits up to this long before the time are printed.
const RECENT_MS: u32 = 10_000;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let time_ms: u32 = args
        .next()
        .and_then(|a| a.to_str()?.parse().ok())
        .ok_or(USAGE)?;
    if args.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(args, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        max_timeline_events: 1_000_000,
        max_weapon_observations: 40_000_000,
        weapon_records: WeaponRecords {
            views: true,
            turrets: true,
            ..WeaponRecords::NONE
        },
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    if report.final_state.summary.through_ms < Some(time_ms) {
        return Err("the recording ends before this time".into());
    }
    let combat = report.combat();
    let players = combat.players().ok_or("requested above")?;
    for player in players.list() {
        // Several accounts can have had the slot. Only its holder is of interest.
        match players.at(player.id.slot, Moment::Time(time_ms)) {
            Ok(holder) if holder.id == player.id => print(&report, player, time_ms),
            Ok(_) => {}
            Err(gap) => println!("player {}: not known, {gap:?}", player.id),
        }
    }
    if !players.sources.are_whole() {
        println!("records can be missing: {:?}", players.sources);
    }
    Ok(())
}

fn print(report: &Report, player: &Player<'_>, time_ms: u32) {
    let at = Moment::Time(time_ms);
    match player.bot_flag_at(at) {
        Ok(flag) => println!("player {}: bot flag {}", player.id, flag.value),
        // Not the same as a flag that is not set.
        Err(gap) => println!("player {}: bot flag not known, {gap:?}", player.id),
    }
    match player.view_at(at) {
        Ok(view) => {
            let age = view.freshness(time_ms);
            println!("  aim {:.3?}, {age:?}", view.value.aim);
            println!("  camera {:.2?}, {age:?}", view.value.camera);
        }
        Err(gap) => println!("  no aim and camera, {gap:?}"),
    }
    // Relative to the mount, unlike the aim. See `TurretAngles::direction`.
    if let Ok(Some(own)) = player.vehicle_at(at)
        && let Some(vehicle) = report.weapons.iter().find_map(|w| w.vehicle(own.episode))
        && let Some(state) = vehicle.at(at)
        && let Some(gun) = vehicle.turret(&state.value, TurretSlot(0))
    {
        let age = state.freshness(time_ms);
        println!("  gun at {:?}, {age:?}", gun.current());
        println!("  gun driven to {:?}", gun.commanded());
    } else {
        // Aircraft have no turrets in their records.
        println!("  gun not known");
    }
    for entry in &player.history {
        let recent = time_ms.saturating_sub(RECENT_MS)..=time_ms;
        let Some(ms) = entry.time_ms().filter(|ms| recent.contains(ms)) else {
            continue;
        };
        // The recording holds some messages twice.
        if entry.repeat_of().is_some() {
            continue;
        }
        let (what, hit) = match entry.event {
            PlayerEvent::HitDealt(hit, _) => ("dealt", hit),
            PlayerEvent::HitReceived(hit) => ("received", hit),
            _ => continue,
        };
        match hit.detail {
            Some(detail) => println!("  hit {what} at {ms} ms{}", flight(&detail.flight)),
            None => println!("  hit {what} at {ms} ms, not decoded"),
        }
    }
}

/// The recorded values of a hit. None of them is a distance between the vehicles.
fn flight(flight: &HitFlight) -> String {
    let how = match flight.is_explosion {
        Some(true) => ", by an explosion",
        Some(false) => ", direct",
        None => "",
    };
    let value = |name, value: Option<f32>, unit| match value {
        Some(value) => format!(", {name} {value:.0} {unit}"),
        None => format!(", {name} not recorded"),
    };
    let start = match flight.start {
        Some(start) => {
            let speed = start.horizontal_speed.hypot(start.vertical_speed);
            format!(", fired with {speed:.0} m/s")
        }
        None => ", start not known".to_owned(),
    };
    [
        how.to_owned(),
        value("speed", flight.speed, "m/s"),
        value("from the launch", flight.distance_from_launch, "m"),
        start,
    ]
    .concat()
}
