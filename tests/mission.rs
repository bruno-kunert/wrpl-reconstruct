//! Mission state, captures and the result.

use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::reflection::ObjectiveStatus;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::combat::CombatKind;
use wrpl_reconstruct::mission::{
    AirfieldPlace, AreaShape, Change, Mission, MissionEvent as E, MissionGap, ObjectiveClass,
    ObjectiveId, ObjectiveKind, OutcomeGap, SessionState, Team, WIN_AWARD, ZoneFlags,
};
use wrpl_reconstruct::stats::ResultStatus;
use wrpl_reconstruct::{Moment, Options, PlayerSlot, Provenance, Report, reconstruct};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const ONE: Team = Team(1);
const TWO: Team = Team(2);
const ZONE: ObjectiveId = objective(ObjectiveClass::Zone, 0, 0);

const fn objective(class: ObjectiveClass, index: u16, occurrence: u32) -> ObjectiveId {
    ObjectiveId {
        class,
        index,
        occurrence,
    }
}
fn first<T>(after: T) -> Change<T> {
    Change {
        before: None,
        after,
    }
}
fn change<T>(before: T, after: T) -> Change<T> {
    Change {
        before: Some(before),
        after,
    }
}

fn options() -> Options {
    Options {
        max_timeline_events: 1000,
        max_mission_events: 1000,
        ..Options::default()
    }
}
fn open(parts: &[Vec<u8>]) -> Recording<&[u8]> {
    Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap()
}
fn run_as(format: u32, recorder: i32, packets: Vec<Packet>, options: Options) -> Report {
    let mut all = vec![(PacketType::ReplayHeaderInfo, Some(0), class_sync())];
    all.extend(packets);
    all.push(end(9000));
    reconstruct(&open(&[part(format, 0, recorder, all)]), options).unwrap()
}
fn run(format: u32, packets: Vec<Packet>) -> Report {
    run_as(format, SERVER_PLAYER_NO, packets, options())
}

fn mpi(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Mpi, Some(time), data)
}
fn tickets(time: u32, team: u16, value: u16) -> Packet {
    mpi(time, mission_vars(15, team, &[(3, &value.to_le_bytes())]))
}
/// Owner, progress and capturing team of a capture zone.
fn state(time: u32, index: u16, owner: u8, progress: i8, team: u8) -> Packet {
    let vars: [(u16, &[u8]); 3] = [(2, &[owner]), (67, &[progress as u8]), (68, &[team])];
    mpi(time, mission_vars(5, index, &vars))
}
/// The capture zone 0 in the area 3, a cylinder.
fn defined(time: u32) -> Packet {
    let records = [
        zone(0, 0, 3, 0x420, Some((0, 0))),
        area(3, 2, 20.0, [100.0, 5.0, 200.0], &[]),
    ];
    mpi(time, replicas(&records))
}
fn player(time: u32, slot: u16, team: Option<u8>, captures: Option<i32>) -> Packet {
    let mut vars = PlayerVars::new(slot);
    vars.account = team.map(|_| 1000 + i64::from(slot));
    vars.team = team;
    vars.stat = captures.map(|captures| {
        let mut stat = [0; 24];
        stat[CAPTURE_ZONE] = captures;
        stat
    });
    mpi(time, players(&[vars]))
}
/// Place of the capture counter among the statistics.
const CAPTURE_ZONE: usize = 11;

fn mission(report: &Report) -> &Mission {
    report.mission.as_ref().unwrap()
}
fn told(report: &Report) -> Vec<(u64, E)> {
    let events = mission(report).events.iter();
    events
        .map(|e| (e.at.stream_packet_index, e.value))
        .collect()
}

#[test]
fn tickets_keep_first_values_and_changes() {
    for format in FORMATS {
        for recorder in [SERVER_PLAYER_NO, 4] {
            let packets = vec![
                tickets(10, 1, 0),   // 1
                tickets(20, 1, 900), // 2
                tickets(20, 2, 900), // 3
                tickets(30, 1, 900), // 4, repeated for a client
                tickets(40, 1, 850), // 5
                tickets(50, 2, 0),   // 6
                tickets(60, 0, 7),   // 7, no team
                tickets(60, 3, 7),   // 8, no team
            ];
            let report = run_as(format, recorder, packets, options());
            let recorder = u16::try_from(recorder).ok().map(PlayerSlot);
            assert_eq!(report.recorder, recorder);
            assert_eq!(
                told(&report),
                [
                    (1, E::Tickets(ONE, first(0))),
                    (2, E::Tickets(ONE, change(0, 900))),
                    (3, E::Tickets(TWO, first(900))),
                    (5, E::Tickets(ONE, change(900, 850))),
                    (6, E::Tickets(TWO, change(900, 0))),
                ]
            );
            let mission = mission(&report);
            let how: Vec<_> = mission.events.iter().map(|e| e.provenance).collect();
            assert_eq!(how[0], Provenance::Observed);
            assert_eq!(how[1], Provenance::Reconstructed);
            let of = |at| {
                let state = mission.team_at(ONE, at)?;
                Ok(state.tickets.map(|t| (t.value, t.at.stream_packet_index)))
            };
            assert_eq!(of(Moment::Packet(0)), Err(MissionGap::NotObserved));
            assert_eq!(of(Moment::Packet(1)), Ok(Some((0, 1))));
            // The repeated value is not a new one, and later ones are not used.
            assert_eq!(of(Moment::Packet(4)), Ok(Some((900, 2))));
            assert_eq!(of(Moment::Time(39)), Ok(Some((900, 2))));
            assert_eq!(of(Moment::Time(40)), Ok(Some((850, 5))));
            assert_eq!(of(Moment::Time(9)), Err(MissionGap::NotObserved));
            let first = mission.team_at(TWO, Moment::Packet(4)).unwrap();
            assert_eq!(first.zone_score, None);
            // In the order of the other records.
            let combat = report.combat();
            let entries = combat.entries().iter();
            let mission = entries.filter(|e| matches!(e.kind, CombatKind::Mission(_)));
            assert_eq!(mission.count(), 5);
        }
    }
}

