//! Recorded states of vehicles: rounds, loading, repairs, crew, fires and stowages.

use wrpl::ecs::{AmmoStowageAmount, AmmoStowageSlot, EntityId};
use wrpl::ground_sync::WeaponLoad;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::vehicle_state::{
    CountdownEnd, ReplenishmentKind, StateGap, VehicleHistory, VehicleStates, WeaponPlace,
};
use wrpl_reconstruct::weapons::{TurretSlot, WeaponPosition};
use wrpl_reconstruct::{Issue, Moment, Options, Report, reconstruct, reconstruct_from_seek};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(3 << 10);
const GUN: WeaponPlace = WeaponPlace::Turret(TurretSlot(0));

fn options() -> Options {
    Options {
        max_vehicle_states: 1000,
        ..Options::default()
    }
}

fn run(parts: &[Vec<u8>], options: Options) -> Report {
    let parts: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
    let recording = Recording::open(parts, Limits::default()).unwrap();
    reconstruct(&recording, options).unwrap()
}

fn recording(format: u32, recorder: i32, packets: Vec<Packet>) -> Vec<u8> {
    let mut all = vec![(PacketType::ReplayHeaderInfo, None, class_sync())];
    all.extend(packets);
    all.push(end(90_000));
    part(format, 0, recorder, all)
}

fn states(format: u32, packets: Vec<Packet>) -> VehicleStates {
    let report = run(&[recording(format, SERVER_PLAYER_NO, packets)], options());
    report.vehicle_states.unwrap()
}

fn ecs(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Ecs, Some(time), data)
}
fn mpi_at(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Mpi, Some(time), data)
}
fn tank() -> Packet {
    ecs(100, create(A, true, 7, 0, 3))
}
/// The gun of unit 7 in a complete record.
fn gun(format: u32, time: u32, seconds: [f32; 2], rounds: &[u16]) -> Packet {
    let seq = (time / 10) as u16;
    mpi_at(
        time,
        ground_loads(format, seq, &[Some((0, seconds, rounds))]),
    )
}
fn rounds(v: &VehicleHistory, at: Moment) -> Result<Option<u32>, StateGap> {
    v.load_at(GUN, at).map(|span| span.value.rounds)
}

#[test]
fn loads_are_absolute_and_repeats_only_confirm_them() {
    for format in FORMATS {
        let slots: [LoadWords<'_>; 3] = [
            Some((0x10, [1.0, 7.5], &[20, 5])),
            None,
            Some((0, [0.0; 2], &[WeaponLoad::UNLIMITED])),
        ];
        let packets = vec![
            tank(),
            mpi_at(1000, ground_loads(format, 1, &slots)),
            mpi_at(1500, ground_loads(format, 2, &slots)),
            // Two rounds between two records, and later some more of the other set.
            gun(format, 9000, [8.9, 15.4], &[18, 5]),
            gun(format, 20_000, [8.9, 15.4], &[18, 9]),
        ];
        let states = states(format, packets);
        assert_eq!((states.decode_errors, states.omitted), (0, 0));
        let v = &states.vehicles[0];
        let places: Vec<_> = v.weapons.iter().map(|w| w.weapon).collect();
        assert_eq!(places, [GUN, WeaponPlace::Turret(TurretSlot(2))]);

        let first = v.load_at(GUN, Moment::Time(1200)).unwrap();
        assert_eq!(first.value.rounds, Some(25));
        assert_eq!(*first.value.by_set, [Some(20), Some(5)]);
        // Confirmed up to its last record, then it ages.
        let ages = [1200, 1500, 2000].map(|ms| first.age_ms(ms));
        assert_eq!(ages, [Some(0), Some(0), Some(500)]);
        let loading = first.value.loading.unwrap();
        assert_eq!((loading.bullet_set, loading.next_bullet_set), (0, 1));
        assert_eq!(loading.remaining_seconds(1500), Some(6.0));
        assert_eq!(loading.remaining_seconds(8000), Some(0.0));

        let counts = [8999, 9000, 20_000].map(|ms| rounds(v, Moment::Time(ms)));
        assert_eq!(counts, [Ok(Some(25)), Ok(Some(23)), Ok(Some(27))]);
        // The recording ends at 90 s. What came after it is not known.
        let end = [90_000, 90_001].map(|ms| rounds(v, Moment::Time(ms)));
        assert_eq!(end, [Ok(Some(27)), Err(StateGap::AfterEnd)]);

        // No limit and no time are not zero, and neither is what was not recorded.
        let other = &v.weapons[1].loads[0].value;
        let loading = other.loading.unwrap();
        assert_eq!((other.rounds, loading.ready_seconds), (None, None));
        assert_eq!(loading.remaining_seconds(5000), None);
        assert_eq!(rounds(v, Moment::Time(999)), Err(StateGap::NotObserved));
        let none = v.load_at(WeaponPlace::Turret(TurretSlot(1)), Moment::Time(1200));
        assert_eq!(none, Err(StateGap::NotObserved));
    }
}

