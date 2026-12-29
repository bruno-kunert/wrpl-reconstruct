//! Tests of the projectile reconstruction on synthetic recordings.

use wrpl::ecs::EntityId;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::projectiles::{GuidanceKind, ProjectileClass, Projectiles};
use wrpl_reconstruct::{EntityGap, Options, Report, reconstruct, reconstruct_from_seek};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const UNIT: EntityId = EntityId(20 << 10);
const SHOT: EntityId = EntityId(30 << 10);

fn run(format: u32, packets: Vec<Packet>, limit: usize) -> Report {
    let part = part(format, 0, SERVER_PLAYER_NO, packets);
    let recording = Recording::open([&part[..]], Limits::default()).unwrap();
    let options = Options {
        max_projectile_samples: limit,
        ..Options::default()
    };
    reconstruct(&recording, options).unwrap()
}

fn at(entity: EntityId, tick: i32, x: f32) -> Vec<u8> {
    projectile_sync(&[Shot {
        entity,
        tick,
        position: [x, 50.0, -2.0],
        velocity: 16_384,
        heading: 0.0,
        target: (tick > 100).then_some([7.0, 8.0, 9.0]),
    }])
}

/// An ID that names two projectiles, with samples before, between and after.
fn reuse() -> Vec<Packet> {
    use PacketType::{Ecs, Mpi, ReplayHeaderInfo as Classes};
    let launch = |define, guided, x| create_rocket(SHOT, define, UNIT, 8, guided, [x, 50.0, -2.0]);
    vec![
        (Classes, Some(0), class_sync()),                           // 0
        (Ecs, Some(10), create(UNIT, true, 7, 3, 0)),               // 1
        (Mpi, Some(20), at(SHOT, 1, 1.0)),                          // 2, not created yet
        (Ecs, Some(30), launch(true, true, 10.0)),                  // 3
        (Mpi, Some(40), at(SHOT, 100, 11.0)),                       // 4
        (Mpi, Some(80), at(SHOT, 102, 12.0)),                       // 5
        (Ecs, Some(90), explosion(UNIT, SHOT, [13.0, 50.0, -2.0])), // 6
        (Ecs, Some(100), destroy(SHOT)),                            // 7
        (Mpi, Some(110), at(SHOT, 104, 14.0)),                      // 8, removed
        (Ecs, Some(120), explosion(UNIT, SHOT, [15.0, 0.0, 0.0])),  // 9, removed
        (Ecs, Some(130), destroy(UNIT)),                            // 10
        (Ecs, Some(140), launch(false, false, 20.0)),               // 11
        (Mpi, Some(150), at(SHOT, 200, 21.0)),                      // 12
        end(200),
    ]
}

#[test]
fn a_reused_id_is_another_projectile() {
    for format in FORMATS {
        let report = run(format, reuse(), 100);
        let all = report.projectiles.unwrap();
        let [a, b] = &all.list[..] else {
            panic!("{all:?}");
        };
        assert_eq!((a.episode.entity, a.episode.first_packet), (SHOT, 3));
        assert_eq!(
            (a.class, a.guidance),
            (ProjectileClass::Rocket, Some(GuidanceKind::Saclos))
        );
        assert!(a.is_missile() && !b.is_missile());
        assert_eq!(
            (a.weapon.trigger(), a.props, a.created.seconds),
            (8, 9, 1.5)
        );
        assert_eq!(a.launcher_episode.unwrap().first_packet, 1);
        assert_eq!(a.launcher_slot, Some(3));
        let x = |samples: &[wrpl_reconstruct::projectiles::ProjectileSample]| {
            let x = samples
                .iter()
                .map(|s| (s.at.stream_packet_index, s.position[0]));
            x.collect::<Vec<_>>()
        };
        assert_eq!(x(&a.samples), [(4, 11.0), (5, 12.0)]);
        assert_eq!(x(&b.samples), [(12, 21.0)]);
        assert_eq!(a.explosions.len(), 1);
        assert_eq!(a.explosions[0].position, [13.0, 50.0, -2.0]);
        assert_eq!(a.removed.unwrap().stream_packet_index, 7);

        // The launcher was removed before the second launch.
        assert_eq!((b.episode.first_packet, b.removed), (11, None));
        assert_eq!(b.launcher_episode, Err(EntityGap::Removed));
        assert_eq!((b.launcher_slot, b.explosions.len()), (None, 0));

        // Observations of no live projectile keep their place and time.
        let lost: Vec<_> = all
            .unattached
            .iter()
            .map(|u| (u.at.stream_packet_index, u.position[0], u.explosion))
            .collect();
        assert_eq!(lost, [(2, 1.0, false), (8, 14.0, false), (9, 15.0, true)]);
        assert_eq!((all.omitted, all.decode_errors), (0, 0));

        let found = |packet| all.at(SHOT, packet).map(|p| p.episode.first_packet);
        assert_eq!(
            [2, 3, 6, 7, 10, 11, 99].map(found),
            [None, Some(3), Some(3), None, None, Some(11), Some(11)]
        );
    }
}