#[test]
fn the_mission_changes_nothing_else() {
    let packets = || {
        vec![
            defined(10),
            tickets(20, 1, 900),
            player(30, 3, Some(1), Some(0)),
            state(40, 0, 1, -100, 0),
        ]
    };
    let with = run(FORMAT_18C37, packets());
    let without = Options {
        max_mission_events: 0,
        ..options()
    };
    let without = run_as(FORMAT_18C37, SERVER_PLAYER_NO, packets(), without);
    assert_eq!(without.mission, None);
    assert_eq!(without.combat().players().unwrap().captures(), None);
    assert_eq!(with.timeline, without.timeline);
    assert_eq!(with.coverage, without.coverage);
    assert_eq!(with.final_state, without.final_state);
}

#[test]
fn a_capture_zone_from_neutral_to_the_other_team() {
    for format in FORMATS {
        let packets = vec![
            defined(10),              // 1
            defined(15),              // 2, for the next client
            state(20, 0, 0, -40, 1),  // 3
            state(30, 0, 1, -100, 0), // 4
            state(40, 0, 1, -96, 2),  // 5
            state(50, 0, 0, -95, 2),  // 6
            state(60, 0, 2, 100, 0),  // 7
        ];
        let report = run(format, packets);
        let zone = |change| E::Owner(ZONE, change);
        assert_eq!(
            told(&report),
            [
                (1, E::Defined(ZONE)),
                (1, zone(first(None))),
                (1, E::Flags(ZONE, first(ZoneFlags(0x420)))),
                (1, E::Progress(ZONE, first(0))),
                (1, E::Capturing(ZONE, first(None))),
                (3, E::Progress(ZONE, change(0, -40))),
                (3, E::Capturing(ZONE, change(None, Some(ONE)))),
                (4, zone(change(None, Some(ONE)))),
                (4, E::Progress(ZONE, change(-40, -100))),
                (4, E::Capturing(ZONE, change(Some(ONE), None))),
                (5, E::Progress(ZONE, change(-100, -96))),
                (5, E::Capturing(ZONE, change(None, Some(TWO)))),
                (6, zone(change(Some(ONE), None))),
                (6, E::Progress(ZONE, change(-96, -95))),
                (7, zone(change(None, Some(TWO)))),
                (7, E::Progress(ZONE, change(-95, 100))),
                (7, E::Capturing(ZONE, change(Some(TWO), None))),
            ]
        );
        let mission = mission(&report);
        assert_eq!(mission.objectives.len(), 1);
        let ObjectiveKind::CaptureZone(area) = &mission.objectives[0].kind else {
            panic!("not a capture zone");
        };
        assert_eq!((area.index, area.shapes.len()), (3, 1));
        let area = area.area().unwrap();
        assert_eq!(area.shape, AreaShape::Cylinder);
        assert_eq!(area.center, [100.0, 5.0, 200.0]);
        assert_eq!(area.half_axes().unwrap()[0], [20.0, 0.0, 0.0]);
        let at = |packet| mission.objective_at(ZONE, Moment::Packet(packet));
        assert_eq!(at(0), Err(MissionGap::NotObserved));
        let while_held = at(5).unwrap();
        assert_eq!(while_held.owner.unwrap().value, Some(ONE));
        assert_eq!(while_held.owner.unwrap().at.stream_packet_index, 4);
        assert_eq!(while_held.progress.unwrap().value, -96);
        assert_eq!(while_held.capturing.unwrap().value, Some(TWO));
        assert_eq!(while_held.integrity, None);
        let changes = mission.owner_changes().map(|(_, c)| c.value.after);
        assert_eq!(changes.collect::<Vec<_>>(), [Some(ONE), None, Some(TWO)]);
    }
}

#[test]
fn shapes_scale_their_axes_differently() {
    let corners = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [0.0, 0.0, 10.0]];
    let mut records = Vec::new();
    for shape in 0..6 {
        let corners = if shape == 4 { &corners[..] } else { &[] };
        records.push(zone(shape, 0, shape.into(), 0, None));
        records.push(area(shape.into(), shape, 8.0, [1.0, 2.0, 3.0], corners));
    }
    let report = run(FORMAT_18C37, vec![mpi(10, replicas(&records))]);
    let shapes = mission(&report).objectives.iter().map(|o| match &o.kind {
        ObjectiveKind::BombingZone(zone) => zone.area().unwrap(),
        other => panic!("{other:?}"),
    });
    let found: Vec<_> = shapes
        .map(|a| (a.shape, a.half_axes().map(|h| h[0][0]), a.corners.len()))
        .collect();
    assert_eq!(
        found,
        [
            (AreaShape::Sphere, Some(4.0), 0),
            (AreaShape::Box, Some(4.0), 0),
            (AreaShape::Cylinder, Some(8.0), 0),
            (AreaShape::Point, None, 0),
            (AreaShape::Polygon, None, 3),
            (AreaShape::Unknown(5), None, 0),
        ]
    );
}

