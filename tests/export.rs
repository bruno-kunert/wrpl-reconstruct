//! The structured export of synthetic recordings, read back with other code.
#![cfg(feature = "export")]

use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde_json::Value;
use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::export::{
    Collection, ExportError, ExportOptions, Exporter, Format, MANIFEST, Samples, Written,
};
use wrpl_reconstruct::mission::MissionGap;
use wrpl_reconstruct::timeline::GameplayKind;
use wrpl_reconstruct::{
    EventKind, Options, PlayerSlot, Report, reconstruct, reconstruct_from_seek,
};

mod support;
use support::*;

// It loads the builders of `support` as well.
#[path = "../examples/demo_recording.rs"]
#[allow(dead_code, clippy::duplicate_mod)]
mod demo;

use PacketType::{AircraftSmall, Chat, Ecs, Mpi, ReplayHeaderInfo};

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(20 << 10);
const B: EntityId = EntityId(21 << 10);
const SHOT: EntityId = EntityId(30 << 10);
/// The flag of a ground record with exact values, among six.
const EXACT: u32 = 0b00_0001;

/// A new directory that is removed at the end of its test.
struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wrpl-export-{name}-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn names(&self) -> BTreeSet<String> {
        let all = std::fs::read_dir(&self.0).unwrap();
        all.map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect()
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn all() -> BTreeSet<Collection> {
    Collection::ALL.iter().copied().collect()
}

fn at(times: &[u32]) -> Samples {
    Samples {
        at: times.to_vec(),
        ..Samples::default()
    }
}

/// Everything, with states at these times.
fn whole(times: &[u32]) -> ExportOptions {
    ExportOptions {
        collections: all(),
        samples: at(times),
        ..ExportOptions::default()
    }
}

fn open(parts: &[Vec<u8>]) -> Recording<&[u8]> {
    Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap()
}

/// The rows of every selected collection, by its name.
struct Tables(BTreeMap<&'static str, Vec<Value>>);

impl Tables {
    fn new(parts: &[Vec<u8>], options: &ExportOptions) -> Self {
        Self::of(parts, options, options.reconstruction())
    }

    fn of(parts: &[Vec<u8>], options: &ExportOptions, keep: Options) -> Self {
        let recording = open(parts);
        let report = reconstruct(&recording, keep).unwrap();
        let combat = report.combat();
        let exporter = Exporter::new(&recording, &combat, options).unwrap();
        let rows = |&collection: &Collection| {
            let mut out = Vec::new();
            let records = exporter
                .write(collection, Format::JsonLines, &mut out)
                .unwrap();
            let text = String::from_utf8(out).unwrap();
            let lines = text.split_terminator('\n');
            let rows: Vec<Value> = lines.map(|l| serde_json::from_str(l).unwrap()).collect();
            assert_eq!(rows.len() as u64, records);
            (collection.name(), rows)
        };
        Self(options.collections.iter().map(rows).collect())
    }

    /// The fields of each row of a collection.
    fn get(&self, name: &str, fields: &[&str]) -> Vec<String> {
        let row = |row: &Value| {
            let field = |field: &&str| {
                let path = format!("/{}", field.replace('.', "/"));
                let value = row.pointer(&path);
                value
                    .unwrap_or_else(|| panic!("{field} in {row}"))
                    .to_string()
            };
            let fields: Vec<_> = fields.iter().map(field).collect();
            fields.join(" ").replace('"', "")
        };
        self.0[name].iter().map(row).collect()
    }

    fn events(&self, kind: &str) -> Vec<&Value> {
        let events = self.0["events"].iter();
        events.filter(|e| e["kind"] == kind).collect()
    }
}

fn write(parts: &[Vec<u8>], options: &ExportOptions, out: &Path) -> Result<Written, ExportError> {
    let recording = open(parts);
    let report = reconstruct(&recording, options.reconstruction()).unwrap();
    let combat = report.combat();
    Exporter::new(&recording, &combat, options)?.write_dir(out)
}

fn manifest(dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(dir.join(MANIFEST)).unwrap()).unwrap()
}

fn server(format: u32, packets: Vec<Packet>) -> Vec<Vec<u8>> {
    vec![part(format, 0, SERVER_PLAYER_NO, packets)]
}

fn named(slot: u16, account: i64, name: &'static [u8], kills: i16) -> Vec<u8> {
    players(&[PlayerVars {
        account: Some(account),
        name,
        kills_deaths: Some((kills, 0)),
        team: Some(1),
        ..PlayerVars::new(slot)
    }])
}

/// A record of unit 7 with exact values, one turret slot and this orientation.
fn exact_ground(format: u32, orientation: [f32; 4]) -> Vec<u8> {
    let floats = |values: &[f32]| {
        values
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect::<Vec<_>>()
    };
    let mut state = Bits::of(&[9]);
    state.put(1, 1); // unit version and motion present
    state.bytes(&floats(&orientation));
    state.put(0b001, 3); // no poses, absolute position
    state.bytes(&floats(&[4.0, 5.0, 6.0, 0.0, 0.0, 0.0]));
    state.bytes(&[0; 3]);
    state.put(0, 1);
    state.bytes(&[0]);
    state.put(0b000_0010, 7); // turret slots only
    state.put(1, 13); // the slot has angles
    state.bytes(&[0, 64, 0, 0, 64, 0]);
    state.put(0, 1 + 16 + 4);
    let mut w = Bits::of(&[7, 0, 8, 0]);
    w.bytes(&400.0_f32.to_le_bytes());
    w.bytes(&[0, 0]);
    w.put(1, 1);
    w.put(EXACT, 6);
    w.bytes(&[1]); // one slot
    w.put(0b11, 2); // complete
    w.put(1, 5 + 8);
    w.put(0, 5);
    w.bytes(&leb(state.bytes.len() as u32));
    w.align();
    w.bytes(&state.bytes);
    w.put(0, 3);
    w.align();
    if format == FORMAT_18C37 {
        w.put(0, 1);
        w.align();
    }
    mpi(id::GROUND_SYNC, &[leb(w.len), w.bytes].concat())
}

/// Every reference between rows finds its row, when all collections are there.
fn assert_references(tables: &Tables) {
    let ids = |name: &str, field: &str| -> BTreeSet<String> {
        let all = tables.0[name].iter();
        let ids: Vec<_> = all
            .map(|row| row[field].as_str().unwrap().to_owned())
            .collect();
        let distinct: BTreeSet<_> = ids.iter().cloned().collect();
        assert_eq!(ids.len(), distinct.len(), "{name}");
        distinct
    };
    let vehicles = ids("vehicles", "vehicle");
    let players = ids("players", "player");
    let projectiles = ids("projectiles", "projectile");
    let objectives = ids("objectives", "objective");
    let events = tables.0["events"].len() as u64;
    fn walk(value: &Value, visit: &mut impl FnMut(&str, &Value)) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    visit(key, value);
                    walk(value, visit);
                }
            }
            Value::Array(values) => values.iter().for_each(|v| walk(v, visit)),
            _ => {}
        }
    }
    let mut found = 0;
    for row in tables.0.values().flatten() {
        walk(row, &mut |key, value| {
            let known = match (key, value) {
                ("vehicle" | "current_vehicle", Value::String(id)) => vehicles.contains(id),
                ("player", Value::String(id)) => players.contains(id),
                ("projectile", Value::String(id)) => projectiles.contains(id),
                ("objective", Value::String(id)) => objectives.contains(id),
                ("event", Value::Number(n)) => n.as_u64().unwrap() < events,
                ("vehicles" | "credited", Value::Array(ids)) => {
                    let known = if key == "vehicles" {
                        &vehicles
                    } else {
                        &players
                    };
                    ids.iter().all(|id| known.contains(id.as_str().unwrap()))
                }
                _ => return,
            };
            assert!(known, "{key} {value} in {row}");
            found += 1;
        });
    }
    assert!(found > 0);
}