#[test]
fn a_later_vehicle_with_the_same_id_starts_without_a_state() {
    for format in FORMATS {
        let packets = vec![
            tank(),
            gun(format, 1000, [0.0; 2], &[3]),
            mpi_at(1100, crew(A, 1, &[(0, false, -1.0), (1, true, 4.0)])),
            ecs(1200, fire_sync(A, true, &[9, 27, -1])),
            ecs(1300, extinguish_sync(A, [5.0, 2.0, -1.0], 2)),
            ecs(2000, destroy(A)),
            // Nobody has the index now.
            gun(format, 2500, [0.0; 2], &[2]),
            ecs(3000, create(A, false, 7, 0, 3)),
            gun(format, 4000, [0.0; 2], &[40]),
        ];
        let states = states(format, packets);
        let [old, new] = &states.vehicles[..] else {
            panic!("two episodes");
        };
        assert_eq!(old.episode.entity, new.episode.entity);
        assert_eq!(states.unresolved[&Issue::UnitIndexUnbound], 1);
        assert_eq!(rounds(old, Moment::Time(1999)), Ok(Some(3)));
        assert_eq!(rounds(old, Moment::Time(2000)), Err(StateGap::Removed));
        assert_eq!(rounds(old, Moment::Time(4000)), Err(StateGap::Removed));
        assert_eq!(rounds(new, Moment::Time(3500)), Err(StateGap::NotObserved));
        assert_eq!(rounds(new, Moment::Time(4000)), Ok(Some(40)));
        let at = Moment::Time(4000);
        assert_eq!(new.crew_at(at), Err(StateGap::NotObserved));
        assert_eq!(new.fire_at(at), Err(StateGap::NotObserved));
        assert_eq!(old.fire_at(at), Err(StateGap::Removed));
        assert_eq!(old.extinguishings().next().unwrap().is_completed(), None);
        assert_eq!(new.extinguishings().count(), 0);
    }
}

#[test]
fn a_missing_part_ends_every_state() {
    for format in FORMATS {
        let header = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let first = vec![
            header(0),
            tank(),
            gun(format, 1000, [0.0; 2], &[3]),
            ecs(1050, fire_sync(A, true, &[9, 27, -1])),
            ecs(1100, repair_sync(A, -1.0, 20.0)),
            next(3),
        ];
        let second = vec![
            header(5000),
            // The vehicle can have been replaced in the missing part.
            gun(format, 5100, [0.0; 2], &[2]),
            ecs(5200, repair_sync(A, -1.0, 0.0)),
            ecs(5300, fire_sync(A, false, &[])),
            ecs(6000, create(A, false, 7, 0, 3)),
            gun(format, 7000, [0.0; 2], &[1]),
            end(90_000),
        ];
        let parts = [(0, first), (3, second)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let states = run(&parts, options()).vehicle_states.unwrap();
        let [old, new] = &states.vehicles[..] else {
            panic!("one vehicle on each side");
        };
        assert_eq!(states.unresolved.values().sum::<u64>(), 3);
        assert_eq!(rounds(old, Moment::Time(1100)), Ok(Some(3)));
        assert!(old.fire_at(Moment::Time(1100)).unwrap().value.is_burning);
        let later = old.fire_at(Moment::Time(5300));
        assert_eq!(later, Err(StateGap::MissingPart));
        for ms in [1101, 5000, 5200, 7000] {
            assert_eq!(rounds(old, Moment::Time(ms)), Err(StateGap::MissingPart));
        }
        let repair = old.repairs().next().unwrap();
        assert_eq!((repair.end, repair.is_completed()), (None, None));
        assert_eq!(rounds(new, Moment::Time(6500)), Err(StateGap::NotObserved));
        assert_eq!(rounds(new, Moment::Time(7000)), Ok(Some(1)));
    }
}

#[test]
fn a_seek_entry_knows_no_vehicle_and_gives_no_state() {
    for format in FORMATS {
        let header = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let vehicle = |time| {
            vec![
                header(time),
                ecs(time, create(A, false, 7, 0, 3)),
                gun(format, time, [0.0; 2], &[3]),
                ecs(time, repair_sync(A, -1.0, 9.0)),
            ]
        };
        let mut parts = vec![vec![header(0), tank(), next(1)]];
        parts.push(vec![header(500), next(3)]);
        parts.push([vehicle(1000), vec![next(3)]].concat());
        parts.push(vec![
            header(1000),
            gun(format, 2000, [0.0; 2], &[2]),
            end(9000),
        ]);
        let numbered = (0..).zip(parts);
        let parts: Vec<_> = numbered
            .map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets))
            .collect();
        let slices: Vec<&[u8]> = parts.iter().map(Vec::as_slice).collect();
        let recording = Recording::open(slices, Limits::default()).unwrap();
        let entered = reconstruct_from_seek(&recording, 2, options()).unwrap();
        let states = entered.vehicle_states.unwrap();
        assert!(states.vehicles.is_empty());
        assert_eq!(states.unresolved.values().sum::<u64>(), 3);
    }
}

