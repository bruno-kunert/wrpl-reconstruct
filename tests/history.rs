//! `Report::world_at`, `vehicle_at` and `resolve` against the states that the
//! pass takes at requested times and packets, and against written values.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::{Recording, StreamEvent, TimestampOrigin};
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::mission::{MissionGap, Team};
use wrpl_reconstruct::stats::Stat;
use wrpl_reconstruct::{
    Association, Boundary, CutoffStatus, EntityGap, Moment, Options, PlayerSlot, Report,
    StateScope, UnitState, reconstruct, reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(20 << 10);
/// The slot of `A` with the next generation.
const A2: EntityId = EntityId(20 << 10 | 1);
const B: EntityId = EntityId(21 << 10);
const C: EntityId = EntityId(22 << 10);

fn kept() -> Options {
    Options {
        max_track_points: 10_000,
        max_world_changes: 10_000,
        ..Options::default()
    }
}

fn build(format: u32, parts: &[(u16, Vec<Packet>)]) -> Vec<Vec<u8>> {
    let build = |(n, packets): &(u16, Vec<Packet>)| {
        part(format, *n, SERVER_PLAYER_NO, packets.clone()) //
    };
    parts.iter().map(build).collect()
}

fn run(parts: &[Vec<u8>], entry: Option<u16>, options: Options) -> Report {
    let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    match entry {
        None => reconstruct(&recording, options),
        Some(anchor) => reconstruct_from_seek(&recording, anchor, options),
    }
    .unwrap()
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % limit
    }
    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }
    fn of<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())]
    }
}

/// A change of few entities, slots and unit indices, so that all are reused.
fn change(rng: &mut Rng, format: u32) -> (PacketType, Vec<u8>) {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    let id = rng.of(&[A, A2, B, C]);
    let slot = rng.below(3);
    let index = rng.of(&[7, 7, 8]);
    match rng.below(10) {
        0 | 1 => (Ecs, create(id, false, index, slot as i32, 0)),
        2 => (Ecs, destroy(id)),
        3 => {
            let owner = (slot as i32 - 1).to_le_bytes();
            let current = [(rng.below(2) as u8) << 7];
            let storage = fields(&[(13, &owner, 32), (14, &current, 1)]);
            (Ecs, update_storage(id, storage))
        }
        4 => (Mpi, owned(slot as u16, rng.of(&[id, EntityId(0)]))),
        5 => (Mpi, status(id, rng.below(4) as u16)),
        6 | 7 => {
            let position = [rng.below(1000) as f32, 2.0, 3.0];
            (AircraftSmall, aircraft_at(format, index, position))
        }
        8 => {
            let carrier = rng.of(&[id::GROUND_SYNC, id::CLIENT_GROUND_SYNC]);
            (Mpi, ground(format, carrier, 1, 0, &motion()))
        }
        _ => (Mpi, vec![0; 4]),
    }
}

/// Parts with repeated clocks, packets without a clock, missing parts, seek
/// snapshots, cut ends and, in some, a clock that goes back.
fn recording(rng: &mut Rng, format: u32) -> Vec<(u16, Vec<Packet>)> {
    let goes_back = rng.one_in(4);
    let mut time = rng.below(4) as u32;
    let mut parts = Vec::new();
    let mut number = 0;
    for last in (0..=rng.below(4)).rev() {
        let mut packets = vec![];
        // Without a clock until the first one of the part.
        let mut silent: u32 = rng.of(&[0, 0, 1, 3]);
        if number == 0 {
            packets.push((PacketType::Ecs, Some(time), create(C, true, 9, 1, 0)));
        }
        for _ in 0..rng.below(14) {
            let (kind, data) = change(rng, format);
            time += rng.of(&[0, 0, 1, 1, 2, 5]);
            if goes_back && rng.one_in(8) {
                time = time.saturating_sub(4);
            }
            let clock = (silent == 0).then_some(time);
            silent = silent.saturating_sub(1);
            packets.push((kind, clock, data));
        }
        let successor = if number == 0 { 1 } else { number + 2 };
        let to = successor + rng.of(&[0, 0, 2]);
        match last {
            0 if rng.one_in(4) => {}
            0 => packets.push(end(time + 1)),
            _ => packets.push(next(to)),
        }
        parts.push((number, packets));
        if last > 0 && to > 1 && rng.one_in(3) {
            let states = [
                (PacketType::Mpi, owned(1, A)),
                (PacketType::Mpi, status(B, 1)),
            ];
            let states = states.map(|(kind, data)| (kind, Some(time), data));
            let link = std::iter::once(next(to));
            parts.push((to - 1, states.into_iter().chain(link).collect()));
        }
        number = to;
    }
    parts
}