#[test]
fn the_demo_recording_is_exported_whole() {
    let tables = Tables::new(&demo::parts(), &whole(&[100_000, 203_000]));
    assert_references(&tables);
    assert_eq!(
        tables.get("captures", &["objective", "team", "credited"]),
        ["zone:0#0 1 [0#0]"]
    );
    // The launch message, the creation, the hit and the end of one missile.
    let shot = tables.0["projectiles"][0].clone();
    assert_eq!(shot["launcher"]["player"], "3#0");
    let events = &tables.0["events"];
    let message = &events[shot["launch_message"]["event"].as_u64().unwrap() as usize];
    assert_eq!(message["kind"], "launch");
    assert_eq!(message["time_ms"], 202_000);
    let of_shot = events
        .iter()
        .filter(|e| e["projectile"] == shot["projectile"]);
    let of_shot: Vec<_> = of_shot.map(|e| e["kind"].as_str().unwrap()).collect();
    assert_eq!(
        of_shot,
        [
            "launch",
            "projectile_created",
            "hit",
            "projectile_exploded",
            "projectile_removed"
        ]
    );
    assert_eq!(
        tables.0["projectile_samples"].len() as u64,
        shot["samples"].as_u64().unwrap()
    );
    // Numbers of events are their places.
    assert!(
        events
            .iter()
            .zip(0..)
            .all(|(e, i): (_, u64)| e["event"] == i)
    );
    let tickets = tables.0["mission_events"]
        .iter()
        .filter(|e| e["kind"] == "tickets");
    let tickets: Vec<_> = tickets
        .map(|e| (e["team"].as_u64().unwrap(), e["after"].as_u64().unwrap()))
        .collect();
    assert_eq!(tickets, [(1, 1000), (2, 1000), (2, 700), (1, 600), (1, 0)]);
    // Statistics end at the values of the results.
    let statistics = tables.0["statistics"].iter();
    let last: BTreeMap<_, _> = statistics
        .map(|s| {
            (
                (s["player"].as_str().unwrap(), s["stat"].as_str().unwrap()),
                &s["value"],
            )
        })
        .collect();
    for row in &tables.0["results"] {
        for (stat, value) in row["values"].as_object().unwrap() {
            assert_eq!(last[&(row["player"].as_str().unwrap(), &stat[..])], value);
        }
    }
}

#[test]
fn bot_flags_are_values_at_a_time_and_never_a_default() {
    let tables = Tables::new(&demo::parts(), &whole(&[2_000, 100_000]));
    assert_eq!(
        tables.get("players", &["player", "last_bot_flag"]),
        ["0#0 false", "1#0 false", "2#0 false", "3#0 true"]
    );
    assert_eq!(
        tables.get("sampled_players", &["sample_ms", "player", "bot_flag"]),
        [
            "2000 0#0 false",
            "2000 1#0 true",
            "2000 2#0 false",
            "2000 3#0 true",
            "100000 0#0 false",
            "100000 1#0 false",
            "100000 2#0 false",
            "100000 3#0 true"
        ]
    );
    let joined = tables.events("bot_flag").pop().unwrap();
    assert_eq!(joined["time_ms"], 3_000);
    assert_eq!(joined["data"]["is_bot"], false);
    assert_eq!(joined["players"][0]["role"], "bot_flag");

    // A slot without recorded flags.
    let parts = server(
        FORMAT_18C2D,
        vec![
            (Mpi, Some(5), named(3, 1001, b"a", 1)),
            (Mpi, Some(15), owned(3, A)),
            end(100),
        ],
    );
    let tables = Tables::new(&parts, &whole(&[50]));
    for (name, flag) in [
        ("players", "last_bot_flag"),
        ("sampled_players", "bot_flag"),
    ] {
        assert_eq!(tables.get(name, &["player", flag]), ["3#0 null"]);
    }
}

/// CSV and JSON Lines have the same columns and values.
#[test]
fn both_formats_hold_the_same_rows() {
    let parts = demo::parts();
    let options = ExportOptions {
        names: true,
        ..whole(&[0, 100_000, 203_000])
    };
    let recording = open(&parts);
    let report = reconstruct(&recording, options.reconstruction()).unwrap();
    let combat = report.combat();
    let exporter = Exporter::new(&recording, &combat, &options).unwrap();
    for &collection in Collection::ALL {
        let write = |format| {
            let mut out = Vec::new();
            exporter
                .write(collection, format, &mut out)
                .map(|n| (n, out))
        };
        if !collection.is_tabular() {
            let error = write(Format::Csv).unwrap_err();
            assert!(matches!(error, ExportError::NotTabular(c) if c == collection));
            continue;
        }
        let ((n, json), (m, csv)) = (
            write(Format::JsonLines).unwrap(),
            write(Format::Csv).unwrap(),
        );
        assert_eq!(n, m);
        let mut csv = csv::Reader::from_reader(&csv[..]);
        let names = csv.headers().unwrap().clone();
        // Also a table without rows names its columns.
        assert!(names.len() > 5, "{names:?}");
        let mut lines = json.split(|&b| b == b'\n');
        for record in csv.records() {
            let record = record.unwrap();
            let row: serde_json::Map<String, Value> =
                serde_json::from_slice(lines.next().unwrap()).unwrap();
            assert_eq!(row.len(), names.len());
            for (name, cell) in names.iter().zip(&record) {
                let same = match &row[name] {
                    Value::Null => cell.is_empty(),
                    Value::String(text) => cell == text,
                    Value::Number(number) => {
                        cell.parse::<f64>().unwrap() == number.as_f64().unwrap()
                    }
                    Value::Bool(value) => cell.parse() == Ok(*value),
                    nested => panic!("{nested}"),
                };
                assert!(same, "{} {name}: {cell} {}", collection.name(), row[name]);
            }
        }
    }
}

#[test]
fn reused_ids_and_slots_have_rows_of_their_own() {
    for format in FORMATS {
        let rocket = |define| create_rocket(SHOT, define, A, 8, false, [1.0; 3]);
        let parts = server(
            format,
            vec![
                (ReplayHeaderInfo, Some(0), class_sync()),
                (Mpi, Some(5), named(3, 1001, b"a", 1)),
                (Ecs, Some(10), create(A, true, 7, 3, 0)),
                (Mpi, Some(15), owned(3, A)),
                (AircraftSmall, Some(20), aircraft_at(format, 7, [1.0; 3])),
                (Ecs, Some(21), rocket(true)),
                (Ecs, Some(22), destroy(SHOT)),
                (Ecs, Some(30), destroy(A)),
                (Ecs, Some(40), create(A, false, 7, 3, 0)),
                (AircraftSmall, Some(50), aircraft_at(format, 7, [2.0; 3])),
                (Ecs, Some(51), rocket(false)),
                (Mpi, Some(60), named(3, 1002, b"b", 0)),
                end(100),
            ],
        );
        let tables = Tables::new(&parts, &whole(&[25, 35, 55]));
        assert_references(&tables);
        assert_eq!(
            tables.get(
                "vehicles",
                &["vehicle", "entity", "created_ms", "end", "end_ms"]
            ),
            ["20:0@2 20:0 10 removed 30", "20:0@8 20:0 40 open null"]
        );
        assert_eq!(
            tables.get("movement", &["vehicle", "x"]),
            ["20:0@2 1.0", "20:0@8 2.0"]
        );
        assert_eq!(
            tables.get("projectiles", &["projectile", "launcher.vehicle", "end"]),
            ["30:0@5 20:0@2 removal", "30:0@10 20:0@8 open"]
        );
        assert_eq!(
            tables.get("players", &["player", "slot", "since_ms", "replaced_ms"]),
            ["3#0 3 null 60", "3#1 3 60 null"]
        );
        assert_eq!(
            tables.get("sampled_vehicles", &["sample_ms", "vehicle", "x", "age_ms"]),
            ["25 20:0@2 1.0 5", "55 20:0@8 2.0 5"]
        );
    }
}

