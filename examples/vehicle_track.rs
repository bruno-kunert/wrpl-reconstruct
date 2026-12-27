//! Recorded movement and lifecycle of one vehicle.
//!
//! Usage: `vehicle_track INDEX:GENERATION PART.wrpl...`
//! The `world_at` example prints vehicle IDs in this form.

use std::error::Error;
use std::ffi::OsStr;

use wrpl_reconstruct::wrpl::{Limits, ecs::EntityId, recording::Recording};
use wrpl_reconstruct::{EventKind, GroundSource, Motion, Options, RecordingError, reconstruct};

fn parse_id(arg: &OsStr) -> Option<EntityId> {
    let (index, generation) = arg.to_str()?.split_once(':')?;
    let index: u32 = index.parse().ok().filter(|&i| i < 1 << 20)?;
    let generation: u32 = generation.parse().ok().filter(|&g| g < 1 << 10)?;
    Some(EntityId(index << 10 | generation))
}

const USAGE: &str = "usage: vehicle_track INDEX:GENERATION PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let id = args.next().and_then(|a| parse_id(&a)).ok_or(USAGE)?;
    if args.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(args, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        max_track_points: 1_000_000,
        track_entities: Some([id].into()),
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    if !report.reached_end() {
        println!("incomplete recording: {:?}", report.completion.outcome);
    }

    let mut known = false;
    for vehicle in report.vehicles.iter().filter(|v| v.episode.entity == id) {
        known = true;
        let model = vehicle.model.as_deref().unwrap_or(b"unavailable");
        println!("vehicle {} {}", vehicle.episode, model.escape_ascii());
    }
    if !known {
        return Err("no vehicle with this ID was recorded".into());
    }
    for event in report.entity_history(id) {
        let text = match event.value {
            EventKind::EntityCreated(episode) => format!("{episode} created"),
            EventKind::EntityRemoved(episode) => format!("{episode} removed"),
            EventKind::OwnerClaimChanged {
                owner_slot: Some(slot),
                ..
            } => format!("owner claim: slot {slot}"),
            EventKind::OwnedUnitObserved { slot, .. } => format!("referenced by slot {}", slot.0),
            EventKind::UnitStatusObserved { state, .. } => format!("state {state:?}"),
            _ => continue,
        };
        match event.time_ms() {
            Some(ms) => println!("{ms:>8} ms  {text}"),
            None => println!(" untimed     {text}"),
        }
    }
    // A reused ID has one track per episode. Carriers keep separate histories.
    for track in report.tracks_of(id) {
        println!("track {}: {} points", track.episode, track.points.len());
        println!("time_ms,carrier,x,y,z,frame,speed_mps,provenance");
        for point in &track.points {
            let pose = point.motion.pose();
            let [x, y, z] = pose.position;
            let speed = pose.velocity.iter().map(|v| v * v).sum::<f32>().sqrt();
            let time = point.time_ms().map_or(String::new(), |t| t.to_string());
            let carrier = match &point.motion {
                Motion::Aircraft(_) => "aircraft",
                Motion::Ground(g) if g.source == GroundSource::F074 => "f074",
                Motion::Ground(_) => "f073",
            };
            println!(
                "{time},{carrier},{x},{y},{z},{:?},{speed},{:?}",
                pose.frame, point.provenance
            );
        }
    }
    println!(
        "omitted: {} points, {} events of all entities",
        report.coverage.omitted_track_points, report.coverage.omitted_events
    );
    for (issue, detail) in &report.coverage.issues {
        println!("issue {issue:?}: {}", detail.count);
    }
    Ok(())
}