/// The first packet without a clock.
fn first_untimed(parts: &[Vec<u8>], entry: Option<u16>) -> u64 {
    let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let mut stream = recording.stream_from(entry.unwrap_or(0));
    while let Some(event) = stream.next_event().unwrap() {
        if let StreamEvent::Packet(packet) = event
            && packet.provenance.timestamp_origin == TimestampOrigin::InitialPartDefault
        {
            return packet.provenance.stream_packet_index;
        }
    }
    u64::MAX
}

/// Compares every time and packet with what the pass took there. A history that
/// ends early has the same state or none, and none after the first missing one.
fn compare(parts: &[(u16, Vec<Packet>)], format: u32, entry: Option<u16>, options: Options) {
    let whole = options.max_world_changes >= kept().max_world_changes;
    let boundary = |(n, packets): &(u16, Vec<Packet>)| {
        let part = *n;
        (0..packets.len() as u64).map(move |index| Boundary::AfterPacket { part, index })
    };
    let options = Options {
        snapshot_times_ms: (0..90).collect(),
        boundaries: parts.iter().flat_map(boundary).collect(),
        ..options
    };
    let files = build(format, parts);
    let untimed = first_untimed(&files, entry);
    let report = run(&files, entry, options);
    let ended = |found: &Result<_, _>| !whole && *found == Err(CutoffStatus::NotRetained);

    // Not in order, and each twice.
    let times = report.snapshots.len();
    let mut none_from = u32::MAX;
    for i in (0..2 * times).map(|i| i * 37 % times) {
        let taken = &report.snapshots[i];
        let time = taken.requested_ms;
        let found = report.world_at(Moment::Time(time));
        let resolved = report.resolve(time);
        let is_open = matches!(resolved.state, Some(Moment::Packet(last)) if untimed <= last);
        if ended(&found) {
            none_from = none_from.min(time);
            assert_eq!(
                (resolved.status, resolved.state),
                (CutoffStatus::NotRetained, None)
            );
            continue;
        }
        assert_eq!(found, taken.state.clone().ok_or(taken.status), "{time} ms");
        match resolved.state {
            Some(packet) => {
                // Also open if the packet without a clock changed no world state.
                let expected = match is_open {
                    true => CutoffStatus::IncludesUntimedPackets,
                    false => taken.status,
                };
                assert_eq!(resolved.status, expected);
                assert_eq!(report.world_at(packet), found);
            }
            // No packet is before this time.
            None if found.is_ok() => assert_eq!(resolved.status, CutoffStatus::NoReplayTime),
            None => assert_eq!(resolved.status, taken.status),
        }
    }
    for time in (0..90).filter(|&time| time > none_from) {
        assert!(report.world_at(Moment::Time(time)).is_err());
    }

    let visited = report.completion.visited_parts.iter();
    let order = visited.flat_map(|n| boundary(parts.iter().find(|p| p.0 == *n).unwrap()));
    let mut is_over = false;
    for (packet, at) in order.enumerate() {
        let found = report.world_at(Moment::Packet(packet as u64));
        is_over |= ended(&found);
        if is_over {
            assert_eq!(found, Err(CutoffStatus::NotRetained));
            continue;
        }
        let taken = report.boundaries.iter().find(|b| b.boundary == at).unwrap();
        let taken = taken.state.as_ref().unwrap();
        assert_eq!(&found.unwrap(), taken, "packet {packet}");
        for vehicle in &report.vehicles {
            let found = report.vehicle_at(vehicle.episode, Moment::Packet(packet as u64));
            let live = taken.entity(vehicle.episode.entity);
            let live = live.filter(|e| e.episode == vehicle.episode);
            assert_eq!(found, Ok(live.and_then(|e| e.vehicle.as_deref().cloned())));
        }
    }
}