#[test]
fn a_missing_part_is_in_every_place_that_it_affects() {
    for format in FORMATS {
        let first = vec![
            (Ecs, Some(10), create(A, true, 7, 3, 0)),
            (Mpi, Some(20), owned(3, A)),
            next(3),
        ];
        let second = vec![
            (Mpi, Some(100), owned(3, B)),
            (Ecs, Some(110), create(B, false, 8, 3, 0)),
            end(200),
        ];
        let parts = [(0, first), (3, second)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let options = whole(&[20, 50, 150, 300]);
        let tables = Tables::new(&parts, &options);
        assert_eq!(
            tables.get("vehicles", &["vehicle", "end", "end_ms"]),
            ["20:0@0 missing_part 100", "21:0@4 open null"]
        );
        assert_eq!(
            tables.get(
                "sample_times",
                &["sample_ms", "status", "scope", "scope_part"]
            ),
            [
                "20 observed_prefix from_start null",
                "50 missing_part null null",
                "150 observed_prefix since_missing_part 3",
                "300 beyond_observed_time null null",
            ]
        );
        assert_eq!(
            tables.get("sampled_players", &["sample_ms", "association", "gap"]),
            [
                "20 resolved null",
                "150 unresolved entity_at_observation_before_entry",
            ]
        );
        let dir = Dir::new(&format!("gap-{format}"));
        let written = write(&parts, &options, &dir.0.join("out")).unwrap();
        assert!(!written.complete);
        let manifest = manifest(&dir.0.join("out"));
        assert_eq!(manifest["complete"], false);
        let made = &manifest["reconstruction"];
        assert_eq!(made["reached_end"], false);
        let gap = serde_json::json!([{
            "from_part": 0, "to_part": 3, "last_ms": 20, "next_packet": 3, "next_ms": 100
        }]);
        assert_eq!(made["part_gaps"], gap);
    }
}

#[test]
fn a_clock_that_goes_back_leaves_packets_in_order_and_its_times_open() {
    for format in FORMATS {
        let moved = |ms, x| {
            (
                AircraftSmall,
                Some(ms),
                aircraft_at(format, 7, [x, 0.0, 0.0]),
            )
        };
        let created = (Ecs, Some(10), create(A, true, 7, 3, 0));
        let packets = vec![
            created,
            moved(30, 1.0),
            moved(20, 2.0),
            moved(20, 3.0),
            end(40),
        ];
        let tables = Tables::new(&server(format, packets), &whole(&[15, 20, 29, 30]));
        // Two samples at one time are two rows.
        assert_eq!(
            tables.get("movement", &["packet", "time_ms", "x"]),
            ["1 30 1.0", "2 20 2.0", "3 20 3.0"]
        );
        assert_eq!(
            tables.get("sample_times", &["sample_ms", "status", "packet"]),
            [
                "15 observed_prefix 0",
                "20 clock_regression null",
                "29 clock_regression null",
                "30 observed_prefix 3"
            ]
        );
        // At 30 ms the sample of 30 ms is not the last one any more.
        assert_eq!(
            tables.get("sampled_vehicles", &["sample_ms", "x", "age_ms"]),
            ["15 null null", "30 3.0 10"]
        );
        // Regular times go on to the highest clock, also if the last one is lower.
        let created = (Ecs, Some(10), create(A, true, 7, 3, 0));
        let packets = vec![created, moved(50, 1.0), end(40)];
        let mut options = whole(&[]);
        options.samples.every = std::num::NonZeroU32::new(25);
        let ends = Tables::new(&server(format, packets), &options);
        assert_eq!(
            ends.get("sample_times", &["sample_ms", "status"]),
            [
                "0 no_replay_time",
                "25 observed_prefix",
                "50 observed_prefix"
            ]
        );
    }
}

#[test]
fn records_without_a_clock_have_no_time_and_no_age() {
    for format in FORMATS {
        let moved = |ms, x| (AircraftSmall, ms, aircraft_at(format, 7, [x, 0.0, 0.0]));
        let first = vec![(Ecs, Some(10), create(A, true, 7, 3, 0)), next(1)];
        let second = vec![moved(None, 1.0), moved(Some(50), 2.0), end(60)];
        let parts = [first, second];
        let parts: Vec<_> = (0..)
            .zip(parts)
            .map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets))
            .collect();
        let tables = Tables::new(&parts, &whole(&[30, 55]));
        assert_eq!(
            tables.get("movement", &["time_ms", "x"]),
            ["null 1.0", "50 2.0"]
        );
        assert_eq!(
            tables.get("sample_times", &["sample_ms", "status"]),
            ["30 includes_untimed_packets", "55 includes_untimed_packets"]
        );
        assert_eq!(
            tables.get("sampled_vehicles", &["x", "packet", "time_ms", "age_ms"]),
            ["1.0 2 null null", "2.0 3 50 5"]
        );
    }
}

#[test]
fn values_that_were_not_recorded_are_null_or_empty() {
    let packets = vec![(Ecs, Some(10), create(A, true, 7, -1, 0)), end(20)];
    let parts = server(FORMAT_18C37, packets);
    let tables = Tables::new(&parts, &whole(&[15]));
    let fields = ["owner_slot", "model", "last_state", "end_packet", "invalid"];
    assert_eq!(tables.get("vehicles", &fields), ["-1 null null null null"]);
    let fields = ["state", "state_age_ms", "carrier", "x", "age_ms"];
    assert_eq!(
        tables.get("sampled_vehicles", &fields),
        ["null null null null null"]
    );
    let fields = ["team", "kind", "value", "gap"];
    assert_eq!(
        tables.get("sampled_mission", &fields),
        [
            "null null null not_observed",
            "1 null null not_observed",
            "2 null null not_observed"
        ]
    );
    let dir = Dir::new("missing");
    let options = ExportOptions {
        collections: [Collection::Vehicles, Collection::Movement].into(),
        csv: true,
        ..ExportOptions::default()
    };
    write(&parts, &options, &dir.0.join("out")).unwrap();
    let csv = std::fs::read_to_string(dir.0.join("out/vehicles.csv")).unwrap();
    assert_eq!(
        csv.lines().nth(1).unwrap(),
        "20:0@0,20:0,0,,-1,0,10,0,10,,open,,,"
    );
}

#[test]
fn a_limit_is_named_and_never_silent() {
    let parts = demo::parts();
    let options = whole(&[1_000, 200_000]);
    let recording = open(&parts);
    let keep = options.reconstruction();
    let cases: [(Options, &[&str]); 5] = [
        (
            Options {
                max_events: 3,
                ..keep.clone()
            },
            &["vehicles"],
        ),
        (
            Options {
                max_track_points: 5,
                ..keep.clone()
            },
            &[
                "movement",
                "sample_times",
                "sampled_mission",
                "sampled_players",
                "sampled_vehicles",
            ],
        ),
        (
            Options {
                max_timeline_events: 9,
                ..keep.clone()
            },
            &[
                "captures",
                "events",
                "player_vehicles",
                "players",
                "projectiles",
                "sampled_players",
                "statistics",
            ],
        ),
        (
            Options {
                max_projectile_samples: 2,
                ..keep.clone()
            },
            &["events", "projectile_samples", "projectiles"],
        ),
        (
            Options {
                max_mission_events: 5,
                ..keep.clone()
            },
            &[
                "captures",
                "mission_events",
                "objectives",
                "sampled_mission",
            ],
        ),
    ];
    let dir = Dir::new("limits");
    for (i, (keep, truncated)) in cases.into_iter().enumerate() {
        let report = reconstruct(&recording, keep).unwrap();
        let combat = report.combat();
        let exporter = Exporter::new(&recording, &combat, &options).unwrap();
        let out = dir.0.join(i.to_string());
        let written = exporter.write_dir(&out).unwrap();
        let named = written.files.iter().filter(|f| f.truncated).map(|f| f.name);
        let named: BTreeSet<_> = named.collect();
        assert_eq!(named, truncated.iter().copied().collect(), "{i}");
        assert!(!written.complete);
        let manifest = manifest(&out);
        assert_eq!(manifest["complete"], false);
        let sources = manifest["reconstruction"]["sources"].as_object().unwrap();
        assert!(sources.values().any(|s| s["omitted"].as_u64().unwrap() > 0));
    }
    // A record of a player that was left out, while the timeline goes on.
    let captures = ExportOptions {
        collections: [Collection::Captures].into(),
        ..ExportOptions::default()
    };
    let named = |time, account, n| {
        let mut vars = PlayerVars::new(3);
        let mut stat = [0; 24];
        stat[11] = n;
        (vars.account, vars.team, vars.stat) = (Some(account), Some(1), Some(stat));
        (Mpi, Some(time), players(&[vars]))
    };
    let zones = |time, team| {
        (
            Mpi,
            Some(time),
            replicas(&[zone(0, team, 0, 0, Some((0, 0)))]),
        )
    };
    let packets = vec![
        (ReplayHeaderInfo, Some(0), class_sync()),
        zones(5, 0),
        named(10, 1, 0),
        named(20, 1, 1),
        zones(20, 1),
        named(30, 2, 0),
        end(40),
    ];
    let packets = server(FORMAT_18C37, packets);
    for (limit, is_whole) in [(1000, true), (20, false)] {
        let keep = Options {
            max_timeline_events: limit,
            ..captures.reconstruction()
        };
        let recording = open(&packets);
        let report = reconstruct(&recording, keep).unwrap();
        assert_eq!(report.timeline.as_ref().unwrap().ended, None);
        let combat = report.combat();
        let exporter = Exporter::new(&recording, &combat, &captures).unwrap();
        let written = exporter.write_dir(dir.0.join(limit.to_string())).unwrap();
        assert_eq!(
            (written.files[0].truncated, written.complete),
            (!is_whole, is_whole)
        );
    }
    // A vehicle whose removal could be among the omitted events is not open.
    let keep = Options {
        max_events: 3,
        ..keep
    };
    let tables = Tables::of(&parts, &options, keep);
    assert!(
        tables
            .get("vehicles", &["end"])
            .iter()
            .all(|end| end == "unknown")
    );
}