#[test]
fn the_end_of_a_repair_says_whether_its_time_ran_out() {
    let sync = |ms, left| ecs(ms, repair_sync(A, -1.0, left));
    let restored = |ms| ecs(ms, part_restored(A, 4, 217, 1.0));
    for format in FORMATS {
        let packets = vec![
            tank(),
            sync(1000, -1.0),
            // Runs out, with a part at the clock of its end and one long before.
            sync(2000, 3.0),
            sync(3000, 2.02),
            restored(3100),
            sync(4500, 0.5),
            restored(5000),
            sync(5000, 0.0),
            // More damage makes it longer, then it is stopped.
            sync(6000, 3.0),
            sync(7000, 12.0),
            sync(8000, 0.0),
            // Runs out without a part.
            sync(9000, 1.0),
            sync(10_000, 0.0),
            // The part belongs to the first of two short repairs.
            sync(10_100, 0.02),
            restored(10_120),
            sync(10_120, 0.0),
            sync(10_130, 0.03),
            sync(10_160, 0.0),
            sync(11_000, 5.0),
        ];
        let states = states(format, packets);
        let v = &states.vehicles[0];
        let repairs: Vec<_> = v.repairs().collect();
        let spans: Vec<_> = repairs.iter().map(|r| r.countdown.len()).collect();
        assert_eq!(spans, [1, 2, 1, 1, 1, 1]);
        let parts: Vec<_> = repairs.iter().map(|r| r.restored.len()).collect();
        assert_eq!(parts, [1, 0, 0, 1, 0, 0]);
        assert_eq!(repairs[0].restored[0].time_ms(), Some(5000));
        let left: Vec<_> = repairs.iter().map(|r| r.seconds_left_at_end()).collect();
        assert_eq!(left[..3], [Some(0.0), Some(11.0), Some(0.0)]);
        assert_eq!(left[5], None);
        let done: Vec<_> = repairs.iter().map(|r| r.is_completed()).collect();
        let expected = [true, false, false, true, false].map(Some);
        assert_eq!((&done[..5], done[5]), (&expected[..], None));
        assert_eq!(v.restored.len(), 3);

        // Between the records it is what the countdown says, not a record.
        let running = v.repair_at(Moment::Time(4000)).unwrap();
        assert_eq!(running.remaining_seconds(4000), Some(1.0));
        let idle = v.repair_at(Moment::Time(5500)).unwrap();
        assert_eq!(idle.remaining_seconds(5500), None);
        assert_eq!(v.repair_at(Moment::Time(999)), Err(StateGap::NotObserved));
    }
}

#[test]
fn a_repair_end_that_is_late_or_earlier_than_its_countdown_says_nothing() {
    let sync = |ms, left| ecs(ms, repair_sync(A, -1.0, left));
    let restored = |ms| ecs(ms, part_restored(A, 4, 217, 1.0));
    for format in FORMATS {
        let packets = vec![
            tank(),
            // The end is long after the time, without and with a part.
            sync(1000, 1.0),
            sync(5000, 0.0),
            sync(6000, 1.0),
            restored(7500),
            sync(7500, 0.0),
            // The clock goes back between the countdown and its end.
            sync(9000, 1.0),
            restored(8500),
            sync(8500, 0.0),
            // It fell behind the clock by less than another span needs, so that only the
            // last record tells how much was left.
            sync(10_000, 10.0),
            sync(19_000, 1.13),
            restored(19_900),
            sync(19_900, 0.0),
        ];
        let states = states(format, packets);
        let repairs = states.vehicles[0].repairs();
        let done: Vec<_> = repairs
            .map(|r| (r.restored.len(), r.is_completed()))
            .collect();
        let expected = [(0, None), (1, Some(true)), (1, None), (1, Some(false))];
        assert_eq!(done, expected);
    }
}