#[test]
fn every_state_is_the_one_of_the_pass() {
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    for round in 0..300 {
        let format = FORMATS[round % 2];
        let parts = recording(&mut rng, format);
        compare(&parts, format, None, kept());
        for &(anchor, _) in parts.iter().filter(|p| p.0 != 0 && p.0 % 2 == 0) {
            compare(&parts, format, Some(anchor), kept());
        }
    }
}

#[test]
fn a_history_ends_at_the_first_change_that_is_not_kept() {
    let mut rng = Rng(0xD1B5_4A32_D192_ED03);
    for round in 0..30 {
        let format = FORMATS[round % 2];
        let parts = recording(&mut rng, format);
        for limit in 0..25 {
            let changes = Options {
                max_world_changes: limit,
                ..kept()
            };
            let points = Options {
                max_world_changes: 9_999,
                max_track_points: limit,
                ..kept()
            };
            let filter = Options {
                max_world_changes: 9_999,
                track_entities: Some([A].into()),
                ..kept()
            };
            for options in [changes, points, filter] {
                compare(&parts, format, None, options);
            }
        }
    }
}

#[test]
fn a_limit_keeps_all_states_before_it() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    for format in FORMATS {
        let packets = vec![
            (Ecs, Some(10), create(A, true, 7, 3, 0)), // clock, entity, storage
            (AircraftSmall, Some(10), aircraft(format, 7)),
            (Mpi, Some(20), status(A, 1)), // clock, state
            (AircraftSmall, Some(20), aircraft(format, 7)),
            (Mpi, Some(20), owned(3, A)), // reference
            end(30),                      // clock
        ];
        let parts = build(format, &[(0, packets)]);
        // Changes, track points and the packets that have a state.
        for (changes, points, states) in [
            (2, 9, 0),
            (3, 9, 2),
            (4, 9, 2),
            (5, 9, 4),
            (6, 9, 5),
            (7, 9, 6),
            (9, 0, 1),
            (9, 1, 3),
            (9, 2, 6),
        ] {
            let options = Options {
                max_world_changes: changes,
                max_track_points: points,
                ..Options::default()
            };
            let report = run(&parts, None, options);
            let has_state = |packet| report.world_at(Moment::Packet(packet)).is_ok();
            let found: Vec<_> = (0..6).filter(|&packet| has_state(packet)).collect();
            assert_eq!(found, (0..states).collect::<Vec<_>>(), "{changes} {points}");
        }
    }
}

#[test]
fn a_state_without_its_track_points_is_not_given() {
    use PacketType::{AircraftSmall, Ecs};
    for format in FORMATS {
        let moved = |time| (AircraftSmall, Some(time), aircraft(format, 7));
        let created = (Ecs, Some(10), create(A, true, 7, 3, 0));
        let packets = vec![created, moved(20), moved(30), moved(40), end(50)];
        let mut report = run(&build(format, &[(0, packets)]), None, kept());
        let states = |report: &Report| {
            let vehicle = report.vehicles[0].episode;
            [10, 20, 30, 40].map(|ms| {
                let at = Moment::Time(ms);
                let vehicle = report.vehicle_at(vehicle, at).map(|_| ());
                assert_eq!(report.world_at(at).map(|_| ()), vehicle);
                vehicle.is_ok()
            })
        };
        assert_eq!(states(&report), [true; 4]);
        report.tracks[0].points.remove(1);
        assert_eq!(states(&report), [true, true, false, true]);
        report.tracks.clear();
        assert_eq!(states(&report), [true, false, false, false]);
    }
}