const HOSTILE: &[u8] = b"=1+1,\"q\"\r\n\x00\x1b[2J\xc2\x9b\xe2\x80\xa8\xe2\x80\xae\xd8\x9c\xff";

#[test]
fn text_of_a_recording_stays_text() {
    for format in FORMATS {
        let parts = server(
            format,
            vec![
                (ReplayHeaderInfo, Some(0), class_sync()),
                (Ecs, Some(10), create_model(A, true, 7, 3, 0, Some(HOSTILE))),
                (Mpi, Some(20), named(3, 1001, b"@SUM(A1)\n\"x\"", 1)),
                (
                    Mpi,
                    Some(20),
                    named(4, 1002, "'Bj\u{f6}rn \u{1f600}".as_bytes(), 1),
                ),
                (Chat, Some(30), chat(HOSTILE, HOSTILE)),
                (Mpi, Some(40), award(3, HOSTILE, 1, 0, 0)),
                end(100),
            ],
        );
        let options = ExportOptions {
            names: true,
            chat: true,
            ..ExportOptions::default()
        };
        let text = "=1+1,\"q\"\r\n\0\x1b[2J\u{9b}\u{2028}\u{202e}\u{61c}\u{fffd}";
        let tables = Tables::new(&parts, &options);
        assert_eq!(tables.0["vehicles"][0]["model"], text);
        assert_eq!(tables.0["vehicles"][0]["invalid"], "model");
        let award = &tables.events("award")[0];
        assert_eq!(
            (&award["data"]["award"], &award["invalid"]),
            (&text.into(), &"award".into())
        );
        let chat = &tables.events("chat")[0];
        assert_eq!(chat["data"]["sender"], text);
        assert_eq!(chat["data"]["text"], text);
        assert_eq!(chat["invalid"], "sender text");

        let dir = Dir::new(&format!("text-{format}"));
        let options = ExportOptions {
            csv: true,
            ..options
        };
        write(&parts, &options, &dir.0.join("out")).unwrap();
        // One line per row, and nothing that controls a terminal.
        let events = std::fs::read_to_string(dir.0.join("out/events.jsonl")).unwrap();
        assert!(events.contains("\\u009b\\u2028\\u202e\\u061c"));
        let is_plain = |c: char| c == '\n' || !c.is_control() && c != '\u{2028}' && c != '\u{202e}';
        assert!(events.chars().all(is_plain));
        let cells = |file: &str, column: usize| -> Vec<String> {
            let mut reader = csv::Reader::from_path(dir.0.join("out").join(file)).unwrap();
            reader
                .records()
                .map(|r| r.unwrap()[column].to_owned())
                .collect()
        };
        assert_eq!(
            cells("vehicles.csv", 3),
            ["'=1+1,\"q\"\r\n\u{fffd}\u{fffd}[2J\u{fffd}\u{2028}\u{202e}\u{61c}\u{fffd}"]
        );
        assert_eq!(
            cells("players.csv", 5),
            ["'@SUM(A1)\n\"x\"", "''Bj\u{f6}rn \u{1f600}"]
        );
    }
}

#[test]
fn numbers_that_are_not_finite_are_null_and_named() {
    for format in FORMATS {
        let moved = |ms, position| (AircraftSmall, Some(ms), aircraft_at(format, 7, position));
        let parts = server(
            format,
            vec![
                (ReplayHeaderInfo, Some(0), class_sync()),
                (Ecs, Some(10), create(A, true, 7, 3, 0)),
                moved(20, [f32::NAN, 2.0, 3.0]),
                moved(30, [1.0, f32::NEG_INFINITY, 3.0]),
                moved(40, [f32::MAX, f32::MIN_POSITIVE, 0.1]),
                (Mpi, Some(50), view(A, [f32::NAN, 0.0, 0.0])),
                (
                    Ecs,
                    Some(60),
                    create_rocket(SHOT, true, A, 8, false, [f32::NAN; 3]),
                ),
                (Ecs, Some(70), explosion(A, SHOT, [f32::INFINITY; 3])),
                (Ecs, Some(80), launch_shell(A, 8, 0, f32::NAN)),
                (Mpi, Some(90), {
                    let flown = Flown {
                        explosion: false,
                        direction: [f32::NAN, 0.0, 0.0],
                        speed: 700.0,
                        travel: f32::INFINITY,
                        shot: 500.0,
                        start: [800.0, f32::NAN, 60.0],
                    };
                    hit_flown(A, 7, 0.09, (77, 9), &[], flown)
                }),
                end(100),
            ],
        );
        let tables = Tables::new(&parts, &whole(&[25, 45]));
        assert_eq!(
            tables.get("movement", &["x", "y", "z", "qw", "invalid"])[..2],
            ["null null null 1.0 position"; 2]
        );
        let exact = &tables.0["movement"][2];
        for (field, value) in [("x", f32::MAX), ("y", f32::MIN_POSITIVE), ("z", 0.1)] {
            assert_eq!(exact[field].as_f64().unwrap() as f32, value);
        }
        assert_eq!(
            tables.get("sampled_vehicles", &["x", "invalid"])[0],
            "null position"
        );
        assert_eq!(
            tables.get("views", &["aim_x", "zoom", "invalid"]),
            ["null 1.5 aim"]
        );
        assert_eq!(
            tables.get("projectiles", &["created.position", "invalid"]),
            ["null position"]
        );
        assert_eq!(
            tables.events("projectile_exploded")[0]["invalid"],
            "position"
        );
        assert_eq!(tables.events("launch")[0]["invalid"], "seconds");
        let hit = tables.events("hit")[0];
        assert_eq!(hit["invalid"], "vertical_speed direction");
        let flight = serde_json::json!({
            "is_explosion": false,
            "direction": null,
            "speed": 700.0,
            "distance_from_launch": 500.0,
            "start": { "horizontal_speed": 800.0, "vertical_speed": null, "altitude": 60.0 },
        });
        assert_eq!(hit["data"]["detail"]["flight"], flight);
    }
}

#[test]
fn directions_are_only_given_where_they_are_established() {
    for format in FORMATS {
        let turret = Some(([16_384, 0], [64, 0]));
        let state = ground_state([0; 3], &[turret, None, turret], &[]);
        let record = |ms| {
            (
                Mpi,
                Some(ms),
                ground_slots(format, id::GROUND_SYNC, ms as u16, 0, 3, &state),
            )
        };
        for (unit_type, established) in [(3, true), (5, false)] {
            let created = (Ecs, Some(10), create(A, true, 7, 3, unit_type));
            let packets = vec![created, record(20), end(100)];
            let tables = Tables::new(&server(format, packets), &whole(&[25]));
            let slots = tables.get("turret_angles", &["turret_slot"]);
            assert_eq!(slots, ["0", "2"]);
            let rows = &tables.0["turret_angles"];
            assert_eq!(rows[0]["direction_x"].is_number(), established);
            assert!(rows[1]["direction_x"].is_null());
        }
    }
}

#[test]
fn names_chat_and_accounts_are_not_exported_unless_requested() {
    let mut parts = demo::parts();
    // The session of the header.
    let session = 0x1234_5678_9ABC_DEF0_u64;
    for part in &mut parts {
        part[732..740].copy_from_slice(&session.to_le_bytes());
    }
    let id = open(&parts).identity().session_id;
    assert_eq!(id, session);
    let dir = Dir::new("private");
    for (names, chat) in [(false, false), (true, false), (false, true), (true, true)] {
        let options = ExportOptions {
            names,
            chat,
            ..whole(&[100_000])
        };
        let out = dir.0.join(format!("{names}-{chat}"));
        write(&parts, &options, &out).unwrap();
        let mut text = String::new();
        for file in std::fs::read_dir(&out).unwrap() {
            text += &std::fs::read_to_string(file.unwrap().path()).unwrap();
        }
        for name in ["Ada", "Björn", "Chen", "Dana"] {
            assert_eq!(text.contains(name), names, "{name}");
        }
        assert_eq!(text.contains("good luck"), chat);
        for private in [
            "90001001".to_owned(),
            "account".to_owned(),
            "session".to_owned(),
            id.to_string(),
            format!("{id:x}"),
            dir.0.to_string_lossy().into_owned(),
        ] {
            assert!(!text.contains(&private), "{private}");
        }
    }
}

