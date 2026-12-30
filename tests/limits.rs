//! The memory that all lists of a report share, on synthetic recordings.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::FORMAT_18C37;
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::players::Source;
use wrpl_reconstruct::{CutoffStatus, Moment, Options, Report, reconstruct};

mod support;
use support::*;

const FORMAT: u32 = FORMAT_18C37;
const A: EntityId = EntityId(20 << 10);
const SHOT: EntityId = EntityId(30 << 10);

/// Every list, with limits that only the shared one can reach first.
fn everything(max_retained_bytes: usize) -> Options {
    Options {
        max_events: usize::MAX,
        max_track_points: usize::MAX,
        max_world_changes: usize::MAX,
        max_timeline_events: usize::MAX,
        max_weapon_observations: usize::MAX,
        max_projectile_samples: usize::MAX,
        max_vehicle_states: usize::MAX,
        max_mission_events: usize::MAX,
        max_retained_bytes,
        ..Options::default()
    }
}

fn run(packets: &[Packet], options: Options) -> Report {
    let first = EntityId(29 << 10);
    let mut all = vec![
        (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
        (PacketType::Ecs, Some(0), create(A, true, 7, 3, 3)),
        (
            PacketType::Ecs,
            Some(0),
            create_rocket(first, true, A, 8, false, [0.0; 3]),
        ),
        (PacketType::Mpi, Some(0), owned(3, A)),
    ];
    all.extend_from_slice(packets);
    all.push(end(1_000_000));
    let part = part(FORMAT, 0, SERVER_PLAYER_NO, all);
    let recording = Recording::open([&part[..]], Limits::default()).unwrap();
    reconstruct(&recording, options).unwrap()
}

/// The same few packets again and again, one millisecond apart.
fn repeated(n: usize, packets: &[(PacketType, Vec<u8>)]) -> Vec<Packet> {
    let all = packets.iter().cycle().take(n * packets.len());
    let timed = all.zip(1..);
    timed
        .map(|((kind, data), time)| (*kind, Some(time), data.clone()))
        .collect()
}

#[test]
fn whatever_fills_the_lists_they_share_one_limit() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    let long = b"ab".map(|c| replicas(&[task(FORMAT, 1, 1, &[c; 5000])]));
    let shot = |define| create_rocket(SHOT, define, A, 8, false, [0.0; 3]);
    let slots = [Some(([1; 2], [1; 2])); 4];
    let turrets = ground_slots(
        FORMAT,
        id::GROUND_SYNC,
        1,
        0,
        4,
        &ground_state([0; 3], &slots, &[]),
    );
    let members = [(0, false, -1.0); 4];
    let cases = [
        vec![(Mpi, long[0].clone()), (Mpi, long[1].clone())],
        vec![(Mpi, byte_fields(A, id::UNIT_SINGLE_SHOT, &[1]))],
        vec![(Mpi, view(A, [0.0, 0.0, 1.0]))],
        vec![(Mpi, turrets)],
        vec![(Mpi, crew(A, 1, &members)), (Mpi, crew(A, 2, &members))],
        vec![(Ecs, part_restored(A, 1, 1, 1.0))],
        vec![
            (Ecs, fire_sync(A, true, &[1, 2, 3])),
            (Ecs, fire_sync(A, false, &[])),
        ],
        vec![
            (Ecs, stowage_sync(A, &[None], &[None; 40])),
            (Ecs, stowage_sync(A, &[Some(1.0)], &[None; 40])),
        ],
        vec![(AircraftSmall, aircraft_at(FORMAT, 7, [1.0; 3]))],
        vec![(Mpi, kill(7, 7))],
        vec![(Mpi, status(A, 0)), (Mpi, status(A, 2))],
        vec![(Ecs, shot(false)), (Ecs, destroy(SHOT))],
        vec![
            (Ecs, destroy(A)),
            (Ecs, create(A, false, 7, 3, 3)),
            (Mpi, owned(3, A)),
        ],
    ];
    for (i, case) in cases.iter().enumerate() {
        let packets = repeated(1000, case);
        let all = run(&packets, everything(usize::MAX));
        assert!(!all.retained.is_exhausted, "{i}");
        for bytes in [0, 20_000, 100_000] {
            let some = run(&packets, everything(bytes));
            assert!(all.retained.bytes > 100_000, "{i}: {:?}", all.retained);
            assert!(some.retained.is_exhausted, "{i}");
            assert!(some.retained.bytes <= bytes as u64, "{i}");
            assert_eq!(some.retained.limit, bytes as u64);
            // The state is never cut, and no list ends in silence.
            assert_eq!(some.final_state, all.final_state, "{i}");
            assert_eq!(some.coverage.metrics, all.coverage.metrics, "{i}");
            let shorter = |some: usize, all: usize, omitted: u64| {
                assert_eq!(some < all, omitted > 0, "{i}");
                assert!(some <= all);
            };
            let omitted = some.coverage.omitted_events;
            shorter(some.events.len(), all.events.len(), omitted);
            let (t, whole) = (some.timeline.unwrap(), all.timeline.as_ref().unwrap());
            shorter(t.events.len(), whole.events.len(), t.omitted_events);
            assert_eq!(t.events[..], whole.events[..t.events.len()]);
            let (m, whole) = (some.mission.unwrap(), all.mission.as_ref().unwrap());
            shorter(m.events.len(), whole.events.len(), m.omitted);
            let (p, whole) = (some.projectiles.unwrap(), all.projectiles.as_ref().unwrap());
            shorter(p.list.len(), whole.list.len(), p.omitted);
            let (w, whole) = (some.weapons.unwrap(), all.weapons.as_ref().unwrap());
            let count = |w: &wrpl_reconstruct::weapons::Weapons| {
                let of = w.vehicles.iter();
                of.map(|v| v.states.len() + v.firings.len() + v.views.len())
                    .sum()
            };
            shorter(count(&w), count(whole), w.omitted);
            let whole = all.vehicle_states.as_ref().unwrap();
            let s = some.vehicle_states.unwrap();
            let count = |s: &wrpl_reconstruct::vehicle_state::VehicleStates| {
                let of = s.vehicles.iter();
                of.map(|v| v.crew.len() + v.restored.len() + v.fire.len() + v.stowage.len())
                    .sum()
            };
            shorter(count(&s), count(whole), s.omitted);
            let points = |r: &[wrpl_reconstruct::Track]| r.iter().map(|t| t.points.len()).sum();
            shorter(
                points(&some.tracks),
                points(&all.tracks),
                some.coverage.omitted_track_points,
            );
        }
    }
}

#[test]
fn an_ended_history_and_timeline_say_so() {
    let packets = repeated(500, &[(PacketType::Mpi, status(A, 0))]);
    let report = run(&packets, everything(10_000));
    assert!(report.retained.is_exhausted);
    let last = Moment::Packet(400);
    assert!(report.world_at(Moment::Packet(2)).is_ok());
    assert_eq!(report.world_at(last), Err(CutoffStatus::NotRetained));
    assert_eq!(report.resolve(400).status, CutoffStatus::NotRetained);
    let packets = repeated(500, &[(PacketType::Mpi, kill(7, 7))]);
    let report = run(&packets, everything(100_000));
    let combat = report.combat();
    let sources = combat.players().unwrap().sources;
    assert!(matches!(sources.timeline, Source::Ended(_)));
    assert!(!sources.are_whole());
}
