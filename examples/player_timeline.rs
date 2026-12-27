//! Vehicles, kills and statistics of one session-local player slot.
//!
//! Usage: `player_timeline SLOT PART.wrpl...`

use std::error::Error;

use wrpl_reconstruct::timeline::GameplayKind;
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Episode, EventKind, Options, PlayerSlot, RecordingError, reconstruct};

const USAGE: &str = "usage: player_timeline SLOT PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let slot = args
        .next()
        .and_then(|a| a.to_str()?.parse().ok())
        .map(PlayerSlot)
        .ok_or(USAGE)?;
    if args.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(args, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        max_timeline_events: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let timeline = report.timeline.as_ref().ok_or("timeline not requested")?;
    if !report.reached_end() {
        println!("incomplete recording: {:?}", report.completion.outcome);
    }
    if timeline.player_history(slot).next().is_none() {
        let known: Vec<u16> = timeline.players.iter().map(|p| p.slot.0).collect();
        return Err(format!("no entry names slot {}, player slots: {known:?}", slot.0).into());
    }
    let vehicle = |episode: Episode| {
        let model = report.vehicle(episode).and_then(|v| v.model.as_deref());
        format!(
            "{episode} {}",
            model.unwrap_or(b"unavailable").escape_ascii()
        )
    };

    // The history also holds entries about vehicles whose owner claim names the
    // slot, so a reference in it can belong to another slot.
    let credited = Some(i32::from(slot.0));
    let mut other = 0;
    for entry in timeline.player_history(slot) {
        let text = match &entry.kind {
            GameplayKind::Lifecycle {
                event:
                    EventKind::OwnedUnitObserved {
                        slot: by,
                        entity,
                        episode,
                    },
                ..
            } if *by == slot => match (entity.0, episode) {
                (0, _) => "vehicle reference cleared".to_owned(),
                (_, Some(episode)) => format!("references vehicle {}", vehicle(*episode)),
                (_, None) => format!(
                    "references {}:{}, not live",
                    entity.index(),
                    entity.generation()
                ),
            },
            GameplayKind::Lifecycle {
                event: EventKind::OwnedUnitBound { slot: by, episode },
                ..
            } if *by == slot => format!("referenced vehicle created: {}", vehicle(*episode)),
            // Includes a vehicle first observed dead, which has no death event.
            GameplayKind::Lifecycle {
                event: EventKind::UnitStatusObserved { episode, state },
                ..
            } => format!("owned vehicle {episode} observed {state:?}"),
            GameplayKind::Lifecycle {
                event: EventKind::VehicleRemoved { episode, .. },
                ..
            } => format!("owned vehicle {episode} removed"),
            GameplayKind::Kill(kill) if kill.offender_player == credited => {
                "credited with a kill".to_owned()
            }
            GameplayKind::Kill(_) => "named in a kill".to_owned(),
            GameplayKind::StatChanged {
                stat,
                before,
                after,
                ..
            } => format!("{stat:?} {before} to {after}"),
            _ => {
                other += 1;
                continue;
            }
        };
        match entry.time_ms() {
            Some(ms) => println!("{ms:>8} ms  {text}"),
            None => println!(" untimed     {text}"),
        }
    }
    println!(
        "{other} other entries, {} omitted for all players",
        timeline.omitted_events
    );
    for (issue, detail) in &report.coverage.issues {
        println!("issue {issue:?}: {}", detail.count);
    }
    for (issue, count) in &timeline.issues {
        println!("timeline issue {issue:?}: {count}");
    }
    Ok(())
}
