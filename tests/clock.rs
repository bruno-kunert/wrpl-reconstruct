//! Every lookup by time against a model that knows only the clocks of the packets.
//!
//! The model tries every cut of the packets in two. A time can be at a cut if no clock
//! before it is later and none after it is up to the time. Without such a cut, no
//! lookup may give a value. With several, which only packets without a clock allow,
//! a value has to be the same at all of them.

use std::collections::{BTreeMap, BTreeSet};

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::mission::Team;
use wrpl_reconstruct::players::Players;
use wrpl_reconstruct::stats::Stat;
use wrpl_reconstruct::{
    CutoffStatus, Moment, Options, PlayerSlot, Report, reconstruct, reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(20 << 10);
const B: EntityId = EntityId(21 << 10);

type Parts = Vec<(u16, Vec<Packet>)>;

fn everything() -> Options {
    Options {
        max_track_points: 100_000,
        max_world_changes: 100_000,
        max_timeline_events: 100_000,
        max_weapon_observations: 100_000,
        max_vehicle_states: 100_000,
        max_mission_events: 100_000,
        ..Options::default()
    }
}

fn tickets(value: u16) -> Vec<u8> {
    mission_vars(15, 1, &[(3, &value.to_le_bytes())])
}

fn creation(vehicle: EntityId, define: bool) -> Vec<u8> {
    let index = if vehicle == A { 7 } else { 8 };
    create(vehicle, define, index, 3, 3)
}

/// The packets of a part. Only the first creation of a recording defines the template.
fn defined(packets: &[Packet], is_defined: &mut bool) -> Vec<Packet> {
    let mut packets = packets.to_vec();
    for (_, _, data) in &mut packets {
        let vehicle = [A, B].into_iter().find(|&v| *data == creation(v, false));
        if let Some(vehicle) = vehicle.filter(|_| !*is_defined) {
            *data = creation(vehicle, true);
            *is_defined = true;
        }
    }
    packets
}

/// One of the changes that the lookups ask for. `value` is new in each packet.
fn change(format: u32, kind: usize, value: u16) -> (PacketType, Vec<u8>) {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    let vars = |change: &dyn Fn(&mut PlayerVars)| {
        let mut vars = PlayerVars::new(3);
        change(&mut vars);
        players(&[vars])
    };
    let vehicle = if value.is_multiple_of(3) { B } else { A };
    match kind {
        0 | 1 => (Mpi, tickets(value)),
        2 | 3 => (
            Mpi,
            vars(&|v| v.kills_deaths = Some((value as i16, 0))), //
        ),
        4 => (
            Mpi,
            vars(&|v| v.account = Some(1000 + i64::from(value % 2))),
        ),
        5 => (Mpi, vars(&|v| v.owned = Some(vehicle))),
        6 => (Mpi, vars(&|v| v.flags = Some(value.into()))),
        7 => (Ecs, creation(A, false)),
        8 => (Ecs, creation(B, false)),
        9 => (Ecs, destroy(vehicle)),
        10 => (Mpi, status(vehicle, value % 4)),
        11 => (AircraftSmall, aircraft_at(format, 7, [value.into(); 3])),
        12 => (
            Mpi,
            ground_loads(format, value, &[Some((0, [0.0; 2], &[value]))]),
        ),
        13 => {
            let slots = [Some(([value as i16, 0], [0, 0]))];
            let state = ground_state([0; 3], &slots, &[]);
            (
                Mpi,
                ground_slots(format, id::GROUND_SYNC, value, 0, 1, &state),
            )
        }
        14 => (Mpi, view(vehicle, [value.into(), 0.0, 0.0])),
        15 => (Mpi, crew(vehicle, value as u8, &[(0, false, -1.0)])),
        16 => (Mpi, mission_vars(11, 1, &[(4, &[value as u8 % 4 + 4])])),
        17 => {
            let owner = value as u8 % 3;
            (Mpi, replicas(&[zone(0, owner, 1, 0, Some((0, 0)))]))
        }
        _ => (Mpi, vec![0; 4]),
    }
}

/// What the packets say about their clock. Nothing here comes from the report.
struct Model {
    /// The clocks of the visited packets, in order.
    clocks: Vec<Option<u32>>,
    /// The first packets after missing parts.
    gaps: Vec<usize>,
    entered: Option<u32>,
    is_complete: bool,
    /// Every value of team 1 with its packet.
    tickets: Vec<(usize, u16)>,
}

impl Model {
    fn new(parts: &Parts, entry: Option<u16>) -> Self {
        let mut number = entry.unwrap_or(0);
        let (mut clocks, mut gaps, mut entered) = (Vec::new(), Vec::new(), None);
        let mut values = Vec::new();
        let is_complete = loop {
            let Some((_, packets)) = parts.iter().find(|p| p.0 == number) else {
                break false;
            };
            // Inside a part, a packet without a clock has that of the one before.
            let mut last = None;
            for (_, clock, data) in packets {
                if let Some(value) = (0..=100).find(|&v| *data == tickets(v)) {
                    values.push((clocks.len(), value));
                }
                last = clock.or(last);
                clocks.push(last);
            }
            if entry == Some(number) {
                entered = packets.iter().find_map(|packet| packet.1);
            }
            let (kind, _, data) = packets.last().unwrap();
            match kind {
                PacketType::EndMarker => break true,
                PacketType::NextSegment => {}
                _ => break false,
            }
            let to = u16::from_le_bytes([data[0], data[1]]);
            let successor = match number {
                0 => 1,
                n if n % 2 == 1 => n + 2,
                n => n + 1,
            };
            if to != successor {
                gaps.push(clocks.len());
            }
            number = to;
        };
        Self {
            clocks,
            gaps,
            entered,
            is_complete,
            tickets: values,
        }
    }

    fn known(&self, packets: std::ops::Range<usize>) -> impl DoubleEndedIterator<Item = u32> {
        self.clocks[packets].iter().copied().flatten()
    }

    /// Every number of packets that can have been recorded at a time.
    fn cuts(&self, time: u32) -> Result<Vec<usize>, CutoffStatus> {
        let all = self.clocks.len();
        if self.entered.is_some_and(|entered| time < entered) {
            return Err(CutoffStatus::BeforeEntry);
        }
        match self.known(0..all).max() {
            None => return Err(CutoffStatus::NoReplayTime),
            Some(highest) if highest < time => return Err(CutoffStatus::BeyondObservedTime),
            Some(_) => {}
        }
        let (mut from, mut until) = (0, all);
        for &gap in &self.gaps {
            let last = self.known(0..gap).next_back();
            let is_before =
                last.is_some_and(|last| time <= last) && self.known(gap..all).all(|c| time < c);
            let is_after =
                self.known(0..gap).all(|c| c < time) && self.known(gap..all).any(|c| c <= time);
            match (is_before, is_after) {
                (true, false) => until = until.min(gap),
                (false, true) => from = from.max(gap),
                _ => return Err(CutoffStatus::MissingPart),
            }
        }
        let is_cut = |&cut: &usize| {
            self.known(0..cut).all(|c| c <= time) && self.known(cut..all).all(|c| time < c)
        };
        let cuts: Vec<_> = (from..=until).filter(is_cut).collect();
        match cuts.last() {
            None => Err(CutoffStatus::ClockRegression),
            Some(&last) if last == all && !self.is_complete && until == all => {
                Err(CutoffStatus::IncompleteTail)
            }
            Some(_) => Ok(cuts),
        }
    }

    /// The tickets after some packets, by the packets alone.
    fn tickets(&self, packets: usize) -> Option<u16> {
        let since = self.gaps.iter().rfind(|&&gap| gap < packets);
        let since = since.map_or(0, |&gap| gap);
        let known = self.tickets.iter().rev();
        let mut known = known.filter(|(packet, _)| (since..packets).contains(packet));
        known.next().map(|&(_, value)| value)
    }
}

/// Every lookup by moment, apart from the world: `Ok` with a value or `Err` with a reason.
fn lookups(report: &Report, players: &Players<'_>, at: Moment) -> BTreeMap<String, String> {
    let mut all = BTreeMap::new();
    let mut add = |name: String, value: String| {
        all.insert(name, value);
    };
    add(
        "holder".into(),
        format!("{:?}", players.at(PlayerSlot(3), at).map(|p| p.id)),
    );
    for player in players.list() {
        let id = player.id;
        let own = player.vehicle_at(at);
        let own = own.map(|v| v.map(|v| (v.episode, v.from)));
        add(format!("vehicle of {id}"), format!("{own:?}"));
        for (name, value) in [
            (
                "kills",
                format!("{:?}", player.statistic_at(Stat::Kills, at)),
            ),
            ("bot", format!("{:?}", player.bot_flag_at(at))),
            ("aim", format!("{:?}", player.view_at(at))),
        ] {
            add(format!("{name} of {id}"), value);
        }
    }
    for v in &report.vehicles {
        let view = report.view_at(v.episode, at);
        add(format!("view of {}", v.episode), format!("{view:?}"));
    }
    for v in report.weapons.iter().flat_map(|w| &w.vehicles) {
        let turrets = v.at(at).map(|s| (s.at, v.turrets(&s.value)));
        let turrets = turrets.ok_or("no turrets");
        add(format!("turrets of {}", v.episode), format!("{turrets:?}"));
    }
    for v in report.vehicle_states.iter().flat_map(|s| &s.vehicles) {
        for w in &v.weapons {
            let load = v.load_at(w.weapon, at).map(|s| (s.first, &s.value));
            add(format!("load of {}", v.episode), format!("{load:?}"));
        }
        let crew = v.crew_at(at).map(|s| (s.first, &s.value));
        add(format!("crew of {}", v.episode), format!("{crew:?}"));
    }
    let mission = report.mission.as_ref().unwrap();
    add("match".into(), format!("{:?}", mission.match_at(at)));
    for team in Team::BOTH {
        add(
            format!("{team:?}"),
            format!("{:?}", mission.team_at(team, at)),
        );
    }
    for o in &mission.objectives {
        let state = mission.objective_at(o.id, at);
        add(format!("objective {}", o.id), format!("{state:?}"));
    }
    all
}

/// How often each kind of time was checked.
type Seen = BTreeMap<String, u64>;

fn check(parts: &Parts, format: u32, entry: Option<u16>, options: &Options, seen: &mut Seen) {
    let model = Model::new(parts, entry);
    let end = model
        .clocks
        .iter()
        .flatten()
        .max()
        .map_or(0, |last| last + 2);
    // All times that differ, and some more.
    let near = |t: &u32| [t.saturating_sub(1), *t, t + 1];
    let times = model.clocks.iter().flatten().flat_map(near).chain([0, end]);
    let times: BTreeSet<u32> = times.collect();
    let options = Options {
        snapshot_times_ms: times.iter().copied().collect(),
        summary_times_ms: times.iter().copied().collect(),
        ..options.clone()
    };
    let mut is_defined = false;
    let files = parts.iter().map(|(n, packets)| {
        let packets = defined(packets, &mut is_defined);
        part(format, *n, SERVER_PLAYER_NO, packets)
    });
    let files: Vec<_> = files.collect();
    let recording = Recording::open(files.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let run = |options| match entry {
        None => reconstruct(&recording, options),
        Some(anchor) => reconstruct_from_seek(&recording, anchor, options),
    };
    let report = run(options.clone()).unwrap();
    assert_eq!(report.completion.total_packets, model.clocks.len() as u64);
    let combat = report.combat();
    let players = combat.players().unwrap();
    let has_all_clocks = model.clocks.iter().all(Option::is_some);
    let after = |gap: &usize| {
        let states = report.vehicle_states.iter().flat_map(|s| &s.vehicles);
        states
            .filter(|v| v.episode.first_packet >= *gap as u64)
            .count() as u64
    };
    if let [_, .., last] = &model.gaps[..] {
        let name = "vehicles after two missing parts";
        *seen.entry(name.into()).or_default() += after(last);
    }

    for (i, &time) in times.iter().enumerate() {
        let context = || format!("{time} ms of {:?}, gaps {:?}", model.clocks, model.gaps);
        let snapshot = &report.snapshots[i];
        let summary = &report.summaries[i];
        assert_eq!((snapshot.requested_ms, summary.requested_ms), (time, time));
        assert_eq!(snapshot.status, summary.status, "{}", context());
        let by_time = lookups(&report, &players, Moment::Time(time));
        let world = report.world_at(Moment::Time(time));
        let resolved = report.resolve(time);
        let is_retained = world != Err(CutoffStatus::NotRetained);
        let cuts = match model.cuts(time) {
            Ok(cuts) => cuts,
            Err(reason) => {
                *seen.entry(format!("{reason:?}")).or_default() += 1;
                assert_eq!(snapshot.status, reason, "{}", context());
                assert!(snapshot.state.is_none() && summary.state.is_none());
                assert!(!is_retained || world == Err(reason), "{}", context());
                assert_eq!(resolved.state, None);
                assert!(!is_retained || resolved.status == reason);
                let is_open = matches!(
                    reason,
                    CutoffStatus::BeforeEntry
                        | CutoffStatus::MissingPart
                        | CutoffStatus::ClockRegression
                );
                for (name, value) in by_time.iter().filter(|_| is_open) {
                    assert!(value.starts_with("Err"), "{name} {value} at {}", context());
                    // Nobody knows that nothing was recorded, or that it ended.
                    let says_so = match reason {
                        CutoffStatus::ClockRegression => ["Untimed", "MissingPart", "no turrets"],
                        _ => ["MissingPart", "MissingPart", "no turrets"],
                    };
                    let says_so = says_so.iter().any(|reason| value.contains(reason));
                    assert!(says_so, "{name} {value} at {}", context());
                }
                continue;
            }
        };
        *seen.entry("known".into()).or_default() += 1;
        if !report.regressed_times().is_empty() {
            *seen
                .entry("known although it goes back".into())
                .or_default() += 1;
        }
        let last = *cuts.last().unwrap();
        let state = snapshot.state.as_ref();
        let state = state.unwrap_or_else(|| panic!("{:?} at {}", snapshot.status, context()));
        assert_eq!(summary.state, Some(state.summary));
        let at = last
            .checked_sub(1)
            .map(|packet| Moment::Packet(packet as u64));
        if is_retained {
            assert_eq!(world.as_ref(), Ok(state), "{}", context());
            assert_eq!(resolved.state, at, "{}", context());
            if let Some(at) = at {
                assert_eq!(report.world_at(at).as_ref(), Ok(state), "{}", context());
            }
        } else {
            *seen.entry("not retained".into()).or_default() += 1;
        }

        let by_cut = cuts.iter().map(|&cut| match cut.checked_sub(1) {
            None => BTreeMap::new(),
            Some(packet) => lookups(&report, &players, Moment::Packet(packet as u64)),
        });
        let by_cut: Vec<_> = by_cut.collect();
        for (name, value) in &by_time {
            for known in &by_cut {
                let Some(known) = known.get(name) else {
                    // Before every packet, there is nothing.
                    assert!(
                        value.starts_with("Err") || value == "Ok(None)",
                        "{name} {value}"
                    );
                    continue;
                };
                // Without packets that can be on either side, nothing else is refused.
                if value.starts_with("Ok") || has_all_clocks {
                    assert_eq!(value, known, "{name} at {}", context());
                }
            }
            // The mission knows what is the same on either side of such packets.
            let is_mission = ["match", "Team", "objective"];
            if is_mission.iter().any(|kind| name.starts_with(kind)) {
                let nothing = "Err(NotObserved)".to_owned();
                let mut known = by_cut
                    .iter()
                    .map(|known| known.get(name).unwrap_or(&nothing));
                let first = known.next().unwrap();
                let expected = match known.all(|other| other == first) {
                    true => first.as_str(),
                    false => "Err(Untimed)",
                };
                assert_eq!(value, expected, "{name} at {}", context());
            }
            if value.contains("Untimed") {
                *seen.entry("open without a clock".into()).or_default() += 1;
            }
        }
        let team = report.mission.as_ref().unwrap();
        if let Ok(state) = team.team_at(Team(1), Moment::Time(time)) {
            let left = state.tickets.map(|t| t.value);
            for &cut in &cuts {
                assert_eq!(left, model.tickets(cut), "{}", context());
            }
        }
    }
    // The ranges are the times that no cut has, whatever other reason they have.
    let is_open = |time: u32| {
        let all = model.clocks.len();
        !(0..=all).any(|cut| {
            model.known(0..cut).all(|c| c <= time) && model.known(cut..all).all(|c| time < c)
        })
    };
    let ranges = report.regressed_times();
    for &time in &times {
        let is_in = ranges.iter().any(|range| range.contains(&time));
        assert_eq!(
            is_in,
            is_open(time),
            "{time} of {ranges:?}, {:?}",
            model.clocks
        );
    }
    assert!(ranges.windows(2).all(|r| r[0].end < r[1].start));
}

/// One part with a change at each clock.
fn at_clocks(format: u32, clocks: &[Option<u32>]) -> Vec<Packet> {
    let kinds = [7, 5, 4, 0, 2, 12, 13, 14, 0, 2, 11, 16, 15, 9, 0, 6, 2, 17];
    let all = clocks.iter().zip(kinds.iter().cycle()).zip(1..);
    let all = all.map(|((&clock, &kind), value)| {
        let (kind, data) = change(format, kind, value);
        (kind, clock, data)
    });
    let head = (PacketType::ReplayHeaderInfo, clocks[0], class_sync());
    [head].into_iter().chain(all).collect()
}

fn regressed(clocks: &[u32]) -> Vec<(u32, u32)> {
    let mut found = Vec::new();
    for format in FORMATS {
        let clocks: Vec<_> = clocks.iter().copied().map(Some).collect();
        let mut packets = at_clocks(format, &clocks);
        packets.last_mut().unwrap().0 = PacketType::EndMarker;
        packets.last_mut().unwrap().2.clear();
        let file = part(format, 0, SERVER_PLAYER_NO, packets.clone());
        let recording = Recording::open([&file[..]], Limits::default()).unwrap();
        let report = reconstruct(&recording, Options::default()).unwrap();
        let ranges = report.regressed_times().iter();
        found = ranges.map(|range| (range.start, range.end)).collect();
        let mut seen = Seen::new();
        check(&vec![(0, packets)], format, None, &everything(), &mut seen);
        assert_eq!(seen.contains_key("ClockRegression"), !found.is_empty());
    }
    found
}

#[test]
fn only_the_times_that_the_clock_goes_back_over_are_open() {
    // Steps of 1 ms and 34 ms, as in the two known recordings.
    assert_eq!(regressed(&[1000, 2001, 2000, 2001, 3000]), [(2000, 2001)]);
    assert_eq!(regressed(&[1000, 2034, 2000, 3000]), [(2000, 2034)]);
    // A new start of the clock leaves only what is after it.
    assert_eq!(regressed(&[10, 600_000, 5, 300, 600_001]), [(5, 600_000)]);
    // Two steps with known times between them.
    let two = [10, 30, 20, 40, 60, 50, 70];
    assert_eq!(regressed(&two), [(20, 30), (50, 60)]);
    // The second goes back below the first, or only touches it.
    assert_eq!(regressed(&[10, 30, 20, 40, 15, 50]), [(15, 40)]);
    assert_eq!(regressed(&[5, 20, 10, 30, 20, 40]), [(10, 30)]);
    assert_eq!(regressed(&[50, 40, 30, 20, 60]), [(20, 50)]);
    // Equal clocks go nowhere.
    assert_eq!(regressed(&[10, 10, 20, 20, 20, 30]), []);
    assert_eq!(regressed(&[20, 30, 20, 20, 30, 30]), [(20, 30)]);
    // The recording ends below its highest clock, which is still known.
    assert_eq!(regressed(&[10, 50, 40]), [(40, 50)]);
}

#[test]
fn a_regression_with_a_missing_part_a_seek_entry_or_absent_clocks() {
    let mut seen = Seen::new();
    for format in FORMATS {
        let some = |clocks: &[u32]| {
            let clocks: Vec<_> = clocks.iter().copied().map(Some).collect();
            at_clocks(format, &clocks)
        };
        let with = |mut packets: Vec<Packet>, last| {
            packets.push(last);
            packets
        };
        // The clock goes back before, over or after the missing part.
        for (before, after) in [
            (&[10, 30, 20, 40][..], &[60, 70][..]),
            (&[10, 30, 40, 35], &[60, 70]),
            (&[10, 30, 40], &[30, 50]),
            (&[10, 30, 40], &[60, 80, 70]),
            (&[10, 30, 40], &[60, 80, 20]),
        ] {
            let parts = vec![
                (0, with(some(before), next(3))),
                (3, with(some(after), end(90))),
            ];
            check(&parts, format, None, &everything(), &mut seen);
        }
        // Vehicles after two missing parts, and times in both.
        let parts = vec![
            (0, with(some(&[10, 12]), next(3))),
            (3, with(some(&[40, 42]), next(7))),
            (7, with(some(&[80; 18]), end(90))),
        ];
        check(&parts, format, None, &everything(), &mut seen);
        // Packets without a clock before and after the step.
        for clock in [25, 35] {
            let first = some(&[10, 30, 20]);
            let second = [None, None, None, None, Some(clock), Some(50)];
            let second = at_clocks(format, &second);
            let parts = vec![(0, with(first, next(1))), (1, with(second, end(60)))];
            check(&parts, format, None, &everything(), &mut seen);
        }
        // No clock follows any more, not even at the end marker.
        let first = some(&[10, 30, 20, 30]);
        let second = at_clocks(format, &[None; 9]);
        let stop = (PacketType::EndMarker, None, vec![]);
        let parts = vec![(0, with(first, next(1))), (1, with(second, stop))];
        check(&parts, format, None, &everything(), &mut seen);
        // After the entry at 40 ms, below it and above it.
        for after in [&[60, 50, 70][..], &[60, 30, 70]] {
            let parts = vec![
                (0, with(some(&[10]), next(1))),
                (1, with(some(&[20]), next(3))),
                (2, with(some(&[40, 40, 45]), next(3))),
                (3, with(some(after), end(90))),
            ];
            check(&parts, format, Some(2), &everything(), &mut seen);
            check(&parts, format, None, &everything(), &mut seen);
        }
        // A list that ends before, in and after the step.
        for limit in 1..12 {
            let options = [
                |o: &mut Options, n| o.max_world_changes = n,
                |o: &mut Options, n| o.max_timeline_events = n,
                |o: &mut Options, n| o.max_weapon_observations = n,
                |o: &mut Options, n| o.max_vehicle_states = n,
                |o: &mut Options, n| o.max_mission_events = n,
            ];
            let packets = some(&[
                10, 20, 30, 40, 50, 60, 70, 80, 75, 76, 77, 90, 100, 85, 110, 120, 130,
            ]);
            let parts = vec![(0, with(packets, end(200)))];
            for set in options {
                let mut options = everything();
                set(&mut options, limit);
                check(&parts, format, None, &options, &mut seen);
            }
        }
    }
    for kind in [
        "ClockRegression",
        "MissingPart",
        "BeforeEntry",
        "not retained",
        "open without a clock",
        "known although it goes back",
        "vehicles after two missing parts",
    ] {
        assert!(seen.contains_key(kind), "{kind}: {seen:?}");
    }
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % limit
    }
    fn of<T: Copy>(&mut self, values: &[T]) -> T {
        values[self.below(values.len())]
    }
}

/// Parts with clocks that stand, go back a little or a lot or are absent, missing parts,
/// seek snapshots and cut ends.
fn recording(rng: &mut Rng, format: u32) -> Parts {
    let back = rng.of(&[0, 0, 1, 3, 40]);
    let silence = rng.of(&[0, 0, 0, 3]);
    let mut time = rng.below(30) as u32;
    let mut parts = Parts::new();
    let mut number = 0;
    let mut value = 0;
    for last in (0..=rng.below(4)).rev() {
        let head = (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let mut silent = rng.below(silence + 1);
        let mut packets = Vec::new();
        if silent == 0 {
            packets.push(head);
        }
        if number == 0 {
            for kind in [7, 5, 4, 0, 2] {
                value += 1;
                let (kind, data) = change(format, kind, value);
                packets.push((kind, Some(time), data));
            }
            silent = 0;
        } else if rng.below(2) == 0 {
            // A vehicle with a state, new after a missing part.
            for kind in [7, 15] {
                value += 1;
                let (kind, data) = change(format, kind, value);
                packets.push((kind, (silent == 0).then_some(time), data));
            }
        }
        for _ in 0..rng.below(14) + 1 {
            time += rng.of(&[0, 0, 1, 2, 9]);
            if back > 0 && rng.below(6) == 0 {
                time = time.saturating_sub(rng.below(back + 1) as u32);
            }
            value += 1;
            let (kind, data) = change(format, rng.below(19), value);
            packets.push((kind, (silent == 0).then_some(time), data));
            silent = silent.saturating_sub(1);
        }
        let successor = if number == 0 { 1 } else { number + 2 };
        let to = successor + rng.of(&[0, 0, 2]);
        match last {
            0 if rng.below(4) == 0 => {}
            0 => packets.push(end(time + rng.below(3) as u32)),
            _ => packets.push(next(to)),
        }
        parts.push((number, packets));
        if last > 0 && to > 1 && rng.below(3) == 0 {
            let head = (PacketType::ReplayHeaderInfo, Some(time), class_sync());
            value += 1;
            let left = (PacketType::Mpi, Some(time), tickets(value));
            parts.push((to - 1, vec![head, left, next(to)]));
        }
        number = to;
    }
    parts
}

#[test]
fn random_clocks_give_no_state_that_another_packet_contradicts() {
    let rounds: usize = std::env::var("CLOCK_ROUNDS").map_or(600, |n| n.parse().unwrap());
    let mut rng = Rng(0x2545_F491_4F6C_DD1D);
    let mut seen = Seen::new();
    for round in 0..rounds {
        let format = FORMATS[round % 2];
        let parts = recording(&mut rng, format);
        let mut options = everything();
        let limit = rng.below(20) + 1;
        match rng.below(12) {
            0 => options.max_world_changes = limit,
            1 => options.max_timeline_events = limit,
            2 => options.max_weapon_observations = limit,
            3 => options.max_vehicle_states = limit,
            4 => options.max_mission_events = limit,
            5 => options.max_track_points = limit,
            _ => {}
        }
        check(&parts, format, None, &options, &mut seen);
        for &(anchor, _) in parts.iter().filter(|p| p.0 != 0 && p.0 % 2 == 0) {
            check(&parts, format, Some(anchor), &options, &mut seen);
        }
    }
    println!("{seen:?}");
    for kind in [
        "ClockRegression",
        "MissingPart",
        "BeforeEntry",
        "BeyondObservedTime",
        "IncompleteTail",
        "not retained",
        "open without a clock",
        "known although it goes back",
        "vehicles after two missing parts",
    ] {
        let count = seen.get(kind).copied().unwrap_or_default();
        assert!(count > 20, "{kind}: {seen:?}");
    }
}