#[test]
fn an_index_can_name_another_objective() {
    for format in FORMATS {
        let packets = vec![
            // The area after its zone, and only later.
            mpi(10, replicas(&[zone(0, 1, 3, 0, Some((-100, 0)))])), // 1
            mpi(20, replicas(&[area(3, 2, 20.0, [0.0; 3], &[])])),   // 2
            mpi(30, replicas(&[area(3, 2, 25.0, [0.0; 3], &[])])),   // 3, another one
            mpi(40, replicas(&[zone(0, 2, 4, 0, None)])),            // 4, a bombing zone
            mpi(50, mission_vars(5, 0, &[(67, &0.5f32.to_le_bytes())])), // 5
            mpi(60, replicas(&[task(format, 0, 1, b"hold")])),       // 6
            mpi(70, mission_vars(8, 0, &[(2, &[2])])),               // 7
            mpi(80, replicas(&[task(format, 0, 0, b"bomb")])),       // 8
        ];
        let report = run(format, packets);
        let mission = mission(&report);
        let ids: Vec<_> = mission.objectives.iter().map(|o| o.id).collect();
        let next = objective(ObjectiveClass::Zone, 0, 1);
        let task = |occurrence| objective(ObjectiveClass::Task, 0, occurrence);
        assert_eq!(ids, [ZONE, next, task(0), task(1)]);
        assert_eq!(ids[1].to_string(), "zone 0#1");
        let ObjectiveKind::CaptureZone(zone) = &mission.objectives[0].kind else {
            panic!("not a capture zone");
        };
        let shapes = zone.shapes.iter();
        let shapes: Vec<_> = shapes
            .map(|a| (a.at.stream_packet_index, a.value.axes[0][0]))
            .collect();
        assert_eq!(shapes, [(2, 20.0), (3, 25.0)]);
        let of = |id| {
            let events = mission.objective_events(id);
            events
                .map(|e| (e.at.stream_packet_index, e.value))
                .collect::<Vec<_>>()
        };
        assert!(of(ZONE).contains(&(3, E::AreaChanged(ZONE))));
        assert!(of(next).contains(&(5, E::Integrity(next, first(0.5)))));
        let at = |id, ms| mission.objective_at(id, Moment::Time(ms)).map(|_| ());
        assert_eq!(at(ZONE, 39), Ok(()));
        assert_eq!(at(ZONE, 40), Err(MissionGap::Replaced));
        assert_eq!(
            (at(next, 39), at(next, 40)),
            (Err(MissionGap::NotObserved), Ok(()))
        );
        // The later one starts without a value before.
        assert!(of(next).contains(&(4, E::Owner(next, first(Some(TWO))))));
        use ObjectiveStatus as S;
        assert_eq!(
            of(task(0))[1..],
            [
                (6, E::Status(task(0), first(S::Active))),
                (7, E::Status(task(0), change(S::Active, S::Completed))),
            ]
        );
        assert_eq!(of(task(1))[1..], [(8, E::Status(task(1), first(S::Reset)))]);
        assert_eq!((mission.unresolved, mission.decode_errors), (0, 0));
    }
}

#[test]
fn airfields_and_the_phases_of_the_match() {
    let ends = [[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]];
    let mut packets = vec![
        mpi(
            10,
            replicas(&[runway(2, 1, b"af", ends), runway(3, 0, b"", ends)]),
        ), // 1
        mpi(20, mission_vars(6, 2, &[(2, &[2])])), // 2
    ];
    let bit = fields(&[(4, &[0], 1)]);
    let object = (6u16 << 11 | 2).to_le_bytes().to_vec();
    packets.push(mpi(30, reflect(&[(object, bit)]))); // 3
    for (time, phase) in [(40, 5), (50, 6), (60, 7), (70, 7), (80, 1)] {
        packets.push(mpi(time, mission_vars(11, 1, &[(4, &[phase])]))); // 4..=8
    }
    packets.push(mpi(90, mission_vars(11, 4, &[(6, &1200u16.to_le_bytes())]))); // 9
    packets.push(mpi(95, support::mpi(id::FADE_TO_DEBRIEFING, &[]))); // 10
    packets.push(mpi(95, support::mpi(id::FADE_TO_DEBRIEFING, &[]))); // 11, the next client
    let report = run(FORMAT_18C2D, packets);
    let field = objective(ObjectiveClass::Airfield, 2, 0);
    let other = objective(ObjectiveClass::Airfield, 3, 0);
    use SessionState::*;
    assert_eq!(
        told(&report),
        [
            (1, E::Defined(field)),
            (1, E::Owner(field, first(Some(ONE)))),
            (1, E::Defined(other)),
            (1, E::Owner(other, first(None))),
            (2, E::Owner(field, change(Some(ONE), Some(TWO)))),
            (3, E::Active(field, first(false))),
            (4, E::Session(first(ReadyToStart))),
            (5, E::Session(change(ReadyToStart, InRespawn))),
            (6, E::Session(change(InRespawn, InFlight))),
            (8, E::Session(change(InFlight, HasLeft))),
            (9, E::TimeLeft(first(1200))),
            (10, E::Debriefing),
        ]
    );
    let kinds: Vec<_> = mission(&report)
        .objectives
        .iter()
        .map(|o| &o.kind)
        .collect();
    let place = AirfieldPlace::Runway(ends);
    let name = Some(Box::from(&b"af"[..]));
    let named = ObjectiveKind::Airfield { name, place };
    let unnamed = ObjectiveKind::Airfield { name: None, place };
    assert_eq!(kinds, [&named, &unnamed]);
}

