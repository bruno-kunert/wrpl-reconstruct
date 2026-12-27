//! State, movement, gameplay, results and diagnostics from one pass.
//!
//! Usage: `reconstruction_summary PART.wrpl...`

use std::error::Error;

use wrpl_reconstruct::timeline::GameplayKind;
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Metric, Options, RecordingError, reconstruct};

const USAGE: &str = "usage: reconstruction_summary PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let parts = std::env::args_os().skip(1);
    if parts.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(parts, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        max_track_points: 10_000_000,
        max_timeline_events: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;

    let end = &report.final_state.summary;
    println!(
        "format {:#x}, clean {}, outcome {:?}, end {:?} ms",
        recording.identity().version,
        report.is_clean(),
        report.completion.outcome,
        end.through_ms
    );
    println!(
        "final: {} vehicles ({} dead), {} players with a resolved vehicle",
        end.live_vehicles, end.vehicles_dead, end.resolved_associations
    );
    // Totals, whatever the limits omit.
    let count = |metric| report.coverage.metrics.get(&metric).unwrap_or(&0);
    println!(
        "vehicles: {} identified, {} deaths, {} first observed dead, {} removals",
        count(Metric::VehicleIdentified),
        count(Metric::VehicleDied),
        count(Metric::VehicleFirstObservedDead),
        count(Metric::VehicleRemoved)
    );
    println!(
        "movement: {} points in {} tracks",
        report.tracks.iter().map(|t| t.points.len()).sum::<usize>(),
        report.tracks.len()
    );

    let timeline = report.timeline.as_ref().ok_or("timeline not requested")?;
    let kills = timeline
        .events
        .iter()
        .filter(|e| matches!(e.kind, GameplayKind::Kill(_)))
        .count();
    println!(
        "gameplay: {} entries, {kills} kill messages",
        timeline.events.len()
    );
    let results = report.final_results(&recording);
    match results.map_err(|e| e.to_string())? {
        Some(results) => {
            let joined = results.join(&timeline.players);
            println!(
                "results: {} rows, {} joined to a slot, final {}",
                results.rows.len() + results.omitted_rows,
                joined.iter().flatten().count(),
                results.is_final
            );
        }
        None => println!("results: absent"),
    }

    println!(
        "omitted: {} vehicle descriptions, {} track points, {} timeline entries",
        report.coverage.omitted_vehicles,
        report.coverage.omitted_track_points,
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