#[test]
fn a_reused_id_has_the_state_of_its_own_episode() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    for format in FORMATS {
        let at = |x| aircraft_at(format, 7, [x, 2.0, 3.0]);
        let packets = vec![
            (Mpi, Some(5), owned(3, A)),                // 0, not created yet
            (Ecs, Some(10), create(A, true, 7, 3, 0)),  // 1
            (AircraftSmall, Some(20), at(1.0)),         // 2
            (Mpi, Some(30), status(A, 2)),              // 3
            (Ecs, Some(40), destroy(A)),                // 4
            (AircraftSmall, Some(45), at(2.0)),         // 5, names nothing
            (Ecs, Some(50), create(A, false, 7, 3, 0)), // 6
            (AircraftSmall, Some(50), at(3.0)),         // 7
            (AircraftSmall, Some(60), at(4.0)),         // 8
            (Mpi, Some(70), owned(3, A)),               // 9
            end(80),
        ];
        let report = run(&build(format, &[(0, packets)]), None, kept());
        let [first, second] = [0, 1].map(|i| report.vehicles[i].episode);
        assert_eq!(
            [first, second].map(|e| (e.entity, e.first_packet)),
            [(A, 1), (A, 6)]
        );
        // Place, its packet clock and the unit state.
        let vehicle = |episode, ms| {
            let vehicle = report.vehicle_at(episode, Moment::Time(ms)).unwrap()?;
            let place = vehicle
                .aircraft
                .map(|a| (a.value.position[0], a.time_ms().unwrap()));
            Some((place, vehicle.state.map(|s| s.value)))
        };
        let first_states = [9, 10, 29, 39, 40, 60].map(|ms| vehicle(first, ms));
        assert_eq!(
            first_states,
            [
                None,
                Some((None, None)),
                Some((Some((1.0, 20)), None)),
                Some((Some((1.0, 20)), Some(UnitState::Dead))),
                None,
                None,
            ]
        );
        // Neither place nor state of the first one.
        let second_states = [39, 49, 50, 59, 80].map(|ms| vehicle(second, ms));
        let alive = |x, ms| Some((Some((x, ms)), None));
        assert_eq!(
            second_states,
            [None, None, alive(3.0, 50), alive(3.0, 50), alive(4.0, 60)]
        );
        let association = |ms| {
            let world = report.world_at(Moment::Time(ms)).unwrap();
            world.player(PlayerSlot(3)).map(|p| p.association)
        };
        assert_eq!(association(4), None);
        assert_eq!(association(10), Some(Association::Resolved(first)));
        assert!(matches!(association(60), Some(Association::Unresolved(_))));
        assert_eq!(association(70), Some(Association::Resolved(second)));
        assert_eq!(
            report.world_at(Moment::Time(81)),
            Err(CutoffStatus::BeyondObservedTime)
        );
    }
}