#[test]
fn values_without_a_definition_and_bad_ones_are_counted() {
    for format in FORMATS {
        let reset = |index: u16| (5u16 << 11 | index).to_le_bytes().to_vec();
        let nan = [[f32::NAN; 3]; 2];
        let bad = [
            area(5, 2, f32::INFINITY, [0.0; 3], &[]),
            area(5, 4, 1.0, [0.0; 3], &nan),
            // A polygon without corners.
            area(5, 4, 1.0, [0.0; 3], &[]),
            runway(1, 0, b"", nan),
            // Its owner is no team. The rest is used.
            zone(0, 0xFF, 3, 0x420, Some((0, 0))),
        ];
        let packets = vec![
            state(10, 0, 1, -100, 0),                                // 1, three values
            mpi(11, mission_vars(8, 4, &[(2, &[1])])),               // 2
            mpi(12, mpi_to(&reset(0), id::CAPTURE_ZONE_RESET, &[])), // 3
            defined(20),                                             // 4
            mpi(21, mpi_to(&reset(0), id::CAPTURE_ZONE_RESET, &[])), // 5
            mpi(30, mission_vars(5, 0, &[(67, &1.0f32.to_le_bytes())])), // 6, not of its type
            mpi(31, mission_vars(5, 0, &[(2, &[0xFF])])),            // 7, no team
            mpi(32, mission_vars(15, 1, &[(7, &f32::NAN.to_le_bytes())])), // 8
            mpi(33, support::mpi(id::REPLICAS, &[0, 1, 0, 99, 1, 2, 3])), // 9, unknown class
            mpi(34, support::mpi(id::REPLICAS, &[0, 1, 0, 2, 1])),   // 10, cut off
            tickets(40, 1, 5),                                       // 11
            mpi(41, replicas(&bad)),                                 // 12, five errors
        ];
        let report = run(format, packets);
        let mission = mission(&report);
        // The parser knows the reset only in one format.
        let resets = usize::from(format == FORMAT_18C2D);
        assert_eq!(mission.unresolved, 4 + resets as u64);
        assert_eq!(mission.decode_errors, 10);
        let events = told(&report);
        assert_eq!(events.last(), Some(&(11, E::Tickets(ONE, first(5)))));
        let reset = |e: &&(u64, E)| **e == (5, E::ZoneReset(ZONE));
        assert_eq!(events.iter().filter(reset).count(), resets);
        assert_eq!(mission.ended, None);
    }
}

#[test]
fn a_missing_part_ends_what_is_known() {
    for format in FORMATS {
        for (recorder, number) in [(SERVER_PLAYER_NO, 3), (5, 2)] {
            let begin = vec![
                defined(10),
                tickets(20, 1, 900),
                state(30, 0, 1, -100, 0),
                (PacketType::ReplayHeaderInfo, Some(40), class_sync()),
                next(number),
            ];
            // The first values can be old changes.
            let second = vec![
                state(100, 0, 2, 100, 0),
                tickets(110, 1, 400),
                defined(120),
                end(200),
            ];
            let parts = [
                part(format, 0, recorder, begin),
                part(format, number, recorder, second),
            ];
            let report = reconstruct(&open(&parts), options()).unwrap();
            assert_eq!(report.part_gaps.len(), 1);
            let after = report.part_gaps[0].next.unwrap().stream_packet_index;
            let mission = mission(&report);
            assert_eq!(mission.unresolved, 3);
            let again = objective(ObjectiveClass::Zone, 0, 1);
            let at = |id, ms| mission.objective_at(id, Moment::Time(ms));
            assert_eq!(at(ZONE, 40).unwrap().owner.unwrap().value, Some(ONE));
            // Between the parts, and after them but before the next value.
            assert_eq!(at(ZONE, 41), Err(MissionGap::MissingPart));
            assert_eq!(at(ZONE, 99), Err(MissionGap::MissingPart));
            assert_eq!(at(ZONE, 100), Err(MissionGap::MissingPart));
            assert_eq!(at(ZONE, 110), Err(MissionGap::MissingPart));
            assert_eq!(at(again, 119), Err(MissionGap::NotObserved));
            assert_eq!(at(again, 120).unwrap().owner.unwrap().value, None);
            let team = |at| Ok(mission.team_at(ONE, at)?.tickets.map(|t| t.value));
            assert_eq!(team(Moment::Packet(after - 1)), Ok(Some(900)));
            assert_eq!(team(Moment::Packet(after)), Err(MissionGap::NotObserved));
            assert_eq!(team(Moment::Time(40)), Ok(Some(900)));
            assert_eq!(team(Moment::Time(41)), Err(MissionGap::MissingPart));
            assert_eq!(team(Moment::Time(109)), Err(MissionGap::NotObserved));
            assert_eq!(team(Moment::Time(110)), Ok(Some(400)));
            let steps = mission.events.iter().filter_map(|e| match e.value {
                E::Tickets(_, c) => Some(c),
                _ => None,
            });
            let steps: Vec<_> = steps.collect();
            assert_eq!(steps, [first(900), first(400)]);
        }
    }
}

