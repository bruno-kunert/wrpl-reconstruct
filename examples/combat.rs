//! Guided missiles with their launchers, trajectories, hits and ends.
//!
//! Usage: `combat PART.wrpl...`

use std::error::Error;

use wrpl_reconstruct::combat::{Combat, Launch};
use wrpl_reconstruct::projectiles::Projectile;
use wrpl_reconstruct::weapons::WeaponRecords;
use wrpl_reconstruct::wrpl::weapon::trigger_name;
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Episode, Options, RecordingError, Report, reconstruct, replay_time};

fn main() -> Result<(), Box<dyn Error>> {
    let paths = std::env::args_os().skip(1);
    if paths.len() == 0 {
        return Err("usage: combat PART.wrpl...".into());
    }
    let recording = Recording::from_paths(paths, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        max_projectile_samples: 2_000_000,
        // Launch messages.
        max_weapon_observations: 10_000_000,
        // Without turret angles, which are most observations of ships.
        weapon_records: WeaponRecords {
            firings: true,
            ..WeaponRecords::NONE
        },
        // Hits.
        max_timeline_events: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let combat = report.combat();
    let projectiles = report.projectiles.as_ref().ok_or("requested above")?;
    for missile in projectiles.list.iter().filter(|p| p.is_missile()) {
        print(&report, &combat, missile);
    }
    if !report.is_clean() || projectiles.omitted > 0 {
        println!(
            "records can be missing: {:?}, {} omitted",
            report.completion.outcome, projectiles.omitted
        );
    }
    Ok(())
}

fn print(report: &Report, combat: &Combat<'_>, p: &Projectile) {
    let launcher = match p.launcher_episode {
        Ok(vehicle) => model(report, vehicle),
        Err(gap) => format!("an unresolved launcher ({gap:?})"),
    };
    println!(
        "{} {} {} by {launcher} of slot {:?}",
        time(replay_time(p.created.at)),
        trigger_name(p.weapon.trigger()).unwrap_or_default(),
        p.episode,
        p.launcher_slot,
    );
    match combat.launch_of(p) {
        Some(Launch::Message(message)) => {
            println!("  launch message at {}", time(message.time_ms()));
        }
        // Several fit, none was recorded, or missing records could fit too.
        other => println!("  no certain launch message: {other:?}"),
    }
    println!("  {} samples, end: {:?}", p.samples.len(), p.end());
    for (event, hit) in combat.hits_of(p) {
        let victim = hit.victim.episode().map(|v| model(report, v));
        let victim = victim.unwrap_or("an unknown unit".to_owned());
        println!("  hit {victim} at {}", time(event.time_ms()));
    }
    if combat.hits_incomplete(p) {
        println!("  more hits are possible");
    }
}

fn time(ms: Option<u32>) -> String {
    ms.map_or("no clock".to_owned(), |ms| {
        format!("{:.3} s", f64::from(ms) / 1000.0)
    })
}

fn model(report: &Report, vehicle: Episode) -> String {
    let model = report.vehicle(vehicle).and_then(|v| v.model.as_deref());
    model.unwrap_or(b"unknown model").escape_ascii().to_string()
}
