//! The synthetic recording of the README reconstructs as described there.

#[path = "../examples/demo_recording.rs"]
#[allow(dead_code)]
mod demo;

use wrpl::Limits;
use wrpl::recording::Recording;
use wrpl_reconstruct::stats::Stat;
use wrpl_reconstruct::timeline::GameplayKind;
use wrpl_reconstruct::{Association, EventKind, Options, PlayerSlot, UnitState, reconstruct};

#[test]
fn demo_recording_is_complete_and_consistent() {
    let parts = demo::parts();
    let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let options = Options {
        snapshot_times_ms: vec![70_000],
        max_track_points: 10_000,
        max_timeline_events: 10_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).unwrap();
    assert!(report.is_clean(), "{:?}", report.completion);
    assert!(report.coverage.issues.is_empty());
    assert_eq!(report.tracks.len(), 5);

    // Slot 2 was shot down at 62 s and respawned at 75 s.
    let world = report.snapshot(70_000).unwrap().state.as_ref().unwrap();
    let Association::Resolved(episode) = world.player(PlayerSlot(2)).unwrap().association else {
        panic!("slot 2 has a vehicle");
    };
    let vehicle = world.entity(episode.entity).unwrap().vehicle.as_ref();
    assert_eq!(vehicle.unwrap().state.unwrap().value, UnitState::Dead);

    let timeline = report.timeline.as_ref().unwrap();
    assert!(timeline.issues.is_empty());
    let count =
        |f: fn(&GameplayKind) -> bool| timeline.events.iter().filter(|e| f(&e.kind)).count();
    assert_eq!(count(|k| matches!(k, GameplayKind::Kill(_))), 4);
    let died = |k: &GameplayKind| {
        matches!(
            k,
            GameplayKind::Lifecycle {
                event: EventKind::VehicleDied { .. },
                ..
            }
        )
    };
    assert_eq!(count(died), 4);

    let results = report.final_results(&recording).unwrap().unwrap();
    assert!(results.is_final);
    for (row, player) in results.rows.iter().zip(results.join(&timeline.players)) {
        let player = &timeline.players[player.unwrap()];
        for stat in [Stat::Score, Stat::Kills, Stat::Deaths, Stat::AiGroundKills] {
            assert_eq!(player.stats.get(&stat), row.values.get(&stat));
        }
    }
}