#[test]
fn nothing_from_before_a_missing_part_is_in_a_later_state() {
    use PacketType::{Ecs, Mpi};
    for format in FORMATS {
        let first = vec![
            (Ecs, Some(10), create(A, true, 7, 3, 0)),
            (Mpi, Some(15), owned(3, A)),
            (Mpi, Some(100), status(A, 2)),
            next(3),
        ];
        let second = |clock| {
            vec![
                (Mpi, None, owned(4, A)),
                (Ecs, Some(clock), create(B, false, 7, 5, 0)),
                end(200),
            ]
        };
        let missing = Err(CutoffStatus::MissingPart);
        // The clock after the gap and the live vehicles at 99, 100, 103 and 110 ms.
        for (clock, live) in [
            (100, [Ok(A), missing, Ok(B), Ok(B)]),
            (105, [Ok(A), Ok(A), missing, Ok(B)]),
        ] {
            let parts = build(format, &[(0, first.clone()), (3, second(clock))]);
            let report = run(&parts, None, kept());
            let at = |at| {
                let world = report.world_at(at)?;
                let [entity] = &world.entities[..] else {
                    panic!("{world:?}");
                };
                Ok(entity.episode.entity)
            };
            assert_eq!([99, 100, 103, 110].map(|ms| at(Moment::Time(ms))), live);
            let gap = report.part_gaps[0].next.unwrap().stream_packet_index;
            assert_eq!(at(Moment::Packet(gap - 1)), Ok(A));
            let after = report.world_at(Moment::Packet(gap)).unwrap();
            assert!(after.entities.is_empty());
            assert_eq!(
                after.summary.scope,
                StateScope::SinceMissingPart { part: 3 }
            );
            let [player] = after.players[..] else {
                panic!("{after:?}");
            };
            assert_eq!(player.slot, PlayerSlot(4));
            assert_eq!(
                player.association,
                Association::Unresolved(wrpl_reconstruct::AssociationGap::EntityAtObservation(
                    EntityGap::BeforeEntry
                ))
            );
        }
        // The clock goes back to 50 ms after the gap, so the times up to 100 ms are on
        // both sides.
        let parts = build(format, &[(0, first), (3, second(50))]);
        let report = run(&parts, None, kept());
        for ms in [50, 60, 100] {
            let found = report.world_at(Moment::Time(ms));
            assert_eq!(found, Err(CutoffStatus::MissingPart));
        }
        for (ms, entity, scope) in [
            (10, A, StateScope::FromStart),
            (101, B, StateScope::SinceMissingPart { part: 3 }),
            (150, B, StateScope::SinceMissingPart { part: 3 }),
        ] {
            let world = report.world_at(Moment::Time(ms)).unwrap();
            let live: Vec<_> = world.entities.iter().map(|e| e.episode.entity).collect();
            assert_eq!((live, world.summary.scope), (vec![entity], scope));
        }
        let last = report.world_at(Moment::Packet(u64::MAX)).unwrap();
        assert_eq!(last, report.final_state);
    }
}

#[test]
fn a_resolved_time_is_one_moment_for_every_lookup() {
    use PacketType::{Ecs, Mpi, ReplayHeaderInfo};
    const SHOT: EntityId = EntityId(30 << 10);
    for format in FORMATS {
        let named = |time, account, kills| {
            let mut vars = PlayerVars::new(3);
            vars.account = Some(account);
            vars.kills_deaths = Some((kills, 0));
            (Mpi, Some(time), players(&[vars]))
        };
        let turret = |yaw| {
            let state = ground_state([0; 3], &[Some(([yaw, 0], [0, 0]))], &[]);
            ground_slots(format, id::GROUND_SYNC, yaw as u16, 0, 1, &state)
        };
        let tickets = |left: u16| mission_vars(15, 1, &[(3, &left.to_le_bytes())]);
        let launch = create_rocket(SHOT, true, A, 8, false, [1.0; 3]);
        let packets = vec![
            (ReplayHeaderInfo, Some(0), class_sync()),
            named(10, 1001, 1),
            (Ecs, Some(20), create(A, true, 7, 3, 3)),
            (Mpi, Some(30), owned(3, A)),
            (Mpi, Some(40), turret(1)),
            (Mpi, Some(40), tickets(900)),
            (Ecs, Some(50), launch),
            (Mpi, Some(60), turret(2)),
            (Ecs, Some(70), destroy(SHOT)),
            named(80, 1002, 0), // another account at the slot
            (Mpi, Some(80), tickets(800)),
            (Ecs, Some(90), destroy(A)),
            end(100),
        ];
        let options = Options {
            max_timeline_events: 1000,
            max_weapon_observations: 1000,
            max_projectile_samples: 1000,
            max_mission_events: 1000,
            ..kept()
        };
        let report = run(&build(format, &[(0, packets)]), None, options);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let weapons = &report.weapons.as_ref().unwrap().vehicles[0];
        let projectiles = report.projectiles.as_ref().unwrap();
        // Occupancy, kills, vehicle, turret state, projectile and tickets.
        let at = |at: Moment| {
            let Moment::Packet(packet) = at else {
                panic!("{at:?}");
            };
            let player = players.at(PlayerSlot(3), at).unwrap();
            let state = weapons.at(at).map(|s| s.time_ms().unwrap());
            let mission = report.mission.as_ref().unwrap();
            let tickets = mission.team_at(Team(1), at).ok();
            (
                player.id.occupancy,
                player.statistic_at(Stat::Kills, at).unwrap().value,
                player.vehicle_at(at).unwrap().is_some(),
                state,
                projectiles.at(SHOT, packet).is_some(),
                tickets.map(|t| t.tickets.unwrap().value),
            )
        };
        let found = [75, 10, 50, 100, 39, 69, 80].map(|ms| {
            let resolved = report.resolve(ms);
            assert_eq!(resolved.status, CutoffStatus::ObservedPrefix);
            at(resolved.state.unwrap())
        });
        assert_eq!(
            found,
            [
                (0, 1, true, Some(60), false, Some(900)),
                (0, 1, false, None, false, None),
                (0, 1, true, Some(40), true, Some(900)),
                (1, 0, false, None, false, Some(800)),
                (0, 1, true, None, false, None),
                (0, 1, true, Some(60), true, Some(900)),
                (1, 0, false, Some(60), false, Some(800)),
            ]
        );
    }
}