#[test]
fn motion_and_target_are_in_metres_and_seconds() {
    let report = run(FORMAT_18C37, reuse(), 100);
    let all = report.projectiles.unwrap();
    let [first, second] = all.list[0].samples[..] else {
        panic!("two samples");
    };
    let motion = first.motion.unwrap();
    assert_eq!(
        (motion.tick, motion.target, motion.lost_seconds),
        (100, None, Some(0.5))
    );
    assert!((motion.velocity[0] - 1000.03).abs() < 0.01);
    let target = second.motion.unwrap().target.unwrap();
    assert_eq!(
        (target.position, target.velocity),
        ([7.0, 8.0, 9.0], [1.0, 2.0, 3.0])
    );
}

#[test]
fn the_limit_and_bad_records_are_counted() {
    for format in FORMATS {
        let report = run(format, reuse(), 4);
        let all = report.projectiles.unwrap();
        // One unattached sample, one projectile and two samples fit.
        let kept = all.list.iter().map(|p| 1 + p.samples.len()).sum::<usize>();
        assert_eq!((kept, all.unattached.len(), all.omitted), (3, 1, 5));

        let mut packets = reuse();
        let cut = packets[5].2.len() - 1;
        packets[5].2.truncate(cut);
        let all = run(format, packets, 100).projectiles.unwrap();
        assert_eq!((all.decode_errors, all.list[0].samples.len()), (1, 1));
    }
}

#[test]
fn projectiles_change_nothing_else() {
    for format in FORMATS {
        let mut with = run(format, reuse(), 100);
        let without = run(format, reuse(), 0);
        assert_eq!(without.projectiles, None);
        assert_ne!(with.projectiles, Some(Projectiles::default()));
        (with.projectiles, with.retained) = (None, without.retained);
        assert_eq!(format!("{with:?}"), format!("{without:?}"));
    }
}

#[test]
fn a_seek_entry_knows_no_projectile() {
    use PacketType::{Ecs, Mpi, StartMarker};
    let launch = create_rocket(SHOT, true, UNIT, 8, true, [0.0; 3]);
    let parts = [
        vec![
            (Ecs, Some(10), create(UNIT, true, 7, 3, 0)),
            (Ecs, Some(20), launch),
            next(1),
        ],
        vec![(Mpi, Some(30), at(SHOT, 1, 1.0)), next(3)],
        vec![(StartMarker, Some(30), vec![]), next(3)],
        vec![(Mpi, Some(40), at(SHOT, 2, 2.0)), end(50)],
    ];
    let parts: Vec<_> = (0..)
        .zip(parts)
        .map(|(n, packets)| part(FORMAT_18C37, n, SERVER_PLAYER_NO, packets))
        .collect();
    let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let options = Options {
        max_projectile_samples: 100,
        ..Options::default()
    };
    let ordinary = reconstruct(&recording, options.clone()).unwrap();
    let ordinary = ordinary.projectiles.unwrap();
    assert_eq!(
        (ordinary.list[0].samples.len(), ordinary.unattached.len()),
        (2, 0)
    );
    let seek = reconstruct_from_seek(&recording, 2, options).unwrap();
    let seek = seek.projectiles.unwrap();
    assert_eq!((seek.list.len(), seek.unattached.len()), (0, 1));
}

#[test]
fn an_update_creates_no_projectile() {
    use PacketType::Ecs;
    for format in FORMATS {
        let first = create_rocket(SHOT, true, UNIT, 8, true, [1.0; 3]);
        let changed = |entity| update(entity, 1, &rocket(UNIT, 8, true, [2.0; 3], 1.5));
        let packets = vec![
            (Ecs, Some(10), create(UNIT, true, 7, 3, 0)),
            (Ecs, Some(20), first),
            (Ecs, Some(30), changed(UNIT)),
            (Ecs, Some(40), changed(SHOT)),
            end(50),
        ];
        let all = run(format, packets, 100).projectiles.unwrap();
        assert_eq!((all.list.len(), all.decode_errors), (1, 2));
        assert_eq!(all.list[0].created.position, [1.0; 3]);
    }
}
