//! World state at a packet-clock time.
//!
//! Usage: `world_at TIME_MS PART.wrpl...`

use std::error::Error;

use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Association, Options, RecordingError, reconstruct};

const USAGE: &str = "usage: world_at TIME_MS PART.wrpl...";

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
        snapshot_times_ms: vec![time_ms],
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let snapshot = report.snapshot(time_ms).ok_or("snapshot not requested")?;
    println!("{time_ms} ms: {:?}", snapshot.status);
    let Some(world) = &snapshot.state else {
        return Err(format!(
            "no state at {time_ms} ms, recording {:?} at {:?} ms",
            report.completion.outcome, report.final_state.summary.through_ms
        )
        .into());
    };

    for (entity, vehicle) in world.vehicles() {
        let id = entity.episode.entity;
        print!("vehicle {}:{}", id.index(), id.generation());
        if let Some(model) = report
            .vehicle(entity.episode)
            .and_then(|v| v.model.as_ref())
        {
            print!(" {}", model.escape_ascii());
        }
        if let Some(state) = vehicle.state {
            print!(" {:?}", state.value);
        }
        for motion in vehicle.motion() {
            let pose = motion.value.pose();
            let [x, y, z] = pose.position;
            print!(
                " ({x:.0}, {y:.0}, {z:.0}) {:?} {:?}",
                pose.frame,
                motion.freshness(time_ms)
            );
        }
        println!();
    }
    for player in &world.players {
        match player.association {
            Association::Resolved(episode) => println!(
                "player slot {} in vehicle {}:{}",
                player.slot.0,
                episode.entity.index(),
                episode.entity.generation()
            ),
            other => println!("player slot {} {other:?}", player.slot.0),
        }
    }
    for (issue, detail) in &report.coverage.issues {
        println!("issue {issue:?}: {}", detail.count);
    }
    Ok(())
}