#[test]
fn a_replenishment_that_runs_out_adds_no_round() {
    for format in FORMATS {
        let packets = vec![
            tank(),
            gun(format, 1000, [0.0; 2], &[3]),
            mpi_at(1100, rearm(A, 2.0)),
            mpi_at(2100, rearm(A, 1.05)),
            mpi_at(3100, rearm(A, 2.0)),
            mpi_at(4000, rearm(A, 0.0)),
        ];
        let states = states(format, packets);
        let v = &states.vehicles[0];
        let [bullets] = &v.replenishment[..] else {
            panic!("one kind");
        };
        let spans: Vec<_> = bullets.countdown.iter().map(|s| s.value.seconds).collect();
        assert_eq!(spans, [Some(2.0), Some(2.0), None]);
        assert_eq!(rounds(v, Moment::Time(5000)), Ok(Some(3)));
    }
}

#[test]
fn aircraft_have_totals_and_only_servers_have_sets() {
    let own = WeaponPlace::List(WeaponPosition(1));
    for format in FORMATS {
        for (recorder, sets) in [(SERVER_PLAYER_NO, 2), (0, 0)] {
            let air = |ms, weapons: &[(i32, &[i32])]| {
                let record = aircraft_with(format, 7, [1.0; 3], weapons);
                (PacketType::AircraftSmall, Some(ms), record)
            };
            let packets = vec![
                ecs(100, create(A, true, 7, 0, 0)),
                air(1000, &[(940, &[]), (60, &[30, 30])]),
                air(2000, &[(940, &[]), (59, &[29, 30])]),
                // Neither a count below zero nor an empty list is a state.
                air(3000, &[(-1, &[]), (58, &[-1, 30])]),
                air(4000, &[]),
            ];
            let report = run(&[recording(format, recorder, packets)], options());
            let states = report.vehicle_states.unwrap();
            // Without the sets, the last total of the second weapon stands.
            let errors = if sets == 0 { 1 } else { 2 };
            assert_eq!(states.decode_errors, errors);
            let v = &states.vehicles[0];
            assert_eq!(v.weapons[0].loads.len(), 1);
            let load = v.load_at(own, Moment::Time(2500)).unwrap();
            assert_eq!(load.value.rounds, Some(59));
            assert_eq!((load.value.by_set.len(), load.value.loading), (sets, None));
        }
    }
}

#[test]
fn crew_changes_keep_positions_and_occupants() {
    for format in FORMATS {
        let lost = [(0, false, -1.0), (1, true, 10.0), (2, false, -1.0)];
        let replaced = [(0, false, -1.0), (2, false, -1.0), (255, true, -1.0)];
        let packets = vec![
            tank(),
            mpi_at(1000, crew(A, 2, &lost)),
            mpi_at(1500, crew(A, 2, &lost)),
            mpi_at(11_000, crew(A, 2, &replaced)),
            // An empty layout is no crew of zero.
            mpi_at(12_000, reflection(&unit_object(1, A), 2, &[0])),
        ];
        let states = states(format, packets);
        let v = &states.vehicles[0];
        assert_eq!((v.crew.len(), states.decode_errors), (2, 0));
        let before = &v.crew_at(Moment::Time(10_999)).unwrap().value;
        assert_eq!(before.members[1].replacement_seconds, Some(10.0));
        let after = &v.crew_at(Moment::Time(12_000)).unwrap().value;
        let occupants: Vec<_> = after.members.iter().map(|m| m.occupant_slot).collect();
        assert_eq!((after.alive, &occupants[..]), (2, &[0, 2, 255][..]));
        assert!(after.members[2].incapacitated);
    }
}

#[test]
fn malformed_records_are_counted_and_change_nothing() {
    for format in FORMATS {
        let bad = [[f32::NAN, 1.0], [1.0, f32::INFINITY], [-1.0, 1.0]];
        let mut packets = vec![tank(), gun(format, 1000, [1.0, 2.0], &[3])];
        for (ms, seconds) in (1100..).step_by(100).zip(bad) {
            packets.push(gun(format, ms, seconds, &[9]));
        }
        packets.push(gun(format, 1400, [1.0, 2.0], &[]));
        // A loaded bullet set that the weapon does not have.
        let set = Some((1, [1.0, 2.0], &[9][..]));
        packets.push(mpi_at(1450, ground_loads(format, 145, &[set])));
        packets.push(mpi_at(1460, crew(A, 1, &[(0, true, f32::NAN)])));
        packets.push(ecs(1470, part_restored(A, 1, 1, f32::NAN)));
        packets.push(ecs(1500, repair_sync(A, 0.0, f32::NAN)));
        let class = wrpl::ecs::message_class::REPAIR_SYSTEM_NET_SYNC;
        packets.push(ecs(1600, ecs_message(A, class, &[0; 5])));
        packets.push(mpi_at(1700, reflection(&unit_object(1, A), 2, &[4, 4])));
        let states = states(format, packets);
        assert_eq!(states.decode_errors, 10);
        let v = &states.vehicles[0];
        assert_eq!(rounds(v, Moment::Time(2000)), Ok(Some(3)));
        assert_eq!((v.repair.len(), v.crew.len()), (0, 0));
        assert!(v.restored.is_empty());
    }
}

