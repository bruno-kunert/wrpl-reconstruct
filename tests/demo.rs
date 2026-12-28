//! The synthetic recording of the README reconstructs as described there.

#[path = "../examples/demo_recording.rs"]
#[allow(dead_code)]
mod demo;

use wrpl::Limits;
use wrpl::recording::Recording;
use wrpl_reconstruct::combat::Launch;
use wrpl_reconstruct::mission::Team;
use wrpl_reconstruct::players::{PlayerEntry, PlayerEvent};
use wrpl_reconstruct::projectiles::ProjectileEnd;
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
        max_weapon_observations: 10_000,
        max_projectile_samples: 10_000,
        max_mission_events: 10_000,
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
    for (row, player) in results.rows.iter().zip(results.join(timeline)) {
        let player = &timeline.players[player.unwrap()];
        for stat in [
            Stat::Score,
            Stat::Kills,
            Stat::Deaths,
            Stat::AiGroundKills,
            Stat::CaptureZone,
        ] {
            assert_eq!(player.stats.get(&stat), row.values.get(&stat));
        }
    }

    // Dana's missile hits Ada.
    let combat = report.combat();
    let [missile] = &report.projectiles.as_ref().unwrap().list[..] else {
        panic!("one projectile");
    };
    assert!(missile.is_missile() && missile.end() == ProjectileEnd::Explosion);
    assert!(matches!(
        combat.launch_of(missile),
        Some(Launch::Message(_))
    ));
    assert_eq!(combat.hits_of(missile).count(), 1);
    let players = combat.players().unwrap();
    assert!(players.sources.are_whole(), "{:?}", players.sources);
    let [dana] = players.of_slot(PlayerSlot(3)) else {
        panic!("one player");
    };
    let launched = |e: &&PlayerEntry<'_>| matches!(e.event, PlayerEvent::ProjectileLaunched(_));
    assert_eq!(dana.history.iter().filter(launched).count(), 1);

    let mission = report.mission.as_ref().unwrap();
    assert_eq!((mission.decode_errors, mission.unresolved), (0, 0));
    let captures = players.captures().unwrap();
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].credited[0].slot, PlayerSlot(0));
    let outcome = players.outcome(Some(&results));
    assert_eq!(outcome.winner(), Ok(Team(2)));
}