#[test]
fn a_selection_keeps_the_ids_of_a_whole_export() {
    let parts = demo::parts();
    let everything = Tables::new(&parts, &whole(&[100_000]));
    // Events have the same numbers without the mission and the other collections.
    let one = |collection: Collection| ExportOptions {
        collections: [collection].into(),
        ..ExportOptions::default()
    };
    for collection in Collection::ALL.iter().copied().filter(|c| !c.is_sampled()) {
        let alone = Tables::new(&parts, &one(collection));
        let name = collection.name();
        assert_eq!(alone.0.len(), 1);
        assert_eq!(alone.0[name], everything.0[name], "{name}");
    }
    // Of slot 1, which had two vehicles.
    let options = ExportOptions {
        players: [PlayerSlot(1)].into(),
        ..whole(&[100_000])
    };
    let of_player = Tables::new(&parts, &options);
    assert_eq!(of_player.get("players", &["player"]), ["1#0"]);
    assert_eq!(of_player.get("vehicles", &["vehicle"]).len(), 2);
    assert_eq!(of_player.get("results", &["player"]), ["1#0"]);
    assert_eq!(of_player.get("sampled_players", &["player"]), ["1#0"]);
    assert!(of_player.0["projectiles"].is_empty());
    assert_eq!(
        of_player.0["mission_events"],
        everything.0["mission_events"]
    );
    let has = |e: &&Value| {
        e["players"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["player"] == "1#0")
    };
    let expected: Vec<_> = everything.0["events"].iter().filter(has).cloned().collect();
    assert_eq!(of_player.0["events"], expected);
    assert!(!expected.is_empty());
    // Of the vehicle that was hit. The other rows name what is not included.
    let options = ExportOptions {
        vehicles: [EntityId(22 << 10)].into(),
        ..whole(&[100_000])
    };
    let of_vehicle = Tables::new(&parts, &options);
    assert_eq!(of_vehicle.get("vehicles", &["vehicle"]), ["22:0@3"]);
    assert_eq!(of_vehicle.get("players", &["player"]), ["2#0"]);
    let hits = of_vehicle.events("hit");
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0]["data"]["offender"]["vehicle"], "20:0@1");
    // What is not in the recording is an error and no empty export.
    for options in [
        ExportOptions {
            players: [PlayerSlot(77)].into(),
            ..ExportOptions::default()
        },
        ExportOptions {
            vehicles: [EntityId(77 << 10)].into(),
            ..ExportOptions::default()
        },
    ] {
        let dir = Dir::new(&format!("selection-{}", options.players.len()));
        let error = write(&parts, &options, &dir.0.join("out")).unwrap_err();
        assert!(matches!(error, ExportError::NothingSelected));
        assert!(dir.names().is_empty());
    }
}

#[test]
fn samples_are_what_the_time_queries_give() {
    let parts = demo::parts();
    let options = ExportOptions {
        samples: Samples {
            at: vec![7_500, 5_000],
            every: 50_000.try_into().ok(),
            from: 5_000,
            to: Some(300_000),
        },
        ..whole(&[])
    };
    let tables = Tables::new(&parts, &options);
    let times = tables.get("sample_times", &["sample_ms", "status"]);
    let expected = [5_000, 7_500, 55_000, 105_000, 155_000, 205_000, 255_000];
    let expected = expected.map(|ms| match ms {
        255_000 => format!("{ms} beyond_observed_time"),
        _ => format!("{ms} observed_prefix"),
    });
    assert_eq!(times, expected);
    let recording = open(&parts);
    let report: Report = reconstruct(&recording, options.reconstruction()).unwrap();
    for ms in [7_500, 105_000, 205_000] {
        let world = report.world_at(report.resolve(ms).state.unwrap()).unwrap();
        let mut found = tables.0["sampled_vehicles"]
            .iter()
            .filter(|v| v["sample_ms"] == ms);
        for (entity, vehicle) in world.vehicles() {
            let row = found.next().unwrap();
            assert_eq!(row["vehicle"], entity.episode.to_string());
            let sample = vehicle.motion().next();
            assert_eq!(
                row["packet"].as_u64(),
                sample.map(|s| s.at.stream_packet_index)
            );
            assert_eq!(
                row["age_ms"].as_u64(),
                sample.map(|s| u64::from(ms - s.time_ms().unwrap()))
            );
        }
        assert!(found.next().is_none());
    }
    // Without an end, samples go on to the last clock.
    let options = ExportOptions {
        samples: Samples {
            every: 100_000.try_into().ok(),
            ..Samples::default()
        },
        ..options
    };
    let tables = Tables::new(&parts, &options);
    assert_eq!(
        tables.get("sample_times", &["sample_ms"]),
        ["0", "100000", "200000"]
    );
    let recording = open(&parts);
    let combat = report.combat();
    let error = |samples| {
        let options = ExportOptions {
            samples,
            ..options.clone()
        };
        Exporter::new(&recording, &combat, &options).unwrap_err()
    };
    let too_many = Samples {
        every: 1.try_into().ok(),
        ..Samples::default()
    };
    assert!(matches!(error(too_many), ExportError::TooManySamples));
    let none = Samples {
        every: 10.try_into().ok(),
        from: 90,
        to: Some(20),
        ..Samples::default()
    };
    for samples in [Samples::default(), none] {
        assert!(matches!(error(samples), ExportError::NoSamples));
    }
}