#[test]
fn a_vehicle_without_any_state_is_not_listed() {
    for format in FORMATS {
        let nothing = [None, Some((0, [f32::NAN; 2], &[3][..]))];
        let packets = vec![tank(), mpi_at(1000, ground_loads(format, 1, &nothing))];
        let all = vec![recording(format, SERVER_PLAYER_NO, packets)];
        let retained = |options| run(&all, options);
        let report = retained(options());
        let without = retained(Options::default());
        assert_eq!(report.retained.bytes, without.retained.bytes);
        let states = report.vehicle_states.unwrap();
        assert!(states.vehicles.is_empty());
        assert_eq!((states.decode_errors, states.ended), (1, None));
    }
}

#[test]
fn all_lists_end_at_a_limit() {
    let packets = |format| {
        vec![
            tank(),
            gun(format, 1000, [0.0; 2], &[3]),
            gun(format, 1100, [0.0; 2], &[3]),
            ecs(1200, repair_sync(A, -1.0, 9.0)),
            gun(format, 1300, [0.0; 2], &[2]),
            // Repeats a value, but what is behind the limit is not known.
            gun(format, 1400, [0.0; 2], &[3]),
        ]
    };
    for format in FORMATS {
        for (limit, bytes) in [(2, usize::MAX), (1000, 1900)] {
            let options = Options {
                max_vehicle_states: limit,
                max_retained_bytes: bytes,
                max_events: 0,
                ..Options::default()
            };
            let parts = [recording(format, SERVER_PLAYER_NO, packets(format))];
            let report = run(&parts, options);
            assert_eq!(report.retained.is_exhausted, bytes != usize::MAX);
            let states = report.vehicle_states.unwrap();
            let ended = states.ended.unwrap().time_ms;
            assert!(states.omitted > 0 && !states.vehicles.is_empty());
            if limit == 2 {
                assert_eq!((ended, states.omitted), (1300, 2));
            }
            for v in &states.vehicles {
                assert_eq!(v.repair_at(Moment::Time(ended)), Err(StateGap::Ended));
                assert_eq!(rounds(v, Moment::Time(ended)), Err(StateGap::Ended));
            }
        }
        // Not requested is not the same as nothing recorded.
        let report = run(
            &[recording(format, SERVER_PLAYER_NO, packets(format))],
            Options::default(),
        );
        assert_eq!(report.vehicle_states, None);
    }
}

#[test]
fn states_do_not_change_the_rest_of_a_report() {
    for format in FORMATS {
        let packets = vec![
            tank(),
            mpi_at(500, status(A, 0)),
            gun(format, 1000, [0.0; 2], &[3]),
            ecs(1100, repair_sync(A, -1.0, 9.0)),
            mpi_at(1200, status(A, 2)),
            mpi_at(1300, rearm(A, 3.0)),
        ];
        let parts = [recording(format, SERVER_PLAYER_NO, packets)];
        let [with, without] = [1000, 0].map(|max_vehicle_states| {
            let options = Options {
                max_vehicle_states,
                max_timeline_events: 100,
                max_weapon_observations: 100,
                max_track_points: 100,
                ..Options::default()
            };
            run(&parts, options)
        });
        assert_eq!(with.vehicle_states.unwrap().vehicles.len(), 1);
        assert_eq!(with.events, without.events);
        assert_eq!(with.final_state, without.final_state);
        assert_eq!(with.coverage, without.coverage);
        assert_eq!(with.timeline, without.timeline);
        assert_eq!(with.weapons, without.weapons);
        assert_eq!(with.tracks, without.tracks);
    }
}