#[test]
fn a_history_has_to_be_requested() {
    let packets = vec![
        (PacketType::Ecs, Some(10), create(A, true, 7, 3, 0)),
        end(20),
    ];
    let parts = build(FORMAT_18C37, &[(0, packets)]);
    let report = run(&parts, None, Options::default());
    let none = CutoffStatus::NotRetained;
    assert_eq!(report.world_at(Moment::Time(10)), Err(none));
    assert_eq!(report.world_at(Moment::Packet(0)), Err(none));
    let vehicle = report.vehicles[0].episode;
    assert_eq!(report.vehicle_at(vehicle, Moment::Packet(0)), Err(none));
    assert_eq!(report.resolve(10).status, none);
}

#[test]
fn a_resolved_time_says_if_any_list_has_a_packet_without_a_clock() {
    use PacketType::{Ecs, Mpi};
    for format in FORMATS {
        let tickets = |left: u16| mission_vars(15, 1, &[(3, &left.to_le_bytes())]);
        let first = vec![
            (Ecs, Some(10), create(A, true, 7, 3, 3)),
            (Mpi, Some(20), tickets(900)),
            next(1),
        ];
        // Before or after 30 ms. It changes the mission but not the world.
        let second = vec![(Mpi, None, tickets(800)), end(60)];
        let options = Options {
            snapshot_times_ms: vec![30],
            max_mission_events: 100,
            ..kept()
        };
        let report = run(&build(format, &[(0, first), (1, second)]), None, options);
        assert_eq!(report.snapshots[0].status, CutoffStatus::ObservedPrefix);
        let mission = report.mission.as_ref().unwrap();
        let tickets = |at| {
            let state = mission.team_at(Team(1), at)?;
            Ok(state.tickets.unwrap().value)
        };
        for (ms, status, left) in [
            (19, CutoffStatus::ObservedPrefix, None),
            (30, CutoffStatus::IncludesUntimedPackets, Some(800)),
        ] {
            let resolved = report.resolve(ms);
            assert_eq!(resolved.status, status);
            let at = resolved.state.unwrap();
            assert_eq!(left.map(|_| tickets(at)), left.map(Ok));
        }
        // By time alone, nobody knows which one it was.
        let by_time = [19, 30, 60].map(|ms| tickets(Moment::Time(ms)));
        let open = Err(MissionGap::Untimed);
        assert_eq!(by_time, [Err(MissionGap::NotObserved), open, Ok(800)]);
    }
}
