//! Turret angles, firing, camera and sensor targets.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::weapons::{
    Firing, TrackGap, TrackedObject, Trigger, Turret, TurretAngles, TurretSlot, VehicleWeapons,
    ViewGap, WeaponNumber, WeaponRecords, Weapons,
};
use wrpl_reconstruct::{
    Episode, Freshness, GroundSource, Issue, Moment, Options, Provenance, Report, reconstruct,
    reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(3 << 10);
const B: EntityId = EntityId(3 << 10 | 1);

fn options() -> Options {
    Options {
        max_weapon_observations: 1000,
        max_track_points: 1000,
        max_timeline_events: 1000,
        ..Options::default()
    }
}

fn run(parts: &[Vec<u8>], options: Options) -> Report {
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let recording = Recording::open(parts, Limits::default()).unwrap();
    reconstruct(&recording, options).unwrap()
}

fn recording(format: u32, packets: Vec<Packet>) -> Vec<u8> {
    let mut all = vec![(PacketType::ReplayHeaderInfo, None, class_sync())];
    all.extend(packets);
    all.push(end(9000));
    part(format, 0, SERVER_PLAYER_NO, all)
}

fn weapons(format: u32, packets: Vec<Packet>) -> Weapons {
    run(&[recording(format, packets)], options())
        .weapons
        .unwrap()
}

fn ecs(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Ecs, Some(time), data)
}
fn mpi_at(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Mpi, Some(time), data)
}
/// A complete record of unit 7.
fn turrets(format: u32, time: u32, seq: u16, slots: &[Slot]) -> Packet {
    let state = ground_state([0; 3], slots, &[]);
    let record = ground_slots(format, id::GROUND_SYNC, seq, 0, slots.len() as u8, &state);
    mpi_at(time, record)
}

fn close(a: f32, b: f32) {
    assert!((a - b).abs() < 1e-3, "{a} {b}");
}

fn yaws(w: &VehicleWeapons, i: usize) -> Vec<Option<f32>> {
    let slots = w.turrets(&w.states[i].value).iter();
    slots
        .map(|t| t.map(|t| t.commanded().yaw_degrees))
        .collect()
}

#[test]
fn slots_keep_their_index_units_and_source() {
    for format in FORMATS {
        // Slot 1 has no angles. The lowest codes mean the same as those above.
        let slots = [
            Some(([16_384, -8_192], [63, -32])),
            None,
            Some(([i16::MIN, 32_767], [i8::MIN, 127])),
        ];
        let state = ground_state([0; 3], &slots, &[]);
        let delta = zero_delta(&state);
        let packets = vec![
            ecs(100, create(A, true, 7, 0, 3)),
            turrets(format, 200, 5, &slots),
            mpi_at(300, ground_slots(format, id::GROUND_SYNC, 6, 1, 3, &delta)),
        ];
        let w = &weapons(format, packets).vehicles[0];
        assert_eq!((w.episode.entity, w.states.len()), (A, 2));
        assert_eq!(w.states[0].provenance, Provenance::Observed);
        assert_eq!(w.states[1].provenance, Provenance::Reconstructed);
        assert_eq!(w.states[0].value.source, GroundSource::F074);
        for s in &w.states {
            let [Some(first), None, Some(last)] = w.turrets(&s.value) else {
                panic!("slots moved");
            };
            close(first.commanded().yaw_degrees, 90.0027);
            close(first.commanded().elevation_degrees, -45.0014);
            close(
                first.current().yaw_degrees,
                63.0 * Turret::CURRENT_STEP_DEGREES,
            );
            close(first.current().elevation_degrees, -45.3543);
            assert_eq!(last.commanded().yaw_degrees, -180.0);
            assert_eq!(last.commanded().elevation_degrees, 180.0);
            assert_eq!(last.current().yaw_degrees, -180.0);
        }
        // The latest state stays the answer, with its age.
        let latest = w.at(Moment::Packet(u64::MAX)).unwrap();
        assert_eq!(
            latest.freshness(1300),
            Freshness::LastKnown { age_ms: 1000 }
        );
        assert!(
            w.at(Moment::Packet(w.states[0].at.stream_packet_index - 1))
                .is_none()
        );
        // By clock, and one slot of it.
        let found = [199, 200, 299, 300].map(|ms| w.at(Moment::Time(ms)).and_then(|s| s.time_ms()));
        assert_eq!(found, [None, Some(200), Some(200), Some(300)]);
        let slot = |n| w.turret(&latest.value, TurretSlot(n));
        assert!(slot(0).is_some() && slot(1).is_none() && slot(2).is_some());
        assert!(slot(3).is_none() && slot(255).is_none());
    }
}