#[test]
fn only_the_last_record_of_a_countdown_tells_how_it_ended() {
    use CountdownEnd::{Changed, Paused, RanOut, Stopped};
    let rocket = |ms, left| mpi_at(ms, unit_seconds(A, 80, left));
    for format in FORMATS {
        let packets = vec![
            tank(),
            // Rises a little, which is no end. Then the next one begins in the record
            // after the last of this one.
            rocket(1000, 0.4),
            rocket(1300, 0.1),
            rocket(1380, 0.12),
            rocket(1460, 0.04),
            rocket(1540, 6.0),
            // Stands still without a record, and goes on.
            rocket(2540, 5.0),
            rocket(9000, 4.92),
            // Its time passes, but it had stopped long before.
            rocket(10_000, 3.92),
            rocket(20_000, 0.0),
            rocket(21_000, 6.0),
            rocket(21_100, 3.0),
            // Close to its end, but with a pause.
            rocket(23_900, 0.2),
            rocket(25_000, 0.0),
            // A short pause close to the end is no end.
            rocket(26_000, 0.24),
            rocket(26_250, 0.2),
            rocket(26_410, 0.04),
            rocket(26_490, 0.0),
            rocket(27_000, 0.2),
            // The clock goes back, so nobody knows how long it was.
            rocket(26_900, 9.0),
            rocket(28_000, 0.24),
            // So soon that its time had not passed.
            rocket(28_010, 0.0),
            rocket(29_000, 5.0),
            rocket(28_500, 0.0),
            rocket(30_000, 0.1),
        ];
        let states = states(format, packets);
        let v = &states.vehicles[0];
        assert_eq!((states.decode_errors, v.replenishment.len()), (0, 1));
        let rockets = &v.replenishment[0];
        assert_eq!(rockets.kind, ReplenishmentKind::Rocket);
        let ends: Vec<_> = rockets
            .ends()
            .map(|(span, end)| (span.value.last_seconds.unwrap(), end))
            .collect();
        let expected = [
            (0.1, Some(Changed)),
            (0.04, Some(RanOut)),
            (5.0, Some(Paused)),
            (3.92, Some(Stopped)),
            (6.0, Some(Changed)),
            (0.2, Some(Stopped)),
            (0.24, Some(Paused)),
            (0.04, Some(RanOut)),
            (0.2, None),
            (9.0, Some(Changed)),
            (0.24, Some(Stopped)),
            (5.0, None),
            (0.1, None),
        ];
        assert_eq!(ends, expected);
    }
}

#[test]
fn every_replenishment_has_its_own_countdown() {
    use ReplenishmentKind::*;
    let kinds = [
        (78, Bullet),
        (79, SecondaryBullet),
        (80, Rocket),
        (81, SmokeGrenade),
        (85, Torpedo),
        (86, Bomb),
        (89, MachineGun),
        (90, CoaxialGun),
        (91, Mortar),
    ];
    for format in FORMATS {
        let mut packets = vec![tank()];
        for (id, _) in kinds {
            packets.push(mpi_at(1000, unit_seconds(A, id, f32::from(id))));
        }
        // Mines, and variables of aircraft with the same IDs.
        packets.push(mpi_at(1000, unit_seconds(A, 87, 5.0)));
        for id in [73, 74, 78, 80, 86, 193] {
            let data = reflection(&unit_object(0, A), id, &[1; 4]);
            packets.push(mpi_at(1100, data));
        }
        let states = states(format, packets);
        let v = &states.vehicles[0];
        assert_eq!((states.decode_errors, v.replenishment.len()), (0, 9));
        for (id, kind) in kinds {
            let left = v.replenishment_at(kind, Moment::Time(1100)).unwrap();
            assert_eq!(left.value.seconds, Some(f32::from(id)));
        }
        assert_eq!((v.healing.len(), v.healing_part.len()), (0, 0));
        assert!(v.regenerating.is_empty());

        // A kind without a record is not listed, also at a limit.
        let packets = vec![
            tank(),
            ecs(1000, extinguish_sync(A, [-1.0; 3], 2)),
            mpi_at(1100, rearm(A, 5.0)),
        ];
        let options = Options {
            max_vehicle_states: 1,
            ..Options::default()
        };
        let parts = [recording(format, SERVER_PLAYER_NO, packets)];
        let states = run(&parts, options).vehicle_states.unwrap();
        assert_eq!(states.omitted, 1);
        assert!(states.vehicles[0].replenishment.is_empty());
        let none = states.vehicles[0].replenishment_at(Bullet, Moment::Time(1050));
        assert_eq!(none, Err(StateGap::NotObserved));
    }
}

