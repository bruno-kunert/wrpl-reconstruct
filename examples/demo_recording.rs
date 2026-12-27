//! Writes a small synthetic recording to try the CLI and the other examples.
//!
//! Usage: `demo_recording OUT_DIR`
//! Players, vehicles and events are invented. Existing files are never
//! replaced.

#[path = "../tests/support/mod.rs"]
mod support;

use std::error::Error;
use std::f32::consts::TAU;
use std::fs::File;
use std::io::Write;
use std::path::PathBuf;

use support::*;
use wrpl_reconstruct::wrpl::ecs::EntityId;
use wrpl_reconstruct::wrpl::version::FORMAT_18C37;
use wrpl_reconstruct::wrpl::{PacketType, SERVER_PLAYER_NO};

const USAGE: &str = "usage: demo_recording OUT_DIR";

/// Header offsets of the level path and the mission name.
const LEVEL: usize = 8;
const MISSION: usize = 396;
/// The first part ends here.
const PART_END_MS: u32 = 120_000;
const END_MS: u32 = 240_000;

const NAMES: [&[u8]; 4] = [b"Ada", "Bj\u{f6}rn".as_bytes(), b"Chen", b"Dana"];

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let (Some(dir), None) = (args.next().map(PathBuf::from), args.next()) else {
        return Err(USAGE.into());
    };
    std::fs::create_dir_all(&dir)?;
    for (number, bytes) in parts().iter().enumerate() {
        let path = dir.join(format!("{number:04}.wrpl"));
        let mut file = File::create_new(&path)
            .map_err(|e| format!("cannot create {}: {e}", path.to_string_lossy()))?;
        file.write_all(bytes)?;
        println!("wrote {}", path.to_string_lossy());
    }
    Ok(())
}

/// One aircraft flying a circle, by unit index.
struct Flight {
    index: u16,
    from_ms: u32,
    to_ms: u32,
    centre: [f32; 2],
    radius: f32,
    /// Seconds per turn, negative for the other direction.
    period: f32,
}

impl Flight {
    fn position(&self, ms: u32) -> [f32; 3] {
        let (sin, cos) = (TAU * ms as f32 / 1000.0 / self.period).sin_cos();
        let [x, z] = self.centre;
        [x + self.radius * cos, 1200.0, z + self.radius * sin]
    }
}

/// Statistics of one player: score, kills, deaths and ground kills of units
/// without an owner.
#[derive(Clone, Copy, Default)]
struct Score([i32; 4]);

impl Score {
    fn vars(self, slot: u16) -> PlayerVars {
        let [score, kills, deaths, ai_ground] = self.0;
        let mut stat = [0; 24];
        (stat[0], stat[2], stat[7]) = (kills, deaths, ai_ground);
        PlayerVars {
            score: Some(score),
            stat: Some(stat),
            ..PlayerVars::new(slot)
        }
    }
}