#[test]
fn sampled_objectives_are_those_of_single_lookups() {
    for format in FORMATS {
        let head = |time| (ReplayHeaderInfo, Some(time), class_sync());
        let zones = |time, zones: &[Vec<u8>]| (Mpi, Some(time), replicas(zones));
        let parts = [
            (
                0,
                vec![
                    head(0),
                    zones(
                        10,
                        &[zone(0, 0, 1, 0, Some((0, 0))), zone(1, 1, 1, 0, None)],
                    ),
                    // Another kind of zone at the same index.
                    zones(20, &[zone(0, 2, 1, 0, None)]),
                    (Mpi, Some(30), mission_vars(5, 0, &[(2, &[1])])),
                    next(3),
                ],
            ),
            (
                3,
                vec![head(100), zones(110, &[zone(1, 2, 1, 0, None)]), end(200)],
            ),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let times = [5, 10, 20, 30, 100, 110];
        let options = ExportOptions {
            collections: [Collection::SampledMission].into(),
            samples: at(&times),
            ..ExportOptions::default()
        };
        let recording = open(&parts);
        let report = reconstruct(&recording, options.reconstruction()).unwrap();
        let mission = report.mission.as_ref().unwrap();
        let tables = Tables::new(&parts, &options);
        let fields = ["sample_ms", "objective", "kind", "value", "gap"];
        let rows = tables.get("sampled_mission", &fields);
        let owners = rows
            .iter()
            .filter(|r| r.contains("zone:") && !r.contains(" flags "));
        let owners = owners.filter(|r| !r.contains(" progress ") && !r.contains(" capturing "));
        let owners: Vec<_> = owners.map(String::as_str).collect();
        let mut expected = Vec::new();
        for time in times {
            let at = report.resolve(time).state.unwrap();
            for o in &mission.objectives {
                let id = format!("{time} zone:{}#{}", o.id.index, o.id.occurrence);
                expected.push(match mission.objective_at(o.id, at) {
                    Ok(state) => {
                        let owner = state.owner.unwrap().value;
                        let owner = owner.map_or("null".to_owned(), |team| team.0.to_string());
                        format!("{id} owner {owner} null")
                    }
                    Err(MissionGap::NotObserved) => format!("{id} null null not_observed"),
                    Err(MissionGap::Replaced) => format!("{id} null null replaced"),
                    Err(MissionGap::MissingPart) => format!("{id} null null missing_part"),
                    Err(MissionGap::Ended) => format!("{id} null null ended"),
                    Err(gap) => panic!("{gap:?}"),
                });
            }
        }
        assert_eq!(owners, expected);
        for gap in ["not_observed", "replaced", "missing_part"] {
            assert!(owners.iter().any(|row| row.ends_with(gap)), "{gap}");
        }
    }
}

#[test]
fn vehicle_states_have_a_row_for_each_value() {
    let states = |keep: usize| {
        let gun = |ms, seq, rounds: &[u16]| {
            let loads: [LoadWords<'_>; 2] = [Some((0x10, [1.0, 7.5], rounds)), None];
            (Mpi, Some(ms), ground_loads(FORMAT_18C37, seq, &loads))
        };
        let ecs = |ms, data| (Ecs, Some(ms), data);
        let mpi = |ms, data| (Mpi, Some(ms), data);
        let parts = server(
            FORMAT_18C37,
            vec![
                (ReplayHeaderInfo, Some(0), class_sync()),
                ecs(10, create(A, true, 7, 3, 3)),
                ecs(20, create(B, false, 8, 4, 3)),
                gun(1000, 1, &[20, 0xffff]),
                gun(1500, 2, &[20, 0xffff]),
                mpi(1600, crew(A, 1, &[(0, false, -1.0), (255, true, 9.0)])),
                mpi(1700, rearm(A, 0.1)),
                mpi(1750, rearm(A, 0.0)),
                ecs(2000, repair_sync(A, -1.0, 1.0)),
                ecs(3000, part_restored(A, 4, 217, 1.0)),
                ecs(3000, repair_sync(A, -1.0, -1.0)),
                ecs(4000, extinguish_sync(A, [5.0, 2.0, -1.0], 2)),
                ecs(5000, extinguish_sync(A, [-1.0, -1.0, -1.0], 2)),
                ecs(6000, stowage_sync(B, &[None], &[Some((3, None)), None])),
                end(9000),
            ],
        );
        let options = ExportOptions {
            collections: [Collection::Vehicles, Collection::VehicleStates].into(),
            ..ExportOptions::default()
        };
        let recording = open(&parts);
        let keep = Options {
            max_vehicle_states: keep,
            ..options.reconstruction()
        };
        let report = reconstruct(&recording, keep.clone()).unwrap();
        let combat = report.combat();
        let dir = Dir::new(&format!("states-{}", keep.max_vehicle_states));
        let out = dir.0.join("out");
        let exporter = Exporter::new(&recording, &combat, &options).unwrap();
        let written = exporter.write_dir(&out).unwrap();
        let sources = manifest(&out)["reconstruction"]["sources"].clone();
        (Tables::of(&parts, &options, keep), written, sources)
    };
    let (tables, written, sources) = states(1000);
    assert!(written.complete);
    assert_eq!(sources["vehicle_states"]["omitted"], 0);
    let rows = tables.get(
        "vehicle_states",
        &["vehicle", "kind", "first.time_ms", "last.time_ms"],
    );
    let expected = [
        "20:0@1 load 1000 1500",
        "20:0@1 repair 2000 2000",
        "20:0@1 repair 3000 3000",
        "20:0@1 repair_end 3000 3000",
        "20:0@1 part_restored 3000 3000",
        "20:0@1 replenishment 1700 1700",
        "20:0@1 replenishment 1750 1750",
        "20:0@1 crew 1600 1600",
        "20:0@1 extinguisher 4000 4000",
        "20:0@1 extinguisher 5000 5000",
        "20:0@1 extinguishing_end 5000 5000",
        "21:0@2 stowage 6000 6000",
    ];
    assert_eq!(rows, expected);
    let data = |i: usize| tables.0["vehicle_states"][i]["data"].clone();
    // A set without a limit has no number, so neither has the sum.
    let load = data(0);
    assert_eq!(
        (&load["turret_slot"], &load["next_bullet_set"]),
        (&0.into(), &1.into())
    );
    assert!(load["rounds"].is_null() && load["weapon_position"].is_null());
    assert_eq!(load["by_set"], serde_json::json!([20, null]));
    assert_eq!(
        data(3),
        serde_json::json!({"completed": true, "restored_parts": 1})
    );
    assert_eq!(
        (&data(5)["weapons"], &data(5)["end"]),
        (&"bullet".into(), &"ran_out".into())
    );
    assert!(data(6)["seconds"].is_null() && data(6)["end"].is_null());
    let members = &data(7)["members"];
    assert_eq!(members[0]["replacement_seconds"], Value::Null);
    assert_eq!(members[1]["occupant"], Value::Null);
    assert_eq!(members[1]["replacement_seconds"], 9.0);
    assert_eq!(data(10)["completed"], false);
    assert_eq!(
        data(11),
        serde_json::json!({"timer_seconds": [null], "places": [{"raw_kind": 3, "amount": null}, null]})
    );

    let (tables, written, sources) = states(2);
    let truncated = written.files.iter().filter(|f| f.truncated).map(|f| f.name);
    assert_eq!(truncated.collect::<Vec<_>>(), ["vehicle_states"]);
    assert!(!written.complete);
    assert_eq!(tables.0["vehicle_states"].len(), 2);
    assert_eq!(sources["vehicle_states"]["ended_ms"], 1700);
}

#[test]
fn a_report_without_the_data_is_an_error() {
    let parts = demo::parts();
    let recording = open(&parts);
    let options = whole(&[1_000]);
    let only_one_vehicle = Options {
        track_entities: Some([A].into()),
        ..options.reconstruction()
    };
    for (keep, lacking) in [
        (Options::default(), Collection::Players),
        (only_one_vehicle, Collection::Movement),
        (
            Options {
                max_vehicle_states: 0,
                ..options.reconstruction()
            },
            Collection::VehicleStates,
        ),
    ] {
        let report = reconstruct(&recording, keep).unwrap();
        let combat = report.combat();
        let error = Exporter::new(&recording, &combat, &options).unwrap_err();
        assert!(
            matches!(error, ExportError::NotReconstructed(c) if c == lacking),
            "{error}"
        );
    }
}

#[test]
fn a_failed_export_leaves_nothing_and_nothing_is_replaced() {
    let parts = demo::parts();
    let dir = Dir::new("failure");
    let options = ExportOptions {
        csv: true,
        ..whole(&[1_000])
    };
    let out = dir.0.join("out");
    let needed = {
        let written = write(&parts, &options, &out).unwrap();
        assert!(written.complete);
        let files = std::fs::read_dir(&out).unwrap();
        let sizes = files.map(|f| f.unwrap().metadata().unwrap().len());
        sizes.sum::<u64>()
    };
    assert_eq!(dir.names(), ["out".to_owned()].into());

    // An existing directory, file or partial directory stays as it is.
    std::fs::write(out.join("mine"), "x").unwrap();
    let error = write(&parts, &options, &out).unwrap_err();
    assert!(matches!(error, ExportError::Exists));
    assert!(out.join("mine").exists());
    let file = dir.0.join("file");
    std::fs::write(&file, "x").unwrap();
    assert!(matches!(
        write(&parts, &options, &file),
        Err(ExportError::Exists)
    ));
    std::fs::create_dir(dir.0.join("new.partial")).unwrap();
    std::fs::write(dir.0.join("new.partial/mine"), "x").unwrap();
    let error = write(&parts, &options, &dir.0.join("new")).unwrap_err();
    assert!(matches!(error, ExportError::PartialExists));
    assert!(dir.0.join("new.partial/mine").exists());
    #[cfg(unix)]
    {
        let link = dir.0.join("link");
        std::os::unix::fs::symlink("nowhere", &link).unwrap();
        assert!(matches!(
            write(&parts, &options, &link),
            Err(ExportError::Exists)
        ));
    }
    let before = dir.names();

    // The limit covers all files, to the byte.
    for (max_bytes, fits) in [
        (0, false),
        (100, false),
        (needed - 1, false),
        (needed, true),
    ] {
        let options = ExportOptions {
            max_bytes,
            ..options.clone()
        };
        let small = dir.0.join("small");
        match write(&parts, &options, &small) {
            Ok(_) => assert!(fits),
            Err(error) => {
                assert!(!fits);
                assert!(matches!(error, ExportError::TooLarge { max_bytes: m } if m == max_bytes));
                assert_eq!(dir.names(), before);
            }
        }
    }
    let nowhere = dir.0.join("no/such/out");
    assert!(matches!(
        write(&parts, &options, &nowhere),
        Err(ExportError::Io(_))
    ));
}

#[test]
fn an_orientation_that_is_not_finite_gives_no_direction() {
    for format in FORMATS {
        let record = |ms, x| (Mpi, Some(ms), exact_ground(format, [x, 0.0, 0.0, 1.0]));
        let packets = vec![
            (Ecs, Some(10), create(A, true, 7, 3, 3)),
            record(20, 0.0),
            record(30, f32::NAN),
            end(40),
        ];
        let options = ExportOptions {
            collections: [Collection::TurretAngles, Collection::Movement].into(),
            ..ExportOptions::default()
        };
        let tables = Tables::new(&server(format, packets), &options);
        let turrets = &tables.0["turret_angles"];
        assert_eq!(turrets.len(), 2);
        assert!(turrets[0]["direction_x"].is_number() && turrets[0]["invalid"].is_null());
        assert!(turrets[1]["direction_x"].is_null());
        assert_eq!(turrets[1]["invalid"], "direction");
        assert_eq!(
            tables.get("movement", &["qx", "invalid"]),
            ["0.0 null", "null orientation"]
        );
    }
}

#[test]
fn an_entity_that_is_no_vehicle_is_not_named_as_one() {
    const OTHER: EntityId = EntityId(31 << 10);
    for format in FORMATS {
        let parts = server(
            format,
            vec![
                (ReplayHeaderInfo, Some(0), class_sync()),
                (Ecs, Some(10), create(A, true, 7, 3, 0)),
                (
                    Ecs,
                    Some(20),
                    create_rocket(SHOT, true, A, 8, false, [1.0; 3]),
                ),
                (Mpi, Some(25), owned(4, OTHER)),
                // A projectile as the player's vehicle, a victim and a launcher.
                (Mpi, Some(30), owned(3, SHOT)),
                (Mpi, Some(40), unit_dead(SHOT)),
                (
                    Ecs,
                    Some(50),
                    create_rocket(OTHER, false, SHOT, 8, false, [1.0; 3]),
                ),
                end(60),
            ],
        );
        let tables = Tables::new(&parts, &whole(&[55]));
        assert_references(&tables);
        assert_eq!(
            tables.get(
                "projectiles",
                &["launcher.entity", "launcher.vehicle", "launcher.gap"]
            ),
            ["20:0 20:0@1 null", "30:0 null not_identified"]
        );
        let dead = &tables.events("unit_dead")[0];
        assert_eq!(dead["data"]["target"]["entity"], "30:0");
        assert_eq!(dead["data"]["target"]["gap"], "not_identified");
        assert_eq!(dead["vehicles"], serde_json::json!([]));
        // Before and at the creation.
        assert_eq!(tables.events("owned_unit_bound").len(), 1);
        let reference = &tables.events("owned_unit_bound")[0]["data"];
        assert_eq!(reference["entity"], "31:0");
        assert!(reference["vehicle"].is_null());
        let reference = &tables.events("owned_unit_observed")[1]["data"];
        assert_eq!(
            (&reference["entity"], &reference["vehicle"]),
            (&"30:0".into(), &Value::Null)
        );
    }
}

#[test]
fn a_vehicle_beyond_the_limit_truncates_what_names_it() {
    let packets = vec![
        (Ecs, Some(10), create(A, true, 7, 3, 0)),
        (Ecs, Some(20), destroy(A)),
        (Ecs, Some(30), create(A, false, 7, 3, 0)),
        (Mpi, Some(40), unit_dead(A)),
        end(50),
    ];
    let parts = server(FORMAT_18C37, packets);
    let recording = open(&parts);
    let options = ExportOptions {
        collections: [Collection::Events, Collection::TurretAngles].into(),
        ..ExportOptions::default()
    };
    let keep = Options {
        max_entities: 1,
        ..options.reconstruction()
    };
    let report = reconstruct(&recording, keep).unwrap();
    let combat = report.combat();
    let dir = Dir::new("vehicles");
    let out = dir.0.join("out");
    let exporter = Exporter::new(&recording, &combat, &options).unwrap();
    let written = exporter.write_dir(&out).unwrap();
    assert!(written.files.iter().all(|f| f.truncated) && !written.complete);
    assert_eq!(
        manifest(&out)["reconstruction"]["sources"]["vehicles"]["omitted"],
        1
    );
}

/// Limits inside the timeline do not end it.
/// The place of the first entry of a list that a predicate accepts.
fn place<T>(list: &[T], is: impl Fn(&T) -> bool) -> usize {
    list.iter().position(is).unwrap()
}

#[test]
fn a_selection_that_a_limit_can_change_is_truncated() {
    let parts = demo::parts();
    let recording = open(&parts);
    let options = ExportOptions {
        collections: [Collection::Movement, Collection::MissionEvents].into(),
        vehicles: [EntityId(22 << 10)].into(),
        ..ExportOptions::default()
    };
    let truncated = |keep: Options| {
        let report = reconstruct(&recording, keep).unwrap();
        let combat = report.combat();
        let dir = Dir::new("selection");
        let exporter = Exporter::new(&recording, &combat, &options).unwrap();
        let written = exporter.write_dir(dir.0.join("out")).unwrap();
        let files = written.files.iter().map(|f| (f.name, f.truncated));
        (files.collect::<Vec<_>>(), written.complete)
    };
    let files = |movement| vec![("movement", movement), ("mission_events", false)];
    let keep = options.reconstruction();
    assert_eq!(truncated(keep.clone()), (files(false), true));
    // Another player or vehicle could belong to it.
    let few = |keep| Options {
        max_timeline_events: 5,
        ..keep
    };
    assert_eq!(truncated(few(keep.clone())), (files(true), false));

    // Without the timeline, no player is known.
    let none = Options {
        max_timeline_events: 0,
        ..keep
    };
    let report = reconstruct(&recording, none).unwrap();
    let combat = report.combat();
    let named_later = ExportOptions {
        collections: BTreeSet::new(),
        ..options.clone()
    };
    for options in [&options, &named_later] {
        let error = Exporter::new(&recording, &combat, options).unwrap_err();
        assert!(matches!(error, ExportError::NotReconstructed(_)));
    }
}

#[test]
fn a_last_value_that_a_limit_can_have_left_out_is_not_known() {
    let parts = demo::parts();
    let options = whole(&[]);
    let options = ExportOptions {
        collections: [Collection::Players, Collection::Vehicles].into(),
        ..options
    };
    let keep = options.reconstruction();
    let report = reconstruct(&open(&parts), keep.clone()).unwrap();
    // Before the bot flag of slot 1 changes, and before vehicle 22:0 dies.
    let timeline = &report.timeline.as_ref().unwrap().events;
    let few = Options {
        max_timeline_events: place(timeline, |e| {
            e.time_ms() == Some(3_000) && matches!(e.kind, GameplayKind::BotFlag { .. })
        }),
        max_events: place(
            &report.events,
            |e| matches!(e.value, EventKind::VehicleDied { episode, .. } if episode.entity == EntityId(22 << 10)),
        ),
        ..keep.clone()
    };
    let last = |keep| {
        let tables = Tables::of(&parts, &options, keep);
        let flags = tables.get("players", &["player", "last_bot_flag"]);
        let states = tables.get("vehicles", &["entity", "last_state"]);
        (flags[1].clone(), states[2].clone())
    };
    assert_eq!(last(keep), ("1#0 false".into(), "22:0 alive".into()));
    assert_eq!(last(few), ("1#0 null".into(), "22:0 null".into()));
}

#[test]
fn a_repeat_that_was_not_recognized_truncates_the_events() {
    let mut packets = vec![(Ecs, Some(10), create(A, true, 7, 3, 0))];
    let awards = (0..=wrpl_reconstruct::timeline::REPEAT_WINDOW_MESSAGES as i32).chain([4096]);
    packets.extend(awards.map(|n| (Mpi, Some(20), award(3, b"a", n, 0, 0))));
    packets.push(end(30));
    let dir = Dir::new("repeats");
    let options = ExportOptions::default();
    let written = write(&server(FORMAT_18C37, packets), &options, &dir.0.join("out")).unwrap();
    let truncated = written.files.iter().filter(|f| f.truncated).map(|f| f.name);
    assert_eq!(truncated.collect::<Vec<_>>(), ["projectiles", "events"]);
    assert!(!written.complete);
}

#[test]
fn a_seek_entry_is_never_complete() {
    for format in FORMATS {
        let parts = [
            (0, vec![(Ecs, Some(10), create(A, true, 7, 3, 0)), next(1)]),
            (1, vec![(Mpi, Some(20), status(A, 0)), next(3)]),
            (
                2,
                vec![
                    (Mpi, Some(30), owned(3, A)),
                    (Mpi, Some(30), status(A, 0)),
                    next(3),
                ],
            ),
            (3, vec![(Ecs, Some(40), create(B, false, 8, 3, 0)), end(50)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = open(&parts);
        let options = whole(&[20, 35, 45]);
        let report = reconstruct_from_seek(&recording, 2, options.reconstruction()).unwrap();
        let combat = report.combat();
        let dir = Dir::new(&format!("seek-{format}"));
        let out = dir.0.join("out");
        let exporter = Exporter::new(&recording, &combat, &options).unwrap();
        assert!(!exporter.write_dir(&out).unwrap().complete);
        let manifest = manifest(&out);
        assert_eq!(manifest["reconstruction"]["entry"], "seek");
        assert_eq!(manifest["reconstruction"]["entry_part"], 2);
        let times = std::fs::read_to_string(out.join("sample_times.jsonl")).unwrap();
        assert!(
            times
                .lines()
                .next()
                .unwrap()
                .contains("\"status\":\"before_entry\"")
        );
        assert!(
            times
                .lines()
                .nth(1)
                .unwrap()
                .contains("\"since_seek_entry\",\"scope_part\":2")
        );
    }
}

#[test]
fn damaged_and_unnamed_results_are_told_apart() {
    let dir = Dir::new("results");
    let packets = vec![(Mpi, Some(10), named(3, 1001, b"", 1)), end(20)];
    let bare = part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets);
    let rows = results_blk(&[("1001", &[("kills", 1)]), ("7", &[])]);
    let whole = with_results(bare.clone(), &rows);
    let damaged = with_results(bare.clone(), &rows[..rows.len() / 2]);
    let options = ExportOptions {
        names: true,
        ..ExportOptions::default()
    };
    for (name, part, complete, readable) in [
        ("none", bare, true, true),
        ("whole", whole.clone(), true, true),
        ("damaged", damaged, false, false),
    ] {
        let out = dir.0.join(name);
        assert_eq!(
            write(&[part], &options, &out).unwrap().complete,
            complete,
            "{name}"
        );
        let manifest = manifest(&out);
        assert_eq!(manifest["results_readable"], readable);
        assert_eq!(manifest["results"].is_object(), name == "whole");
    }
    let tables = Tables::new(&[whole], &options);
    // A row without a value and without a player is a row, and an empty name is a name.
    assert_eq!(
        tables.get("results", &["row", "player", "values"]),
        ["0 3#0 {kills:1}", "1 null {}"]
    );
    assert_eq!(tables.0["players"][0]["name"], "");
}

#[test]
fn only_the_last_account_at_the_recorders_slot_is_the_recorder() {
    let packets = vec![
        (Mpi, Some(10), named(3, 1001, b"a", 0)),
        (Mpi, Some(10), named(4, 1003, b"c", 0)),
        (Mpi, Some(20), named(3, 1002, b"b", 0)),
        end(30),
    ];
    let parts = [part(FORMAT_18C37, 0, 3, packets)];
    let tables = Tables::new(&parts, &ExportOptions::default());
    assert_eq!(
        tables.get("players", &["player", "is_recorder"]),
        ["3#0 false", "3#1 true", "4#0 false"]
    );
}

#[test]
fn a_report_of_another_recording_is_refused() {
    let parts = demo::parts();
    let mut other = parts.clone();
    for part in &mut other {
        part[732] = 1; // the session
    }
    let options = ExportOptions::default();
    let recording = open(&parts);
    let report = reconstruct(&recording, options.reconstruction()).unwrap();
    let combat = report.combat();
    let error = Exporter::new(&open(&other), &combat, &options).unwrap_err();
    assert!(matches!(error, ExportError::OtherRecording));
    // No name, account or session.
    let exporter = Exporter::new(&recording, &combat, &options).unwrap();
    let text = format!("{exporter:?}");
    assert!(
        !text.contains("report") && !text.contains("session"),
        "{text}"
    );
}

/// Fails after some bytes, as a full disk does.
struct Full(usize);

impl Write for Full {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0 == 0 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let n = bytes.len().min(self.0);
        self.0 -= n;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_write_error_is_reported_in_both_formats() {
    let parts = demo::parts();
    let options = whole(&[100_000]);
    let recording = open(&parts);
    let report = reconstruct(&recording, options.reconstruction()).unwrap();
    let combat = report.combat();
    let exporter = Exporter::new(&recording, &combat, &options).unwrap();
    for format in [Format::JsonLines, Format::Csv] {
        for room in [0, 10, 5_000] {
            let error = exporter
                .write(Collection::Movement, format, Full(room))
                .unwrap_err();
            let ExportError::Io(error) = error else {
                panic!("{error}");
            };
            assert_eq!(error.kind(), io::ErrorKind::StorageFull);
        }
    }
}

fn run(args: &[&str]) -> std::process::Output {
    let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_wrpl-export"));
    command.args(args).output().unwrap()
}

#[test]
fn the_program_says_whether_an_export_is_complete() {
    let dir = Dir::new("program");
    let path = |name: &str| dir.0.join(name).to_str().unwrap().to_owned();
    let mut inputs = Vec::new();
    for (i, bytes) in demo::parts().iter().enumerate() {
        inputs.push(path(&format!("{i}.wrpl")));
        std::fs::write(&inputs[i], bytes).unwrap();
    }
    let [first, last] = &inputs[..] else {
        panic!("{inputs:?}");
    };
    let code = |args: &[&str]| run(args).status.code().unwrap();
    let out = path("whole");
    assert_eq!(
        code(&["--all", "--csv", "--every", "60000", &out, last, first]),
        0
    );
    let files = manifest(&dir.0.join("whole"));
    let files = files["collections"].as_array().unwrap();
    assert_eq!(files.len(), Collection::ALL.len());
    for file in files {
        let bytes = dir.0.join("whole").join(file["file"].as_str().unwrap());
        assert_eq!(
            bytes.metadata().unwrap().len(),
            file["bytes"].as_u64().unwrap()
        );
    }
    // Not again into the same place, and without its path.
    let again = run(&[&out, first, last]);
    assert_eq!(again.status.code(), Some(1));
    let message = String::from_utf8(again.stderr).unwrap();
    assert_eq!(message, "wrpl-export: the destination already exists\n");
    // The last part is missing.
    assert_eq!(code(&["--only", "events,players", &path("cut"), first]), 3);
    assert_eq!(manifest(&dir.0.join("cut"))["complete"], false);
    assert_eq!(code(&["--max-mib", "0", &path("limit"), first, last]), 1);
    assert!(!dir.0.join("limit").exists() && !dir.0.join("limit.partial").exists());
    // Too little memory for the lists leaves an export that says so.
    let small = ["--retain-mib", "0", &path("small"), first, last];
    assert_eq!(code(&small), 3);
    let small = manifest(&dir.0.join("small"));
    let retained = &small["reconstruction"]["retained"];
    assert_eq!(retained["is_exhausted"], true);
    assert_eq!(
        (&retained["limit"], &retained["bytes"]),
        (&0.into(), &0.into())
    );
    assert_eq!(small["complete"], false);
    for wrong in [
        &["--only", "nothing", "out", "in"][..],
        &["--only", "sample_times", "out", "in"],
        &["--only", "events", "--all", "out", "in"],
        &["--from", "5", "out", "in"],
        &["--every", "0", "out", "in"],
        &["--every", "5", "--from", "9", "--to", "8", "out", "in"],
        &["--player", "2047", "out", "in"],
        &["--retain-mib", "many", "out", "in"],
        &["--what", "out", "in"],
        &["out"],
    ] {
        assert_eq!(code(wrong), 2, "{wrong:?}");
    }
    assert_eq!(code(&["--help"]), 0);
}

/// Both formats give the examples the same rows.
#[cfg(unix)]
#[test]
fn the_python_examples_read_both_formats() {
    let dir = Dir::new("python");
    let parts = demo::parts();
    let script = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/examples/export/read_export.py"
    );
    let read = |format: &str, args: &[&str]| {
        let mut command = std::process::Command::new("python3");
        let command = command.arg(script).arg(dir.0.join(format)).args(args);
        let output = command.output().expect("python3");
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(
            output.status.success() && error.is_empty(),
            "{args:?}: {error}"
        );
        String::from_utf8(output.stdout).unwrap()
    };
    for (format, csv) in [("jsonl", false), ("csv", true)] {
        let options = ExportOptions {
            csv,
            ..whole(&[1_000])
        };
        write(&parts, &options, &dir.0.join(format)).unwrap();
        let moved = read(format, &["movement"]);
        assert_eq!(moved.lines().count(), 5);
        assert!(moved.starts_with("20:0@1 aircraft: "), "{moved}");
        let kills = read(format, &["statistic", "0#0", "kills"]);
        assert_eq!(kills, "  0:01.1 0\n  1:02.1 1\n");
        let missiles = read(format, &["missiles"]);
        assert_eq!(
            missiles,
            "  3:22.0 40:0@2862 saclos from 23:0@4 player 3#0, 29 samples, hits: 20:0@1, end: explosion\n"
        );
        let events = read(format, &["events", "3#0"]);
        assert!(events.contains("  3:25.0 hit 3#0 hit_dealt\n"), "{events}");
        let plot = dir.0.join(format!("{format}.svg"));
        read(format, &["tickets", plot.to_str().unwrap()]);
        let plot = std::fs::read_to_string(plot).unwrap();
        assert_eq!(plot.matches("<polyline").count(), 2);
    }
    assert_eq!(read("csv", &["movement"]), read("jsonl", &["movement"]));
}