#[test]
fn lists_inside_a_state_count_against_the_budget() {
    use wrpl::ecs::AmmoStowageSlot;
    use wrpl_reconstruct::vehicle_state::BurningPart;
    for format in FORMATS {
        let of = |data: Vec<u8>, bytes| {
            let packets = vec![tank(), ecs(1000, data)];
            let options = Options {
                max_retained_bytes: bytes,
                ..options()
            };
            run(&[recording(format, SERVER_PLAYER_NO, packets)], options)
        };
        let bytes = |data| of(data, usize::MAX).retained.bytes;
        let stowage = |timers: usize, places: usize| {
            bytes(stowage_sync(A, &vec![None; timers], &vec![None; places]))
        };
        let empty = stowage(0, 0);
        let (place, timer) = (size_of::<AmmoStowageSlot>(), size_of::<Option<f32>>());
        assert_eq!(stowage(0, 40), empty + 40 * place as u64);
        assert_eq!(stowage(3, 0), empty + 3 * timer as u64);
        let fires = [0, 2].map(|n| bytes(fire_sync(A, true, &[7; 6][..3 * n])));
        let parts = 2 * size_of::<BurningPart>() as u64;
        assert_eq!(fires[1], fires[0] + parts);

        // Everything but the places of the second record fits.
        let report = of(stowage_sync(A, &[], &[None; 60]), empty as usize);
        assert!(report.retained.is_exhausted);
        let states = report.vehicle_states.unwrap();
        assert_eq!((states.omitted, states.vehicles.len()), (1, 0));
    }
}

#[test]
fn a_fire_is_a_list_of_burning_parts() {
    for format in FORMATS {
        // Local part 166 is part 950 of the game, and the second one has no global part.
        let (first, second) = (950 << 16 | 166, -1 << 16 | 7);
        let packets = vec![
            tank(),
            ecs(1000, fire_sync(A, false, &[])),
            ecs(2000, fire_sync(A, true, &[first, 27, -1])),
            // Only its effect is new.
            ecs(2040, fire_sync(A, true, &[first, 27, 3])),
            ecs(3000, fire_sync(A, true, &[first, 27, 3, second, 24, -1])),
            ecs(9000, fire_sync(A, true, &[])),
            ecs(9020, fire_sync(A, false, &[])),
            ecs(9500, fire_sync(A, true, &[first, 27])),
        ];
        let states = states(format, packets);
        assert_eq!(states.decode_errors, 1);
        let v = &states.vehicles[0];
        let fires = v
            .fire
            .iter()
            .map(|s| (s.value.is_burning, s.value.parts.len()));
        let expected = [(false, 0), (true, 1), (true, 2), (true, 0), (false, 0)];
        assert_eq!(fires.collect::<Vec<_>>(), expected);
        let burning = v.fire_at(Moment::Time(3500)).unwrap();
        let parts = burning.value.parts.iter();
        let parts: Vec<_> = parts
            .map(|p| (p.part_id, p.global_part_id, p.fire_params_id))
            .collect();
        assert_eq!(parts, [(166, 950, 27), (7, -1, 24)]);
        assert_eq!(v.fire[1].last.time_ms, 2040);
        let before = v.fire_at(Moment::Time(999));
        assert_eq!(before, Err(StateGap::NotObserved));
    }
}

#[test]
fn an_extinguisher_is_used_when_its_time_ends() {
    const NO: f32 = -1.0;
    let sync = |ms, seconds, count| ecs(ms, extinguish_sync(A, seconds, count));
    for format in FORMATS {
        let packets = vec![
            tank(),
            sync(1000, [NO; 3], 2),
            sync(5000, [5.0, 2.0, NO], 2),
            sync(7000, [NO, NO, 22.0], 1),
            sync(22_000, [NO; 3], 1),
            sync(23_000, [NO; 3], 1),
            // As a ship: its time changes, and extinguishing stops.
            sync(30_000, [NO, 10.0, NO], 0),
            sync(30_040, [NO, 41.8, NO], 0),
            sync(35_000, [NO; 3], 0),
            // With the extinguisher of an ally, so nothing of this vehicle is used.
            sync(36_000, [NO, 3.9, NO], 0),
            sync(39_920, [NO; 3], 0),
            // The next record is long after the time, so its end is not known.
            sync(39_930, [NO, 0.02, NO], 0),
            sync(39_990, [NO; 3], 0),
            sync(39_991, [NO, 0.01, NO], 0),
            sync(39_999, [NO, 0.01, NO], 0),
            sync(41_000, [NO; 3], 0),
            sync(41_500, [NO, 3.0, NO], 0),
            sync(41_600, [f32::NAN, NO, NO], 1),
            sync(42_000, [NO; 3], -1),
        ];
        let states = states(format, packets);
        assert_eq!(states.decode_errors, 2);
        let v = &states.vehicles[0];
        assert_eq!(v.extinguisher.len(), 15);
        let used: Vec<_> = v.extinguishings().collect();
        let done = used.iter().map(|u| (u.records.len(), u.is_completed()));
        let expected = [
            (1, Some(true)),
            (2, Some(false)),
            (1, Some(true)),
            (1, Some(true)),
            // A repeated time that is left is another record, as it counts from there.
            (2, None),
            (1, None),
        ];
        assert_eq!(done.collect::<Vec<_>>(), expected);
        let start = used[0].records[0].value;
        let times = (start.seconds, start.crew_busy_seconds, start.ready_seconds);
        assert_eq!(times, (Some(2.0), Some(5.0), None));
        // The time of the next one is of the mission, not from the record on.
        let after = v.extinguisher_at(Moment::Time(8000)).unwrap().value;
        assert_eq!((after.count, after.ready_seconds), (1, Some(22.0)));
        let ready = v.extinguisher_at(Moment::Time(23_000)).unwrap();
        assert_eq!((ready.value.count, ready.value.ready_seconds), (1, None));
        assert_eq!(ready.last.time_ms, 23_000);
    }
}