/// The parts of the recording in order.
pub fn parts() -> Vec<Vec<u8>> {
    use PacketType::{AircraftSmall, Chat, Ecs, Mpi, ReplayHeaderInfo};
    let format = FORMAT_18C37;
    let [ada, bjorn, chen, dana, truck, second] =
        [20, 21, 22, 23, 24, 25].map(|index: u32| EntityId(index << 10));
    let fighter: Option<&[u8]> = Some(b"demo/fighter");
    let bomber: Option<&[u8]> = Some(b"demo/bomber");

    let mut packets: Vec<Packet> = vec![
        (ReplayHeaderInfo, Some(1_000), class_sync()),
        (Ecs, Some(1_000), create_model(ada, true, 1, 0, 0, fighter)),
        (
            Ecs,
            Some(1_000),
            create_model(bjorn, false, 2, 1, 0, bomber),
        ),
        (
            Ecs,
            Some(1_000),
            create_model(chen, false, 3, 2, 0, fighter),
        ),
        (Ecs, Some(1_000), create_model(dana, false, 4, 3, 0, bomber)),
        (
            Ecs,
            Some(1_000),
            create_model(truck, false, 5, -1, 4, Some(b"demo/truck")),
        ),
        (Mpi, Some(1_100), roster([ada, bjorn, chen, dana])),
        (Mpi, Some(1_200), status(truck, 0)),
    ];
    for unit in [ada, bjorn, chen, dana] {
        packets.push((Mpi, Some(5_000), status(unit, 0)));
        packets.push((Mpi, Some(5_000), respawn(unit)));
    }

    let healthy = [None; 6];
    let mut damaged = healthy;
    (damaged[1], damaged[2]) = (Some((9, 1)), Some((0, 2)));
    let hit_parts = [
        Hp::Unchanged,
        Hp::Damaged(Some(0xF000), Some(9)),
        Hp::Damaged(Some(0xA000), Some(0)),
    ];
    let mut scores = [Score::default(); 4];
    let mut score = |ms, slot: u16, add: [i32; 4]| {
        let total = &mut scores[usize::from(slot)];
        for (value, more) in total.0.iter_mut().zip(add) {
            *value += more;
        }
        (Mpi, Some(ms), players(&[total.vars(slot)]))
    };
    packets.extend([
        (Chat, Some(8_000), chat(b"Dana", b"good luck")),
        (Mpi, Some(20_000), compact(16, chen, 0, &healthy)),
        // One hit in two identical copies, then a health snapshot.
        (Mpi, Some(45_000), hit(chen, 1, 1, 45.0, 700, &hit_parts)),
        (Mpi, Some(45_000), hit(chen, 1, 1, 45.0, 700, &hit_parts)),
        (Ecs, Some(45_000), part_killed(chen, 2, 12, 0)),
        (Mpi, Some(45_000), damage_from(0, 3, 1, b"fighter")),
        (Mpi, Some(45_100), compact(16, chen, 0, &damaged)),
        // Chen is shot down and respawns in the same vehicle.
        (Mpi, Some(62_000), kill_by(0, 3, 1)),
        (Mpi, Some(62_000), unit_dead(chen)),
        (Mpi, Some(62_050), status(chen, 2)),
        score(62_100, 0, [100, 1, 0, 0]),
        score(62_100, 2, [0, 0, 1, 0]),
        (Mpi, Some(62_200), award(0, b"demo_first_kill", 1, 0, 0)),
        (Mpi, Some(63_000), unit_dead(chen)),
        (Mpi, Some(75_000), status(chen, 0)),
        (Mpi, Some(75_000), respawn(chen)),
        // A unit without an owner.
        (Mpi, Some(110_000), kill_by(3, 5, 4)),
        (Mpi, Some(110_000), unit_dead(truck)),
        (Mpi, Some(110_050), status(truck, 2)),
        score(110_100, 3, [40, 0, 0, 1]),
        (Chat, Some(112_000), chat(b"Ada", b"well flown")),
        // A crash without a credited player, then another vehicle.
        (Mpi, Some(130_000), kill_by(-1, 2, 0xFFFF)),
        (Mpi, Some(130_000), unit_dead(bjorn)),
        (Mpi, Some(130_050), status(bjorn, 3)),
        score(130_100, 1, [0, 0, 1, 0]),
        (
            Ecs,
            Some(140_000),
            create_model(second, false, 6, 1, 0, fighter),
        ),
        (Mpi, Some(140_000), status(second, 0)),
        (Mpi, Some(140_000), respawn(second)),
        (Mpi, Some(140_040), owned(1, second)),
        (Ecs, Some(150_000), destroy(bjorn)),
        (Mpi, Some(205_000), kill_by(3, 1, 4)),
        (Mpi, Some(205_000), unit_dead(ada)),
        (Mpi, Some(205_050), status(ada, 2)),
        score(205_100, 3, [100, 1, 0, 0]),
        score(205_100, 0, [0, 0, 1, 0]),
    ]);

    let flight = |index, from_ms, to_ms, centre, radius, period| Flight {
        index,
        from_ms,
        to_ms,
        centre,
        radius,
        period,
    };
    for f in [
        flight(1, 5_000, 210_000, [0.0, 0.0], 1500.0, 90.0),
        flight(2, 5_000, 130_000, [-1800.0, 900.0], 900.0, -75.0),
        flight(3, 5_000, 62_000, [1400.0, -600.0], 1100.0, -80.0),
        flight(3, 75_000, END_MS, [1600.0, -400.0], 1300.0, 85.0),
        flight(4, 5_000, END_MS, [500.0, 1500.0], 1200.0, 100.0),
        flight(6, 140_000, END_MS, [-900.0, -1200.0], 1000.0, 70.0),
    ] {
        for ms in (f.from_ms..=f.to_ms).step_by(1_000) {
            let sample = aircraft_at(format, f.index, f.position(ms));
            packets.push((AircraftSmall, Some(ms), sample));
        }
    }

    // Stable: records with one clock keep their order.
    packets.sort_by_key(|p| p.1);
    let split = packets.partition_point(|p| p.1 <= Some(PART_END_MS));
    let mut last = packets.split_off(split);
    // Each part of this format brings its own message classes.
    last.insert(0, (ReplayHeaderInfo, Some(PART_END_MS), class_sync()));
    packets.push(next(1));
    last.push(end(END_MS));
    let results = scores.map(|Score([score, kills, deaths, ai_ground])| {
        [
            ("score", score),
            ("kills", kills),
            ("deaths", deaths),
            ("aiGroundKills", ai_ground),
        ]
    });
    let accounts = ["1001", "1002", "1003", "1004"];
    let rows: Vec<(&str, &[(&str, i32)])> = accounts
        .into_iter()
        .zip(results.iter().map(|r| &r[..]))
        .collect();
    let last = part(format, 1, SERVER_PLAYER_NO, last);
    let mut parts = vec![
        part(format, 0, SERVER_PLAYER_NO, packets),
        with_results(last, &results_blk(&rows)),
    ];
    for bytes in &mut parts {
        for (offset, text) in [
            (LEVEL, &b"levels/demo.bin"[..]),
            (MISSION, b"demo_air_battle"),
        ] {
            bytes[offset..offset + text.len()].copy_from_slice(text);
        }
    }
    parts
}

/// The players with their name, team and first vehicle.
fn roster(vehicles: [EntityId; 4]) -> Vec<u8> {
    let vars = (0u16..).zip(NAMES).zip(vehicles);
    let vars: Vec<_> = vars
        .map(|((slot, name), vehicle)| PlayerVars {
            account: Some(1001 + i64::from(slot)),
            name,
            team: Some(1 + slot as u8 / 2),
            owned: Some(vehicle),
            ..Score::default().vars(slot)
        })
        .collect();
    players(&vars)
}
