//! Rounds, loading, repairs, crew and fires of every vehicle at a time.
//!
//! Usage: `vehicle_state [TIME_MS PART.wrpl...]`
//! Without arguments it reads a synthetic recording of one tank.

#[path = "../tests/support/mod.rs"]
mod support;

use std::error::Error;
use std::ffi::OsString;

use wrpl_reconstruct::vehicle_state::{Span, StateGap, VehicleHistory};
use wrpl_reconstruct::wrpl::recording::{PartSource, Recording};
use wrpl_reconstruct::wrpl::{Limits, PacketType, SERVER_PLAYER_NO, ecs::EntityId, version};
use wrpl_reconstruct::{Moment, Options, RecordingError, reconstruct, replay_time};

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    match &args[..] {
        [] => print(&Recording::open([&tank()[..]], Limits::default())?, 9_000),
        [time, parts @ ..] if !parts.is_empty() => {
            let time = time.to_str().and_then(|time| time.parse().ok());
            let time = time.ok_or("TIME_MS is a number")?;
            let recording = Recording::from_paths(parts, Limits::default())
                .map_err(|e| RecordingError::from(e).to_string())?;
            print(&recording, time)
        }
        _ => Err("usage: vehicle_state [TIME_MS PART.wrpl...]".into()),
    }
}

fn print<S: PartSource>(recording: &Recording<S>, time_ms: u32) -> Result<(), Box<dyn Error>> {
    let options = Options {
        max_vehicle_states: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(recording, options).map_err(|e| e.to_string())?;
    let states = report.vehicle_states.as_ref().ok_or("requested above")?;
    for vehicle in &states.vehicles {
        println!("vehicle {} at {time_ms} ms", vehicle.episode);
        print_vehicle(vehicle, time_ms);
    }
    if states.ended.is_some() || !report.reached_end() {
        println!("later records are missing");
    }
    Ok(())
}

fn print_vehicle(vehicle: &VehicleHistory, time_ms: u32) {
    let at = Moment::Time(time_ms);
    for weapon in &vehicle.weapons {
        let load = vehicle.load_at(weapon.weapon, at);
        show(&format!("{:?}", weapon.weapon), load, time_ms, |load| {
            let ready = load.loading.and_then(|l| l.remaining_seconds(time_ms));
            let rounds = load.rounds.map_or("no limit".to_owned(), |n| n.to_string());
            format!("{rounds} rounds, loaded in {ready:?} s")
        });
    }
    show("crew", vehicle.crew_at(at), time_ms, |crew| {
        let lost = crew.members.iter().filter(|m| m.incapacitated).count();
        format!("{} left, positions lost: {lost}", crew.alive)
    });
    show("fire", vehicle.fire_at(at), time_ms, |fire| {
        format!("burning parts: {}", fire.parts.len())
    });
    let extinguisher = vehicle.extinguisher_at(at);
    show("extinguishers", extinguisher, time_ms, |e| {
        format!("{} left", e.count)
    });
    // Whatever has no recorded end is left out. `None` is an end that does not tell.
    let ends = vehicle
        .repairs()
        .filter_map(|r| Some((r.end?, "repair", r.is_completed())));
    let used = vehicle.extinguishings();
    let used = used.filter_map(|e| Some((e.end?.first, "extinguishing", e.is_completed())));
    for (end, name, completed) in ends.chain(used) {
        if let Some(ms) = replay_time(end).filter(|&ms| ms <= time_ms) {
            println!("  {name} ended at {ms} ms, completed: {completed:?}");
        }
    }
}

/// The value with the age of its last record, or why there is none.
fn show<T>(
    name: &str,
    found: Result<&Span<T>, StateGap>,
    time_ms: u32,
    text: impl Fn(&T) -> String,
) {
    match found {
        Ok(span) => {
            let age = span.age_ms(time_ms).unwrap_or_default();
            println!("  {name}: {}, recorded {age} ms before", text(&span.value));
        }
        Err(gap) => println!("  {name}: not known, {gap:?}"),
    }
}

/// One tank that fires, burns, loses a crew member and repairs a part.
fn tank() -> Vec<u8> {
    use PacketType::{Ecs, Mpi, ReplayHeaderInfo};
    use support::*;
    let format = version::FORMAT_18C37;
    let tank = EntityId(20 << 10);
    let gun =
        |seq, seconds, rounds: &[u16]| ground_loads(format, seq, &[Some((0, seconds, rounds))]);
    let packets = vec![
        (ReplayHeaderInfo, Some(0), class_sync()),
        (Ecs, Some(100), create(tank, true, 7, 0, 3)),
        (Mpi, Some(200), gun(1, [0.0; 2], &[20, 10])),
        (Ecs, Some(200), extinguish_sync(tank, [-1.0; 3], 2)),
        (Mpi, Some(3_000), gun(2, [3.0, 9.5], &[19, 10])),
        (Ecs, Some(4_000), fire_sync(tank, true, &[5, 1, -1])),
        (
            Mpi,
            Some(4_000),
            crew(tank, 1, &[(0, false, -1.0), (1, true, 12.0)]),
        ),
        (Ecs, Some(5_000), extinguish_sync(tank, [5.0, 2.0, -1.0], 2)),
        (
            Ecs,
            Some(7_000),
            extinguish_sync(tank, [-1.0, -1.0, 22.0], 1),
        ),
        (Ecs, Some(7_000), fire_sync(tank, false, &[])),
        (Ecs, Some(7_500), repair_sync(tank, -1.0, 1.0)),
        (Ecs, Some(8_500), part_restored(tank, 5, 40, 1.0)),
        (Ecs, Some(8_500), repair_sync(tank, -1.0, -1.0)),
        end(10_000),
    ];
    part(format, 0, SERVER_PLAYER_NO, packets)
}