#[test]
fn no_state_outlasts_a_missing_part() {
    // The first packet after it can be without a clock.
    for (format, clock) in FORMATS
        .into_iter()
        .flat_map(|f| [(f, Some(5000)), (f, None)])
    {
        let slot = [Some(([1000, 0], [0, 0]))];
        let header = |time| (PacketType::ReplayHeaderInfo, time, class_sync());
        let first = vec![
            header(Some(0)),
            ecs(100, create(A, true, 7, 0, 3)),
            turrets(format, 1000, 1, &slot),
            next(3),
        ];
        let second = vec![
            header(clock),
            ecs(5100, create(A, false, 7, 0, 3)),
            turrets(format, 6000, 2, &slot),
            end(9000),
        ];
        let parts = [(0, first), (3, second)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run(&parts, options());
        let after = report.part_gaps[0].next.unwrap().stream_packet_index;
        let [before, new] = &report.weapons.as_ref().unwrap().vehicles[..] else {
            panic!("one vehicle on each side");
        };
        assert_eq!(
            before.at(Moment::Packet(after - 1)),
            Some(&before.states[0])
        );
        assert_eq!(before.at(Moment::Packet(after)), None);
        assert_eq!(before.at(Moment::Time(1000)), Some(&before.states[0]));
        assert_eq!(
            (before.at(Moment::Time(1001)), before.at(Moment::Time(5000))),
            (None, None)
        );
        assert_eq!(new.at(Moment::Packet(u64::MAX)), Some(&new.states[0]));
        assert_eq!(new.at(Moment::Time(6000)), Some(&new.states[0]));
    }
}

#[test]
fn a_time_on_both_sides_of_a_missing_part_has_no_old_state() {
    let turret = |yaw| [Some(([yaw, 0], [0, 0]))];
    let header = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    // The next part, its clocks, and the state at 99, 100 and 103 ms.
    let cases = [
        (1, [100, 110], [Some(0), Some(2), Some(2)]),
        (3, [100, 110], [Some(0), None, None]),
        (3, [90, 110], [None, None, None]),
        (3, [105, 110], [Some(0), Some(2), None]),
        (3, [105, 100], [Some(0), None, None]),
    ];
    for (format, (to, [clock, later], states)) in
        FORMATS.into_iter().flat_map(|f| cases.map(|c| (f, c)))
    {
        let before = vec![
            header(0),
            ecs(10, create(A, true, 7, 0, 3)),
            turrets(format, 50, 1, &turret(1000)),
            turrets(format, 100, 2, &turret(2000)),
            turrets(format, 100, 3, &turret(3000)),
            next(to),
        ];
        let after = vec![
            header(clock),
            ecs(clock, create(B, false, 8, 0, 3)),
            turrets(format, later, 4, &turret(4000)),
            end(200),
        ];
        let parts = [(0, before), (to, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run(&parts, options());
        let vehicle = &report.weapons.as_ref().unwrap().vehicles[0];
        let found = [99, 100, 103].map(|ms| vehicle.at(Moment::Time(ms)));
        assert_eq!(found, states.map(|i| i.map(|i: usize| &vehicle.states[i])));
        if let [gap] = report.part_gaps[..] {
            let next = gap.next.unwrap().stream_packet_index;
            let found = [next - 1, next].map(|packet| vehicle.at(Moment::Packet(packet)));
            assert_eq!(found, [Some(&vehicle.states[2]), None]);
        }
    }
}

#[test]
fn a_time_finds_only_states_and_removals_with_a_clock() {
    for format in FORMATS {
        let slot = [Some(([1000, 0], [0, 0]))];
        let untimed = |packet: Packet| (packet.0, None, packet.2);
        let of = |second: Vec<Packet>| {
            let first = vec![
                (PacketType::ReplayHeaderInfo, None, class_sync()),
                ecs(100, create(A, true, 7, 0, 3)),
                turrets(format, 1000, 1, &slot),
                next(1),
            ];
            let mut second = [
                vec![(PacketType::ReplayHeaderInfo, None, class_sync())],
                second,
            ]
            .concat();
            second.push(end(9000));
            let parts = [first, second];
            let parts =
                [0, 1].map(|n| part(format, n, SERVER_PLAYER_NO, parts[usize::from(n)].clone()));
            run(&parts, options()).weapons.unwrap()
        };
        let w = of(vec![
            untimed(turrets(format, 0, 2, &slot)),
            turrets(format, 3000, 3, &slot),
        ]);
        let w = &w.vehicles[0];
        assert_eq!(w.states[1].time_ms(), None);
        let found =
            [500, 1500, 3000].map(|ms| w.at(Moment::Time(ms)).map(|s| s.time_ms().unwrap()));
        // The state without a clock can be before or after 1500.
        assert_eq!(found, [None, None, Some(3000)]);
        assert_eq!(
            w.at(Moment::Packet(w.states[1].at.stream_packet_index)),
            Some(&w.states[1])
        );

        let w = of(vec![untimed(ecs(0, destroy(A)))]);
        let w = &w.vehicles[0];
        assert!(w.removed.is_some() && w.at(Moment::Packet(u64::MAX)).is_none());
        assert_eq!(w.at(Moment::Time(1500)), None);
    }
}

#[test]
fn directions_compose_yaw_elevation_and_the_mount() {
    let angles = |yaw_degrees, elevation_degrees| TurretAngles {
        yaw_degrees,
        elevation_degrees,
    };
    let is = |a: [f32; 3], b: [f32; 3]| (0..3).for_each(|i| close(a[i], b[i]));
    let level = [0.0, 0.0, 0.0, 1.0];
    is(angles(0.0, 0.0).direction(level), [1.0, 0.0, 0.0]);
    is(angles(90.0, 0.0).direction(level), [0.0, 0.0, -1.0]);
    is(angles(-270.0, 0.0).direction(level), [0.0, 0.0, -1.0]);
    is(angles(37.0, 90.0).direction(level), [0.0, 1.0, 0.0]);
    let half = std::f32::consts::FRAC_1_SQRT_2;
    // A heading adds to the yaw.
    let turned = [0.0, half, 0.0, half];
    is(angles(90.0, 0.0).direction(turned), [-1.0, 0.0, 0.0]);
    // With the nose up, a turret to the side stays level.
    let nose_up = [0.0, 0.0, half, half];
    is(angles(0.0, 0.0).direction(nose_up), [0.0, 1.0, 0.0]);
    is(angles(90.0, 0.0).direction(nose_up), [0.0, 0.0, -1.0]);
    // The hull of a record uses the same convention.
    let state = ground_state([16_384, 0, 0], &[Some(([0, 0], [0, 0]))], &[]);
    let record = ground_slots(FORMAT_18C37, id::GROUND_SYNC, 1, 0, 1, &state);
    let packets = vec![ecs(1, create(A, true, 7, 0, 3)), mpi_at(2, record)];
    let w = &weapons(FORMAT_18C37, packets).vehicles[0];
    let hull = w.states[0].value.hull.unwrap().quaternion();
    let ahead = w.turrets(&w.states[0].value)[0].unwrap().commanded();
    assert!((ahead.direction(hull)[2] + 1.0).abs() < 1e-3);
}

#[test]
fn a_reused_unit_index_or_entity_slot_starts_a_new_vehicle() {
    for format in FORMATS {
        let slot = |yaw| [Some(([yaw, 0], [0, 0]))];
        let packets = vec![
            turrets(format, 50, 1, &slot(1000)),
            ecs(100, create(A, true, 7, 0, 3)),
            turrets(format, 200, 2, &slot(2000)),
            mpi_at(210, byte_fields(A, id::UNIT_SINGLE_SHOT, &[0, 0, 0])),
            ecs(300, destroy(A)),
            turrets(format, 400, 3, &slot(3000)),
            mpi_at(410, byte_fields(A, id::UNIT_SINGLE_SHOT, &[0, 0, 0])),
            ecs(500, create(B, false, 7, 1, 3)),
            turrets(format, 600, 4, &slot(4000)),
            // The old ID no longer names a vehicle.
            mpi_at(610, byte_fields(A, id::UNIT_SINGLE_SHOT, &[0, 0, 0])),
        ];
        let w = weapons(format, packets);
        let [a, b] = &w.vehicles[..] else {
            panic!("{} vehicles", w.vehicles.len());
        };
        assert_eq!((a.episode.entity, b.episode.entity), (A, B));
        assert_eq!((a.states.len(), b.states.len()), (1, 1));
        assert_eq!((a.firings.len(), b.firings.len()), (1, 0));
        assert_eq!(yaws(a, 0), [Some(2000.0 * (180.0 / 32_767.0))]);
        assert_eq!(yaws(b, 0), [Some(4000.0 * (180.0 / 32_767.0))]);
        // A removed vehicle has no turret state, however recent.
        let removed = a.removed.unwrap().stream_packet_index;
        assert!(
            a.at(Moment::Packet(removed - 1)).is_some() && a.at(Moment::Packet(removed)).is_none()
        );
        assert!(a.at(Moment::Time(299)).is_some() && a.at(Moment::Time(300)).is_none());
        assert_eq!(w.unresolved[&Issue::UnitIndexUnbound], 2);
        assert_eq!(w.unresolved[&Issue::EntityRemoved], 1);
        assert_eq!(w.unresolved[&Issue::EntityGenerationMismatch], 1);
    }
}

#[test]
fn firing_and_views_keep_what_their_message_names() {
    for format in FORMATS {
        let packets = vec![
            ecs(100, create(A, true, 7, 0, 3)),
            mpi_at(200, byte_fields(A, id::WEAPON_GROUP_ON, &[19, 0])),
            mpi_at(200, byte_fields(A, id::UNIT_SINGLE_SHOT, &[4, 0, 0])),
            ecs(241, spawn_bullet(format, 7, false)),
            ecs(241, spawn_bullet(format, 7, false)),
            mpi_at(241, byte_fields(A, id::WEAPON_GROUP_OFF, &[19])),
            ecs(300, spawn_bullet(format, 7, true)),
            ecs(400, launch_shell(A, 20, 1, 5.0)),
            mpi_at(500, view(A, [1.0, 0.0, 0.0])),
            // No such unit, then a message without the weapon.
            ecs(600, spawn_bullet(format, 8, false)),
            ecs(600, spawn_bullet(format, -1, false)),
            mpi_at(700, byte_fields(A, id::UNIT_SINGLE_SHOT, &[])),
        ];
        let w = weapons(format, packets);
        let v = &w.vehicles[0];
        let kinds: Vec<_> = v.firings.iter().map(|f| f.value).collect();
        let bullet = |indirect| Firing::Bullet {
            position: [1.0, 2.0, 3.0],
            velocity: [900.0, 0.0, 0.0],
            props: 5,
            indirect,
        };
        let trigger = |pressed| Firing::Trigger {
            trigger: Trigger(19),
            pressed,
        };
        assert_eq!(
            kinds[..6],
            [
                trigger(true),
                Firing::SingleShot {
                    weapon: WeaponNumber(4),
                },
                bullet(false),
                bullet(false),
                trigger(false),
                bullet(true),
            ]
        );
        let Firing::Launch { weapon, seconds } = kinds[6] else {
            panic!("{:?}", kinds[6]);
        };
        assert_eq!((weapon.trigger(), weapon.index(), kinds.len()), (20, 1, 7));
        assert_eq!(seconds, 5.0);
        let shots: Vec<_> = v.shots().map(<[_]>::len).collect();
        assert_eq!(shots, [1, 1, 2, 1, 1, 1]);
        let seen = v.views[0].value;
        assert_eq!((seen.aim, seen.offset), ([1.0, 0.0, 0.0], [0.0, 2.0, 0.0]));
        assert_eq!((seen.camera_index, seen.zoom), (Some(42), Some(1.5)));
        assert_eq!(seen.relative_to, None);
        assert!(v.states.is_empty() && v.at(Moment::Packet(u64::MAX)).is_none());
        assert_eq!(w.unresolved[&Issue::UnitIndexUnbound], 1);
        assert_eq!(w.unresolved[&Issue::InvalidUnitIndex], 1);
        assert_eq!(w.decode_errors, 1);
    }
}

#[test]
fn targets_name_only_vehicles_that_existed_when_measured() {
    for format in FORMATS {
        let unit = |index: u16| Some(0xffff_0000 | u32::from(index));
        let target = |seconds, object| sensor_target(format, seconds, [32_767, 0, 0], object);
        let record = |time, seq, targets: &[Bits]| {
            let state = ground_state([0; 3], &[], targets);
            mpi_at(time, ground(format, id::GROUND_SYNC, seq, 0, &state))
        };
        let packets = vec![
            ecs(1000, create(A, true, 7, 0, 3)),
            ecs(3000, create(EntityId(9 << 10), false, 8, 1, 3)),
            record(
                4000,
                1,
                &[
                    target(3.9, unit(8)),
                    target(2.0, unit(8)),
                    target(3.9, unit(9)),
                    target(3.9, Some(A.0)),
                    target(3.9, None),
                ],
            ),
        ];
        let v = &weapons(format, packets).vehicles[0];
        let objects: Vec<_> = v.targets.iter().map(|t| t.value.object).collect();
        let episode = |o: Option<TrackedObject>| match o {
            Some(TrackedObject::Unit { episode, .. }) => episode.map(|e| e.entity),
            other => panic!("{other:?}"),
        };
        assert_eq!(episode(objects[0]), Ok(EntityId(9 << 10)));
        // The index had another user, or none, at the time of the measurement.
        assert_eq!(episode(objects[1]), Err(TrackGap::CreatedLater));
        assert!(matches!(episode(objects[2]), Err(TrackGap::Unresolved(_))));
        assert!(matches!(
            objects[3],
            Some(TrackedObject::Entity { id: A, episode: Ok(e) }) if e.entity == A
        ));
        assert_eq!(objects[4], None);
        let first = v.targets[0].value;
        assert_eq!(first.position, Some([0.0, 10.0, 0.0]));
        assert_eq!(first.relative_velocity, Some([4000.0, 0.0, 0.0]));
        assert_eq!((first.source, first.origin), ([2, 0], None));
    }
}

#[test]
fn weapons_change_nothing_else_and_respect_their_limit() {
    for format in FORMATS {
        let slots = [Some(([5, 5], [0, 0])); 3];
        let parts = [recording(
            format,
            vec![
                ecs(100, create(A, true, 7, 0, 3)),
                mpi_at(150, respawn(A)),
                turrets(format, 200, 1, &slots),
                mpi_at(210, view(A, [1.0, 0.0, 0.0])),
                turrets(format, 300, 2, &slots),
                ecs(400, spawn_bullet(format, 7, false)),
                mpi_at(500, status(A, 2)),
                // A delta without its base.
                mpi_at(
                    600,
                    ground_slots(format, id::GROUND_SYNC, 90, 3, 3, &[0x44, 0xde]),
                ),
            ],
        )];
        let on = run(&parts, options());
        let off = run(
            &parts,
            Options {
                max_weapon_observations: 0,
                ..options()
            },
        );
        assert!(off.weapons.is_none());
        assert_eq!(on.coverage, off.coverage);
        assert_eq!(on.events, off.events);
        assert_eq!(on.tracks, off.tracks);
        assert_eq!(on.timeline, off.timeline);
        assert_eq!(on.final_state, off.final_state);
        let all = on.weapons.unwrap();
        assert_eq!((all.vehicles[0].states.len(), all.omitted), (2, 0));
        // Room for the first state and the view, not for the second state. The
        // shot after it would fit, but the lists end together.
        let limited = Options {
            max_weapon_observations: 5,
            ..options()
        };
        let some = run(&parts, limited).weapons.unwrap();
        let v = &some.vehicles[0];
        assert_eq!((v.states.len(), v.views.len(), v.firings.len()), (1, 1, 0));
        assert_eq!(some.omitted, 2);
    }
}

#[test]
fn only_the_requested_records_count() {
    for format in FORMATS {
        let slots = [Some(([5, 5], [0, 0])); 3];
        let target = sensor_target(format, 0.2, [0; 3], None);
        let state = ground_state([0; 3], &slots, &[target]);
        let packets = vec![
            ecs(100, create(A, true, 7, 0, 3)),
            mpi_at(200, ground_slots(format, id::GROUND_SYNC, 1, 0, 3, &state)),
            mpi_at(210, view(A, [1.0, 0.0, 0.0])),
            // Neither a view nor a shot.
            mpi_at(220, byte_fields(A, id::F0CC, &[1])),
            mpi_at(230, byte_fields(A, id::UNIT_SINGLE_SHOT, &[4, 0, 0])),
        ];
        let of = |records, limit| {
            let options = Options {
                weapon_records: records,
                max_weapon_observations: limit,
                ..options()
            };
            let report = run(&[recording(format, packets.clone())], options);
            let w = report.weapons.unwrap();
            assert_eq!(w.records, records);
            let v = &w.vehicles[0];
            let counts = [
                v.states.len(),
                v.firings.len(),
                v.views.len(),
                v.targets.len(),
            ];
            (counts, w.omitted, w.decode_errors)
        };
        assert_eq!(of(WeaponRecords::default(), 6), ([1; 4], 0, 1));
        // The turrets alone would exceed this limit.
        let firings = WeaponRecords {
            firings: true,
            ..WeaponRecords::NONE
        };
        assert_eq!(of(firings, 1), ([0, 1, 0, 0], 0, 0));
        let views = WeaponRecords {
            views: true,
            ..WeaponRecords::NONE
        };
        assert_eq!(of(views, 1), ([0, 0, 1, 0], 0, 1));
        let targets = WeaponRecords {
            targets: true,
            ..WeaponRecords::NONE
        };
        assert_eq!(of(targets, 1), ([0, 0, 0, 1], 0, 0));
    }
}

#[test]
fn a_time_over_which_the_clock_goes_back_has_no_turrets() {
    for format in FORMATS {
        let slots = [Some(([5, 5], [0, 0]))];
        let packets = vec![
            ecs(100, create(A, true, 7, 0, 3)),
            turrets(format, 200, 1, &slots),
            turrets(format, 300, 2, &slots),
            turrets(format, 210, 3, &slots),
        ];
        let of = |limit| {
            let options = Options {
                max_weapon_observations: limit,
                ..options()
            };
            let report = run(&[recording(format, packets.clone())], options);
            let v = &report.weapons.unwrap().vehicles[0];
            [205, 210, 250, 300]
                .map(Moment::Time)
                .into_iter()
                .chain([Moment::Packet(2)])
                .map(|at| v.at(at).map(|s| s.at.stream_packet_index))
                .collect::<Vec<_>>()
        };
        assert_eq!(of(1000), [Some(2), None, None, Some(4), Some(2)]);
        assert_eq!(of(1), [Some(2), None, None, None, Some(2)]);
    }
}

fn aim(time: u32, unit: EntityId, x: f32) -> Packet {
    mpi_at(time, view(unit, [x, 0.0, 0.0]))
}

/// The first number of the aim at each time, or the gap.
fn aims<const N: usize>(
    report: &Report,
    vehicle: Episode,
    times: [u32; N],
) -> [Result<f32, ViewGap>; N] {
    times.map(|ms| {
        let view = report.view_at(vehicle, Moment::Time(ms))?;
        Ok(view.value.aim[0])
    })
}

fn episodes(report: &Report) -> Vec<Episode> {
    report.vehicles.iter().map(|v| v.episode).collect()
}

#[test]
fn the_view_at_a_time_is_the_latest_one_of_the_vehicle_with_its_age() {
    for format in FORMATS {
        let packets = vec![
            ecs(100, create(A, true, 7, 0, 3)),
            ecs(100, create(B, false, 8, 1, 3)),
            aim(200, A, 1.0),
            aim(300, A, 2.0),
            ecs(400, destroy(A)),
            // The whole ID is used again.
            ecs(500, create(A, false, 7, 0, 3)),
            aim(600, A, 3.0),
        ];
        let report = run(&[recording(format, packets.clone())], options());
        let [a, reused, b] = episodes(&report)[..] else {
            panic!("three vehicles");
        };
        let none = Err(ViewGap::NotObserved);
        assert_eq!(
            aims(&report, a, [99, 199, 200, 299, 399, 400, 600]),
            [
                none,
                none,
                Ok(1.0),
                Ok(1.0),
                Ok(2.0),
                Err(ViewGap::Removed),
                Err(ViewGap::Removed)
            ]
        );
        assert_eq!(
            aims(&report, reused, [300, 599, 600]),
            [none, none, Ok(3.0)]
        );
        let old = report.view_at(a, Moment::Time(350)).unwrap();
        assert_eq!(old.freshness(350), Freshness::LastKnown { age_ms: 50 });
        // Without any observation of weapons.
        assert_eq!(aims(&report, b, [350]), [none]);

        let of = |options| {
            let report = run(&[recording(format, packets.clone())], options);
            aims(&report, a, [299, 300])
        };
        let one = Options {
            max_weapon_observations: 1,
            ..options()
        };
        assert_eq!(of(one), [Ok(1.0), Err(ViewGap::Ended)]);
        let unrequested = [ViewGap::NotRequested; 2].map(Err);
        let others = Options {
            weapon_records: WeaponRecords {
                views: false,
                ..WeaponRecords::default()
            },
            ..options()
        };
        assert_eq!(of(others), unrequested);
        let without = Options {
            max_weapon_observations: 0,
            ..options()
        };
        assert_eq!(of(without), unrequested);
    }
}

#[test]
fn a_view_is_open_where_the_clock_or_a_missing_part_leaves_it_open() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    for format in FORMATS {
        let units = [
            ecs(100, create(A, true, 7, 0, 3)),
            ecs(100, create(B, false, 8, 1, 3)),
        ];
        // The clock goes back from 300 to 200 ms.
        let mut packets = units.to_vec();
        packets.extend([aim(150, A, 1.0), aim(300, A, 2.0), aim(200, A, 3.0)]);
        let report = run(&[recording(format, packets)], options());
        let [a, b] = episodes(&report)[..] else {
            panic!("two vehicles");
        };
        let open = Err(ViewGap::Untimed);
        assert_eq!(
            aims(&report, a, [150, 200, 299, 300]),
            [Ok(1.0), open, open, Ok(3.0)]
        );
        assert_eq!(aims(&report, b, [250]), [open]);
        let by_packet = report.view_at(a, Moment::Packet(4)).unwrap();
        assert_eq!(by_packet.value.aim[0], 2.0);

        // Part 1 is missing. The IDs are used again after it.
        let mut before = vec![head(0)];
        before.extend(units.clone());
        before.extend([aim(200, A, 1.0), next(3)]);
        let after = vec![
            head(1000),
            ecs(1000, create(A, false, 7, 0, 3)),
            aim(1100, A, 2.0),
            end(9000),
        ];
        let parts = [(0, before), (3, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run(&parts, options());
        let [old, new, b] = episodes(&report)[..] else {
            panic!("three vehicles");
        };
        let missing = Err(ViewGap::MissingPart);
        assert_eq!(
            aims(&report, old, [200, 201, 1100]),
            [Ok(1.0), missing, missing]
        );
        assert_eq!(aims(&report, b, [201, 1100]), [missing, missing]);
        assert_eq!(
            aims(&report, new, [500, 1099, 1100]),
            [missing, Err(ViewGap::NotObserved), Ok(2.0)]
        );

        // Also a time in an earlier missing part than the last one before the vehicle.
        let parts = [
            (0, vec![head(0), ecs(0, create(B, true, 8, 1, 3)), next(3)]),
            (3, vec![head(1000), next(7)]),
            (
                7,
                vec![head(2000), ecs(2000, create(A, false, 7, 0, 3)), end(9000)],
            ),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run(&parts, options());
        let a = episodes(&report)[0];
        let none = Err(ViewGap::NotObserved);
        assert_eq!(
            aims(&report, a, [500, 1000, 1500, 2000]),
            [missing, none, missing, none]
        );
    }
}

#[test]
fn a_seek_entry_attributes_nothing() {
    let format = FORMAT_18C37;
    let slots = [Some(([5, 5], [0, 0]))];
    let header = (PacketType::ReplayHeaderInfo, None, class_sync());
    let parts = [
        part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![ecs(100, create(A, true, 7, 0, 3)), next(1)],
        ),
        part(
            format,
            1,
            SERVER_PLAYER_NO,
            vec![
                header.clone(),
                turrets(format, 300, 1, &slots),
                mpi_at(310, view(A, [1.0, 0.0, 0.0])),
                ecs(320, create(B, true, 7, 0, 3)),
                mpi_at(330, view(B, [1.0, 0.0, 0.0])),
                end(400),
            ],
        ),
        part(
            format,
            2,
            SERVER_PLAYER_NO,
            vec![
                header,
                (PacketType::StartMarker, Some(250), vec![]),
                next(1),
            ],
        ),
    ];
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let recording = Recording::open(parts, Limits::default()).unwrap();
    let ordinary = reconstruct(&recording, options()).unwrap();
    assert_eq!(ordinary.weapons.unwrap().vehicles[0].states.len(), 1);
    let entered = reconstruct_from_seek(&recording, 2, options()).unwrap();
    let vehicle = Episode {
        entity: A,
        first_packet: 0,
    };
    let views = [249, 330].map(|time| entered.view_at(vehicle, Moment::Time(time)));
    assert_eq!(views, [Err(ViewGap::MissingPart); 2]);
    let w = entered.weapons.unwrap();
    assert!(w.vehicles.is_empty());
    assert_eq!(w.unresolved[&Issue::UnitIndexBeforeEntry], 1);
    assert_eq!(w.unresolved[&Issue::EntityBeforeEntry], 1);
    // It exists, but nothing says that it is a vehicle.
    assert_eq!(w.unresolved[&Issue::MissingUnitStorage], 1);
}

#[test]
fn a_vehicle_after_a_missing_part_has_no_turrets_at_a_time_of_both_sides() {
    for format in FORMATS {
        let slots = [Some(([5, 5], [0, 0]))];
        let header = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let before = vec![header(0), ecs(100, create(B, true, 8, 0, 3)), next(3)];
        let after = vec![
            header(100),
            ecs(100, create(A, false, 7, 0, 3)),
            turrets(format, 100, 1, &slots),
            end(200),
        ];
        let parts = [(0, before), (3, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run(&parts, options());
        let vehicle = &report.weapons.as_ref().unwrap().vehicles[0];
        let known = [Moment::Time(100), Moment::Time(101), Moment::Packet(5)];
        let known = known.map(|at| vehicle.at(at).is_some());
        assert_eq!(known, [false, true, true]);
    }
}