#[test]
fn healing_and_regeneration_are_different_states() {
    let healing = |ms, left| mpi_at(ms, unit_seconds(A, 74, left));
    let part = |ms, part: u16| {
        let data = reflection(&unit_object(1, A), 73, &part.to_le_bytes());
        mpi_at(ms, data)
    };
    let members = [(0, false, -1.0), (1, true, -1.0)];
    let healed = [(0, false, -1.0), (1, false, -1.0)];
    for format in FORMATS {
        let packets = vec![
            tank(),
            part(1000, 0xffff),
            healing(1000, -1.0),
            mpi_at(1000, crew(A, 1, &members)),
            mpi_at(1500, regenerating(A, true)),
            mpi_at(2500, regenerating(A, false)),
            part(3000, 1639),
            healing(3000, 20.0),
            healing(22_900, 0.1),
            mpi_at(23_000, crew_healed(A, 2, &healed, 83.0)),
            part(23_000, 0xffff),
            healing(23_000, -0.02),
            mpi_at(83_000, crew(A, 2, &healed)),
            mpi_at(84_000, crew_healed(A, 2, &healed, f32::NAN)),
        ];
        let states = states(format, packets);
        assert_eq!(states.decode_errors, 1);
        let v = &states.vehicles[0];
        let parts: Vec<_> = v.healing_part.iter().map(|s| s.value).collect();
        assert_eq!(parts, [None, Some(1639), None]);
        let named = v.healing_part_at(Moment::Time(13_000)).unwrap();
        assert_eq!(named.value, Some(1639));
        let running = v.healing_at(Moment::Time(13_000)).unwrap();
        assert_eq!(running.remaining_seconds(13_000), Some(10.0));
        let ready = v.crew.iter().map(|s| s.value.healing_ready_seconds);
        assert_eq!(ready.collect::<Vec<_>>(), [None, Some(83.0), None]);
        let on = [1499, 1500, 2500].map(|ms| v.regenerating_at(Moment::Time(ms)));
        assert_eq!(on[0], Err(StateGap::NotObserved));
        assert_eq!(
            on[1..].iter().map(|s| s.unwrap().value).collect::<Vec<_>>(),
            [true, false]
        );
    }
}

#[test]
fn a_stowage_has_places_and_the_time_of_the_next_transfer() {
    let full = Some((0, None));
    let sync = |ms, timers: &[_], places: &[_]| ecs(ms, stowage_sync(A, timers, places));
    for format in FORMATS {
        let packets = vec![
            tank(),
            sync(1000, &[None, None], &[full, full, Some((3, Some(5)))]),
            sync(1010, &[None, None], &[full, full, Some((3, Some(5)))]),
            sync(2000, &[Some(6.0), None], &[None, full, Some((3, Some(5)))]),
            sync(5000, &[Some(6.0), None], &[None, full, Some((3, Some(5)))]),
            sync(8000, &[None, None], &[full, None, Some((3, Some(5)))]),
            sync(9000, &[Some(f32::NAN), None], &[full, None, None]),
        ];
        let states = states(format, packets);
        assert_eq!(states.decode_errors, 1);
        let v = &states.vehicles[0];
        assert_eq!(v.stowage.len(), 4);
        let first = v.stowage_at(Moment::Time(1500)).unwrap();
        assert_eq!(first.last.time_ms, 1010);
        let some = AmmoStowageSlot::NonEmpty {
            slot_byte: 3,
            amount: AmmoStowageAmount::Explicit(5),
        };
        assert_eq!(first.value.places[2], some);
        let moving = &v.stowage_at(Moment::Time(3000)).unwrap().value;
        assert_eq!(*moving.timer_seconds, [Some(6.0), None]);
        assert_eq!(moving.places[0], AmmoStowageSlot::Empty);
        let moved = &v.stowage_at(Moment::Time(9000)).unwrap().value;
        assert_eq!(moved.places[1], AmmoStowageSlot::Empty);
    }
}