#[test]
fn a_time_on_both_sides_of_a_missing_part_is_open() {
    let missing = Err(MissionGap::MissingPart);
    let [early, late, first, last] = [900, 700, 400, 300].map(Ok);
    // The next part, its clock, and the tickets at 99, 100, 103 and 110 ms.
    let cases = [
        (1, 100, [early, first, first, last]),
        (3, 100, [early, missing, first, last]),
        (3, 90, [missing, missing, first, last]),
        (3, 105, [early, late, missing, last]),
    ];
    for (format, (to, clock, states)) in FORMATS.into_iter().flat_map(|f| cases.map(|c| (f, c))) {
        let owner = |tickets| if tickets == 900 { 1 } else { 2 };
        let before = vec![
            defined(10),
            state(50, 0, owner(900), 0, 0),
            tickets(50, 1, 900),
            state(100, 0, owner(700), 0, 0),
            tickets(100, 1, 800),
            tickets(100, 1, 700),
            next(to),
        ];
        let after = vec![
            defined(clock),
            state(clock, 0, owner(400), 0, 0),
            tickets(clock, 1, 400),
            tickets(110, 1, 300),
            end(200),
        ];
        let parts = [(0, before), (to, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = reconstruct(&open(&parts), options()).unwrap();
        let mission = mission(&report);
        let at = |at| Ok(mission.team_at(ONE, at)?.tickets.unwrap().value);
        let times = [99, 100, 103, 110].map(Moment::Time);
        assert_eq!(times.map(at), states, "part {to} at {clock} ms");
        // The zone of the first part is another one after the gap.
        for (time, tickets) in times.into_iter().zip(states) {
            let is_after = to == 3 && matches!(tickets, Ok(400 | 300));
            let zone = objective(ObjectiveClass::Zone, 0, u32::from(is_after));
            let found = mission.objective_at(zone, time);
            let found = found.map(|zone| zone.owner.unwrap().value.unwrap().0);
            assert_eq!(found, tickets.map(owner));
        }
        if let [gap] = report.part_gaps[..] {
            let next = gap.next.unwrap().stream_packet_index;
            assert_eq!(at(Moment::Packet(next - 1)), late);
            assert_eq!(at(Moment::Packet(next + 2)), first);
        }

        // The clock goes back after the gap.
        let before = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![tickets(50, 1, 900), next(3)],
        );
        let after = vec![mpi(200, vec![0; 4]), mpi(40, vec![0; 4]), end(300)];
        let after = part(format, 3, SERVER_PLAYER_NO, after);
        let report = reconstruct(&open(&[before, after]), options()).unwrap();
        let team = |ms| {
            report
                .mission
                .as_ref()
                .unwrap()
                .team_at(ONE, Moment::Time(ms))
        };
        assert_eq!(team(50).unwrap_err(), MissionGap::MissingPart);
    }
}

#[test]
fn a_seek_entry_starts_with_the_snapshot() {
    let format = FORMAT_18C37;
    let server = |number, packets| part(format, number, SERVER_PLAYER_NO, packets);
    let parts = [
        server(0, vec![defined(10), tickets(20, 1, 900), next(1)]),
        server(1, vec![state(90, 0, 1, -100, 0), next(3)]),
        server(2, vec![defined(100), tickets(100, 1, 700), next(3)]),
        server(3, vec![tickets(110, 1, 690), end(200)]),
    ];
    let recording = open(&parts);
    let report = wrpl_reconstruct::reconstruct_from_seek(&recording, 2, options()).unwrap();
    let mission = mission(&report);
    let found: Vec<_> = mission.tickets(ONE).map(|t| t.value).collect();
    assert_eq!(found, [700, 690]);
    assert_eq!(mission.objectives.len(), 1);
}

#[test]
fn the_limit_ends_the_list() {
    let packets = || vec![defined(10), tickets(20, 1, 900), tickets(30, 1, 800)];
    // Events, the objective, the area and the zone's share in it.
    let needed = 5 + 1 + 1 + 1 + 2;
    for limit in 1..=needed {
        let options = Options {
            max_mission_events: limit,
            ..options()
        };
        let report = run_as(FORMAT_18C2D, SERVER_PLAYER_NO, packets(), options);
        let mission = mission(&report);
        let whole = limit == needed;
        assert_eq!(mission.ended.is_none(), whole);
        assert_eq!(mission.omitted == 0, whole);
        let shapes = mission.objectives.iter().map(|o| match &o.kind {
            ObjectiveKind::CaptureZone(zone) => zone.shapes.len(),
            _ => 0,
        });
        let retained = mission.events.len() + mission.objectives.len() + shapes.sum::<usize>();
        assert!(retained <= limit);
        let late = mission.team_at(ONE, Moment::Time(30));
        assert_eq!(late.is_ok(), whole);
        if let Some(ended) = mission.ended {
            assert_eq!(late, Err(MissionGap::Ended));
            let before = Moment::Packet(ended.stream_packet_index - 1);
            assert_ne!(mission.team_at(ONE, before), Err(MissionGap::Ended));
        }
    }
}

#[test]
fn a_clock_that_goes_back_has_a_state_by_packet() {
    let packets = vec![
        tickets(500, 1, 900),
        tickets(400, 1, 800),
        tickets(600, 1, 700),
    ];
    let report = run(FORMAT_18C37, packets);
    let of = |at| {
        let state = mission(&report).team_at(ONE, at)?;
        Ok(state.tickets.unwrap().value)
    };
    assert_eq!(of(Moment::Packet(1)), Ok(900));
    assert_eq!(of(Moment::Packet(2)), Ok(800));
    // From 400 ms up to 500 ms, there could be no tickets yet or 900 or 800.
    let open = Err(MissionGap::Untimed);
    let by_time = [399, 400, 499, 500, 600].map(|ms| of(Moment::Time(ms)));
    let unseen = Err(MissionGap::NotObserved);
    assert_eq!(by_time, [unseen, open, open, Ok(800), Ok(700)]);
}

#[test]
fn a_time_names_one_state_of_all_values() {
    let zones = |time, value: u16| {
        let vars = mission_vars(15, 1, &[(2, &value.to_le_bytes())]);
        mpi(time, vars)
    };
    let of = |report: &Report, ms| {
        let state = mission(report).team_at(ONE, Moment::Time(ms))?;
        Ok((
            state.tickets.map(|t| t.value),
            state.zone_score.map(|z| z.value),
        ))
    };
    let untimed = Err(MissionGap::Untimed);
    // The packet at 400 comes after the one at 500.
    let packets = vec![
        tickets(300, 1, 1000),
        tickets(500, 1, 900),
        zones(400, 2),
        tickets(600, 1, 700),
    ];
    let report = run(FORMAT_18C37, packets);
    assert_eq!(of(&report, 399), Ok((Some(1000), None)));
    assert_eq!(of(&report, 450), untimed);
    assert_eq!(of(&report, 500), Ok((Some(900), Some(2))));
    assert_eq!(of(&report, 600), Ok((Some(700), Some(2))));
    // A packet of another kind can be the one that goes back.
    let other = mpi(400, vec![0; 4]);
    let report = run(FORMAT_18C37, vec![tickets(500, 1, 900), other]);
    assert_eq!(of(&report, 400), untimed);
    assert_eq!(of(&report, 500), Ok((Some(900), None)));
    // A change without a clock is known from the next clock on, and only leaves its own
    // subject open before.
    let (kind, _, data) = tickets(0, 1, 800);
    let parts = [
        part(
            FORMAT_18C37,
            0,
            SERVER_PLAYER_NO,
            vec![
                (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
                tickets(10, 1, 900),
                next(1),
            ],
        ),
        part(
            FORMAT_18C37,
            1,
            SERVER_PLAYER_NO,
            vec![(kind, None, data), tickets(100, 1, 800), end(200)],
        ),
    ];
    let report = reconstruct(&open(&parts), options()).unwrap();
    assert_eq!(of(&report, 99), untimed);
    assert_eq!(of(&report, 100), Ok((Some(800), None)));
    let other = mission(&report).team_at(TWO, Moment::Time(99));
    assert_eq!(other, Err(MissionGap::NotObserved));
}

#[test]
fn a_list_that_ends_without_a_clock_leaves_the_times_before_it_open() {
    for format in FORMATS {
        let (kind, _, data) = tickets(0, 1, 800);
        let head = (PacketType::ReplayHeaderInfo, Some(0), class_sync());
        let parts = [
            (0, vec![head, tickets(10, 1, 900), next(1)]),
            (1, vec![(kind, None, data), tickets(100, 1, 700), end(200)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let options = Options {
            max_mission_events: 1,
            ..options()
        };
        let report = reconstruct(&open(&parts), options).unwrap();
        // The event that did not fit can be of any subject.
        for team in [ONE, TWO] {
            let of = |at| mission(&report).team_at(team, at).map(|_| ());
            assert_eq!(of(Moment::Time(9)), Err(MissionGap::NotObserved));
            assert_eq!(of(Moment::Time(99)), Err(MissionGap::Untimed));
            assert_eq!(of(Moment::Time(100)), Err(MissionGap::Ended));
        }
    }
}

#[test]
fn a_value_without_a_clock_leaves_only_the_times_around_it_open() {
    for format in FORMATS {
        let (kind, _, data) = tickets(0, 1, 800);
        let head = (PacketType::ReplayHeaderInfo, Some(0), class_sync());
        let other = |time| mpi(time, vec![0; 4]);
        let parts = [
            (
                0,
                vec![head, tickets(10, 1, 900), other(15), other(5000), next(1)],
            ),
            (1, vec![(kind, None, data), other(5010), end(6000)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = reconstruct(&open(&parts), options()).unwrap();
        let of = |ms| {
            let state = mission(&report).team_at(ONE, Moment::Time(ms))?;
            Ok(state.tickets.unwrap().value)
        };
        let found = [12, 4999, 5000, 5009, 5010, 6000].map(of);
        let untimed = Err(MissionGap::Untimed);
        assert_eq!(
            found,
            [Ok(900), Ok(900), untimed, untimed, Ok(800), Ok(800)]
        );
    }
}

#[test]
fn an_objective_that_can_be_replaced_already_has_no_state() {
    for format in FORMATS {
        let head = (PacketType::ReplayHeaderInfo, Some(0), class_sync());
        let capture = mpi(10, replicas(&[zone(0, 1, 1, 0, Some((0, 0)))]));
        let reset = &(5u16 << 11).to_le_bytes();
        let reset = mpi_to(reset, id::CAPTURE_ZONE_RESET, &[]);
        let bombing = replicas(&[zone(0, 2, 1, 0, None)]);
        // A reset without a clock changes no value. Another zone at the index does.
        for (data, at_50, at_100) in [
            (reset, Ok(()), Ok(())),
            (bombing, Err(MissionGap::Untimed), Err(MissionGap::Replaced)),
        ] {
            let parts = [
                (0, vec![head.clone(), capture.clone(), next(1)]),
                (1, vec![(PacketType::Mpi, None, data), end(100)]),
            ];
            let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
            let report = reconstruct(&open(&parts), options()).unwrap();
            let of = |ms| mission(&report).objective_at(ZONE, Moment::Time(ms));
            assert_eq!([50, 100].map(|ms| of(ms).map(|_| ())), [at_50, at_100]);
        }
    }
}

#[test]
fn only_recorded_credits_make_a_capturer() {
    for format in FORMATS {
        let object = |slot, captures| {
            let mut stat = [0; 24];
            stat[CAPTURE_ZONE] = captures;
            let mut vars = PlayerVars::new(slot);
            vars.stat = Some(stat);
            vars.object()
        };
        let owner = |index: u16, owner: u8| {
            let recipient = (5u16 << 11 | index).to_le_bytes().to_vec();
            (recipient, fields(&[(2, &[owner], 8)]))
        };
        let zones: Vec<_> = (0..3).map(|i| zone(i, 0, 3, 0, Some((0, 0)))).collect();
        let mut packets = vec![mpi(10, replicas(&zones))]; // 1
        for (slot, team) in [(3, 1), (4, 1), (5, 2), (6, 1)] {
            packets.push(player(20, slot, Some(team), Some(0))); // 2..=5
        }
        packets.extend([
            // Two players of the team, one of the other and one without a credit.
            mpi(
                30,
                reflect(&[owner(0, 1), object(3, 1), object(4, 1), object(5, 1)]),
            ), // 6
            // Lost, not captured.
            mpi(40, reflect(&[owner(0, 0), object(3, 2)])), // 7
            // Two at once.
            mpi(
                50,
                reflect(&[owner(0, 2), owner(1, 1), owner(2, 1), object(4, 2)]),
            ), // 8
        ]);
        let report = run(format, packets);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let captures = players.captures().unwrap();
        // Many captures in one packet share their credits.
        let [.., a, b] = &captures[..] else {
            panic!("{captures:?}");
        };
        assert!(std::sync::Arc::ptr_eq(&a.credited, &b.credited));
        let found: Vec<_> = captures
            .iter()
            .map(|c| {
                let slots: Vec<_> = c.credited.iter().map(|id| id.slot.0).collect();
                let packet = c.at.stream_packet_index;
                assert!(!c.incomplete);
                (packet, c.zone.index, c.team, slots, c.ambiguous)
            })
            .collect();
        assert_eq!(
            found,
            [
                (6, 0, ONE, vec![3, 4], false),
                (8, 0, TWO, vec![], false),
                (8, 1, ONE, vec![4], true),
                (8, 2, ONE, vec![4], true),
            ]
        );
    }
}

/// A client recording of slot 3 in team 1.
fn ended(
    status: Option<&str>,
    team_1: u16,
    team_2: u16,
    winners: &[i32],
) -> (Report, Option<wrpl_reconstruct::stats::FinalResults>) {
    let mut packets = vec![
        (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
        player(10, 3, Some(1), None),
        player(10, 4, Some(2), None),
        tickets(20, 1, 900),
        tickets(20, 2, 900),
        tickets(30, 1, team_1),
        tickets(30, 2, team_2),
    ];
    for &slot in winners {
        packets.push(mpi(40, award(slot, WIN_AWARD, 1, 0, 0)));
    }
    packets.push(mpi(50, support::mpi(id::FADE_TO_DEBRIEFING, &[])));
    packets.push(end(60));
    let part = part(FORMAT_18C37, 0, 3, packets);
    let part = with_results(part, &results_with_status(status, &[]));
    let parts = [part];
    let recording = open(&parts);
    let report = reconstruct(&recording, options()).unwrap();
    let results = report.final_results(&recording).unwrap();
    (report, results)
}

#[test]
fn only_recorded_statements_name_a_winner() {
    let none = Err(OutcomeGap::NotRecorded);
    let conflict = Err(OutcomeGap::Conflict);
    for (status, tickets, winners, without, winner) in [
        (Some("success"), (900, 0), &[3][..], &[TWO][..], Ok(ONE)),
        (Some("success"), (900, 0), &[], &[TWO], Ok(ONE)),
        (Some("fail"), (0, 900), &[4], &[ONE], Ok(TWO)),
        (None, (0, 900), &[4], &[ONE], Ok(TWO)),
        // Both teams can fail, and tickets alone are no result.
        (Some("fail"), (0, 900), &[], &[ONE], none),
        (Some("fail"), (0, 0), &[], &[ONE, TWO], none),
        (None, (0, 900), &[], &[ONE], none),
        (None, (850, 800), &[], &[], none),
        (Some("fail"), (0, 900), &[3], &[ONE], conflict),
        (Some("success"), (900, 0), &[4], &[TWO], conflict),
        (None, (900, 0), &[3, 4], &[TWO], conflict),
        // Two awards of one player.
        (None, (900, 0), &[3, 3], &[TWO], Ok(ONE)),
    ] {
        let (report, results) = ended(status, tickets.0, tickets.1, winners);
        let combat = report.combat();
        let outcome = combat.players().unwrap().outcome(results.as_ref());
        let teams: Vec<_> = outcome.without_tickets.iter().map(|t| t.0).collect();
        assert_eq!(teams, without);
        assert_eq!(outcome.winner(), winner);
        assert!(outcome.win_awards.values().all(|&players| players == 1));
        assert!(outcome.debriefing.is_some());
        let expected = status.map(|status| match status {
            "success" => ResultStatus::Success,
            _ => ResultStatus::Fail,
        });
        assert_eq!(outcome.recorder.map(|r| r.1), expected);
    }
}

#[test]
fn the_header_names_the_mission() {
    let packets = vec![
        (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
        end(10),
    ];
    let mut part = part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets);
    part[8..14].copy_from_slice(b"levels");
    part[396..401].copy_from_slice(b"level");
    part[688] = 1;
    part[912..916].copy_from_slice(&25u32.to_le_bytes());
    part[916..920].copy_from_slice(&16000u32.to_le_bytes());
    part[968..976].copy_from_slice(b"base_dom");
    let report = reconstruct(&open(&[part]), options()).unwrap();
    let setup = &mission(&report).setup;
    assert_eq!(
        (&*setup.level, &*setup.name),
        (&b"levels"[..], &b"level"[..])
    );
    assert_eq!(&*setup.chapter, b"base_dom");
    assert_eq!(setup.difficulty, Some(1));
    assert_eq!((setup.time_limit_minutes, setup.score_limit), (25, 16000));
}

/// Player 3 of team 1 with its number of captures.
fn scorer(captures: i32) -> (Vec<u8>, Bits) {
    let mut stat = [0; 24];
    stat[CAPTURE_ZONE] = captures;
    let mut vars = PlayerVars::new(3);
    (vars.team, vars.stat) = (Some(1), Some(stat));
    vars.object()
}
fn owned(owner: u8) -> (Vec<u8>, Bits) {
    let zone = (5u16 << 11).to_le_bytes().to_vec();
    (zone, fields(&[(2, &[owner], 8)]))
}

#[test]
fn missing_records_never_make_or_hide_a_credit_silently() {
    let format = FORMAT_18C37;
    // The counter can have risen in the missing part.
    let header = || (PacketType::ReplayHeaderInfo, Some(0), class_sync());
    let first = vec![
        header(),
        player(5, 3, Some(1), None),
        mpi(10, reflect(&[scorer(0)])),
        next(3),
    ];
    let second = vec![
        defined(1010),
        mpi(1020, reflect(&[owned(1), scorer(1)])),
        mpi(1030, reflect(&[owned(0)])),
        // Another account can have the slot until one is recorded again.
        mpi(1040, reflect(&[owned(1), scorer(2)])),
        player(1050, 3, Some(1), None),
        mpi(1060, reflect(&[owned(0)])),
        // The first value since the account is known again.
        mpi(1070, reflect(&[owned(1), scorer(3)])),
        mpi(1080, reflect(&[owned(0)])),
        mpi(1090, reflect(&[owned(1), scorer(4)])),
        end(2000),
    ];
    let parts = [
        part(format, 0, SERVER_PLAYER_NO, first),
        part(format, 3, SERVER_PLAYER_NO, second),
    ];
    let told = |report: &Report| {
        let combat = report.combat();
        let captures = combat.players().unwrap().captures().unwrap();
        let told = captures.iter().map(|c| (c.credited.len(), c.incomplete));
        told.collect::<Vec<_>>()
    };
    let report = reconstruct(&open(&parts), options()).unwrap();
    let unknown = (0, true);
    assert_eq!(told(&report), [unknown, unknown, unknown, (1, false)]);

    // A slot that was not recorded again leaves every later capture open.
    let mut parts = parts;
    let first = vec![
        header(),
        player(5, 3, Some(1), Some(0)),
        player(6, 4, Some(2), Some(0)),
        next(3),
    ];
    let second = vec![
        defined(1010),
        player(1020, 3, Some(1), Some(0)),
        mpi(1030, reflect(&[owned(1), scorer(1)])),
        mpi(1040, reflect(&[owned(0)])),
        mpi(1050, reflect(&[owned(1), scorer(2)])),
        end(2000),
    ];
    parts[0] = part(format, 0, SERVER_PLAYER_NO, first);
    parts[1] = part(format, 3, SERVER_PLAYER_NO, second);
    let report = reconstruct(&open(&parts), options()).unwrap();
    assert_eq!(told(&report), [unknown, (1, true)]);
    // A player whose team was never recorded.
    let packets = vec![
        defined(5),
        player(10, 3, None, Some(0)),
        mpi(
            20,
            reflect(&[owned(1), {
                let mut vars = PlayerVars::new(3);
                let mut stat = [0; 24];
                stat[CAPTURE_ZONE] = 1;
                vars.stat = Some(stat);
                vars.object()
            }]),
        ),
    ];
    assert_eq!(told(&run(format, packets)), [(0, true)]);

    let packets = || {
        vec![
            defined(5),
            mpi(10, reflect(&[scorer(0)])),
            mpi(20, reflect(&[owned(1), scorer(1)])),
        ]
    };
    assert_eq!(told(&run(format, packets())), [(1, false)]);
    let short = Options {
        max_timeline_events: 1,
        ..options()
    };
    let mut packets = packets();
    packets.insert(1, mpi(6, award(3, b"x", 1, 0, 0)));
    packets.insert(2, mpi(7, award(3, b"y", 1, 0, 0)));
    let report = run_as(format, SERVER_PLAYER_NO, packets, short);
    assert_eq!(told(&report), [(0, true)]);
}

#[test]
fn shared_areas_count_for_each_zone() {
    // One polygon and many definitions that take over index 0 with it.
    let corners = vec![[1.0; 3]; 400];
    let mut packets = vec![mpi(5, replicas(&[area(3, 4, 1.0, [0.0; 3], &corners)]))];
    let zones: Vec<_> = (0..600).map(|i| zone(0, 0, 3 + i % 2, 0, None)).collect();
    packets.extend(zones.chunks(100).map(|c| mpi(10, replicas(c))));
    let report = run(FORMAT_18C2D, packets);
    let mission = mission(&report);
    // 401 for the area leave 599 for the rest.
    assert!(mission.ended.is_some());
    let mut shapes = mission
        .objectives
        .iter()
        .filter_map(|o| o.kind.zone_area()?.shapes.first());
    let first = shapes.next().unwrap();
    assert_eq!(first.value.corners.len(), 400);
    assert!(shapes.all(|a| std::sync::Arc::ptr_eq(&a.value, &first.value)));
}

#[test]
fn a_limited_timeline_reports_the_same_with_the_mission() {
    let packets = || {
        vec![
            mpi(6, award(3, b"x", 1, 0, 0)),
            mpi(7, award(3, b"y", 1, 0, 0)),
            tickets(20, 1, 5),
            tickets(30, 1, 4),
        ]
    };
    let unassigned = |max_mission_events| {
        let options = Options {
            max_timeline_events: 1,
            max_mission_events,
            ..Options::default()
        };
        let report = run_as(FORMAT_18C37, SERVER_PLAYER_NO, packets(), options);
        report.combat().players().unwrap().unassigned
    };
    assert_eq!(unassigned(0), unassigned(1000));
}

#[test]
fn the_match_has_a_phase_and_a_time() {
    let left = |time, left: u16| mpi(time, mission_vars(11, 4, &[(6, &left.to_le_bytes())]));
    let phase = |time, phase| mpi(time, mission_vars(11, 1, &[(4, &[phase])]));
    let packets = vec![phase(10, 6), left(20, 600), phase(30, 7), left(40, 595)];
    let report = run(FORMAT_18C2D, packets);
    let of = |ms| {
        let state = mission(&report).match_at(Moment::Time(ms))?;
        Ok((
            state.phase.map(|p| p.value),
            state.time_left.map(|t| t.value),
        ))
    };
    assert_eq!(of(9), Err(MissionGap::NotObserved));
    assert_eq!(of(10), Ok((Some(SessionState::InRespawn), None)));
    assert_eq!(of(39), Ok((Some(SessionState::InFlight), Some(600))));
}

#[test]
fn an_award_names_no_team_until_the_account_is_recorded_again() {
    let named = |time, account, team| {
        let mut vars = PlayerVars::new(3);
        (vars.account, vars.team) = (Some(account), Some(team));
        mpi(time, players(&[vars]))
    };
    let win = |time| mpi(time, award(3, WIN_AWARD, 1, 0, 0));
    let header = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let first = vec![header(0), named(10, 1001, 1), next(3)];
    for (second, winner) in [
        (
            vec![win(1010), named(1020, 1002, 2)],
            Err(OutcomeGap::NotRecorded),
        ),
        (vec![named(1010, 1002, 2), win(1020)], Ok(TWO)),
    ] {
        let mut after = vec![header(1000)];
        after.extend(second);
        after.push(end(2000));
        let parts = [
            part(FORMAT_18C37, 0, SERVER_PLAYER_NO, first.clone()),
            part(FORMAT_18C37, 3, SERVER_PLAYER_NO, after),
        ];
        let report = reconstruct(&open(&parts), options()).unwrap();
        let combat = report.combat();
        assert_eq!(combat.players().unwrap().outcome(None).winner(), winner);
    }
}
