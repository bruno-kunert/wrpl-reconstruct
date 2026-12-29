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
use wrpl_reconstruct::mission::WIN_AWARD;
use wrpl_reconstruct::wrpl::ecs::EntityId;
use wrpl_reconstruct::wrpl::version::FORMAT_18C37;
use wrpl_reconstruct::wrpl::{PacketType, SERVER_PLAYER_NO};

const USAGE: &str = "usage: demo_recording OUT_DIR";

/// Header offsets of the level path and the mission name.
const LEVEL: usize = 8;
const MISSION: usize = 396;
/// The first part ends here.
const PART_END_MS: u32 = 120_000;
/// Trigger of air-to-air missiles.
const AAM: u16 = 8;
/// Shape of a mission area.
const CYLINDER: u8 = 2;
/// Phases of the match.
const RESPAWN: u8 = 6;
const IN_FLIGHT: u8 = 7;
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

/// Statistics of one player: score, kills, deaths, ground kills of units
/// without an owner and captures.
#[derive(Clone, Copy, Default)]
struct Score([i32; 5]);

impl Score {
    fn vars(self, slot: u16) -> PlayerVars {
        let [score, kills, deaths, ai_ground, captures] = self.0;
        let mut stat = [0; 24];
        (stat[0], stat[2], stat[7], stat[11]) = (kills, deaths, ai_ground, captures);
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
    let [ada, bjorn, chen, dana, truck, second, missile] =
        [20, 21, 22, 23, 24, 25, 40].map(|index: u32| EntityId(index << 10));
    let fighter: Option<&[u8]> = Some(b"demo/fighter");
    let bomber: Option<&[u8]> = Some(b"demo/bomber");

    let flight = |index, from_ms, to_ms, centre, radius, period| Flight {
        index,
        from_ms,
        to_ms,
        centre,
        radius,
        period,
    };
    let flights = [
        flight(1, 5_000, 210_000, [0.0, 0.0], 1500.0, 90.0),
        flight(2, 5_000, 130_000, [-1800.0, 900.0], 900.0, -75.0),
        flight(3, 5_000, 62_000, [1400.0, -600.0], 1100.0, -80.0),
        flight(3, 75_000, END_MS, [1600.0, -400.0], 1300.0, 85.0),
        flight(4, 5_000, END_MS, [500.0, 1500.0], 1200.0, 100.0),
        flight(6, 140_000, END_MS, [-900.0, -1200.0], 1000.0, 70.0),
    ];
    // The course of a missile from Dana to Ada.
    let launch = flights[4].position(202_000);
    let target = flights[0].position(205_000);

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
        // Bjorn joins. Until then the game marks the slot as a bot.
        (Mpi, Some(3_000), {
            let flags = Some(1 << 27 | 1 << 6);
            players(&[PlayerVars {
                flags,
                ..PlayerVars::new(1)
            }])
        }),
        // A neutral zone on Ada's course, and the phase of the match.
        (
            Mpi,
            Some(1_000),
            replicas(&[
                zone(0, 0, 0, 0, Some((0, 0))),
                area(0, CYLINDER, 400.0, [1500.0, 0.0, 0.0], &[]),
            ]),
        ),
        (Mpi, Some(1_000), phase(RESPAWN)),
        (Mpi, Some(5_000), phase(IN_FLIGHT)),
        (Mpi, Some(6_000), tickets(1, 1_000)),
        (Mpi, Some(6_000), tickets(2, 1_000)),
        (Mpi, Some(62_500), tickets(2, 700)),
        (Mpi, Some(130_500), tickets(1, 600)),
        (Mpi, Some(205_500), tickets(1, 0)),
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
    // A round of Ada's gun, and the missile below. Only a round has a start.
    let round = Flown {
        explosion: false,
        direction: [0.8, 0.0, 0.6],
        speed: 610.0,
        travel: 742.0,
        shot: 731.0,
        start: [940.0, 4.0, 1201.5],
    };
    let burst = Flown {
        explosion: true,
        direction: [0.6, 0.0, -0.8],
        speed: 840.0,
        travel: 2_310.0,
        shot: 2_260.0,
        start: [2_000.0, 0.0, 1200.0],
    };
    let shell = hit_flown(chen, 1, 45.0, (700, 0), &hit_parts, round);
    let mut scores = [Score::default(); 4];
    let mut total = |slot: u16, add: [i32; 5]| {
        let total = &mut scores[usize::from(slot)];
        for (value, more) in total.0.iter_mut().zip(add) {
            *value += more;
        }
        total.vars(slot).object()
    };
    let score = |ms, total| (Mpi, Some(ms), reflect(&[total]));
    packets.extend([
        (Chat, Some(8_000), chat(b"Dana", b"good luck")),
        (Mpi, Some(20_000), compact(16, chen, 0, &healthy)),
        // One hit in two identical copies, then a health snapshot.
        (Mpi, Some(45_000), shell.clone()),
        (Mpi, Some(45_000), shell),
        (Ecs, Some(45_000), part_killed(chen, 2, 12, 0)),
        (Mpi, Some(45_000), damage_from(0, 3, 1, b"fighter")),
        (Mpi, Some(45_100), compact(16, chen, 0, &damaged)),
        // Chen is shot down and respawns in the same vehicle.
        (Mpi, Some(62_000), kill_by(0, 3, 1)),
        (Mpi, Some(62_000), unit_dead(chen)),
        (Mpi, Some(62_050), status(chen, 2)),
        score(62_100, total(0, [100, 1, 0, 0, 0])),
        score(62_100, total(2, [0, 0, 1, 0, 0])),
        (Mpi, Some(62_200), award(0, b"demo_first_kill", 1, 0, 0)),
        (Mpi, Some(63_000), unit_dead(chen)),
        (Mpi, Some(75_000), status(chen, 0)),
        (Mpi, Some(75_000), respawn(chen)),
        // The credit for a capture is in the packet that changes the owner.
        (
            Mpi,
            Some(90_000),
            reflect(&[captured(), total(0, [50, 0, 0, 0, 1])]),
        ),
        // A unit without an owner.
        (Mpi, Some(110_000), kill_by(3, 5, 4)),
        (Mpi, Some(110_000), unit_dead(truck)),
        (Mpi, Some(110_050), status(truck, 2)),
        score(110_100, total(3, [40, 0, 0, 1, 0])),
        (Chat, Some(112_000), chat(b"Ada", b"well flown")),
        // A crash without a credited player, then another vehicle.
        (Mpi, Some(130_000), kill_by(-1, 2, 0xFFFF)),
        (Mpi, Some(130_000), unit_dead(bjorn)),
        (Mpi, Some(130_050), status(bjorn, 3)),
        score(130_100, total(1, [0, 0, 1, 0, 0])),
        (
            Ecs,
            Some(140_000),
            create_model(second, false, 6, 1, 0, fighter),
        ),
        (Mpi, Some(140_000), status(second, 0)),
        (Mpi, Some(140_000), respawn(second)),
        (Mpi, Some(140_040), owned(1, second)),
        (Ecs, Some(150_000), destroy(bjorn)),
        // Dana's missile hits Ada. The kill message does not name it.
        (Ecs, Some(202_000), launch_shell(dana, AAM, 0, 202.0)),
        (Ecs, Some(202_020), {
            let state = rocket(dana, AAM, true, launch, 202.0 + 1.0 / 48.0);
            create_projectile(missile, true, &state)
        }),
        (
            Mpi,
            Some(205_000),
            hit_flown(ada, 4, 205.0, (missile.0, 9), &[Hp::Zero], burst),
        ),
        (Ecs, Some(205_000), explosion(ada, missile, target)),
        (Ecs, Some(205_020), destroy(missile)),
        (Mpi, Some(205_000), kill_by(3, 1, 4)),
        (Mpi, Some(205_000), unit_dead(ada)),
        (Mpi, Some(205_050), status(ada, 2)),
        score(205_100, total(3, [100, 1, 0, 0, 0])),
        score(205_100, total(0, [0, 0, 1, 0, 0])),
        (Mpi, Some(238_000), award(2, WIN_AWARD, 1, 0, 0)),
        (Mpi, Some(238_000), award(3, WIN_AWARD, 1, 0, 0)),
    ]);

    for tick in (9_698..9_840).step_by(5) {
        let ms = tick * 1000 / 48;
        let part = (ms - 202_000) as f32 / 3000.0;
        let position = std::array::from_fn(|i| launch[i] + part * (target[i] - launch[i]));
        let shot = Shot {
            entity: missile,
            tick: tick as i32,
            position,
            velocity: 0,
            heading: -(target[2] - launch[2]).atan2(target[0] - launch[0]),
            target: Some(flights[0].position(ms)),
        };
        packets.push((Mpi, Some(ms), projectile_sync(&[shot])));
    }
    for f in &flights {
        for ms in (f.from_ms..=f.to_ms).step_by(1_000) {
            let sample = aircraft_at(format, f.index, f.position(ms));
            packets.push((AircraftSmall, Some(ms), sample));
        }
    }
    // The clients of Ada and Chen send their aim, forward on the course. Bots have none.
    for (unit, f) in [(ada, &flights[0]), (chen, &flights[2])] {
        for ms in (f.from_ms..f.to_ms).step_by(125) {
            let [from, to] = [f.position(ms), f.position(ms + 1)];
            let (x, z) = (to[0] - from[0], to[2] - from[2]);
            let length = x.hypot(z);
            packets.push((Mpi, Some(ms), view(unit, [x / length, 0.0, z / length])));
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
    let results = scores.map(|Score([score, kills, deaths, ai_ground, captures])| {
        [
            ("score", score),
            ("kills", kills),
            ("deaths", deaths),
            ("aiGroundKills", ai_ground),
            ("captureZone", captures),
        ]
    });
    let accounts = ["90001001", "90001002", "90001003", "90001004"];
    let rows: Vec<(&str, &[(&str, i32)])> = accounts
        .into_iter()
        .zip(results.iter().map(|r| &r[..]))
        .collect();
    let last = part(format, 1, SERVER_PLAYER_NO, last);
    let mut parts = vec![
        part(format, 0, SERVER_PLAYER_NO, packets),
        with_results(last, &results_with_status(Some("success"), &rows)),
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

/// A phase of the match.
fn phase(state: u8) -> Vec<u8> {
    mission_vars(11, 1, &[(4, &[state])])
}

fn tickets(team: u16, left: u16) -> Vec<u8> {
    mission_vars(15, team, &[(3, &left.to_le_bytes())])
}

/// Zone 0 with team 1 as its owner.
fn captured() -> (Vec<u8>, Bits) {
    let zone = (5_u16 << 11).to_le_bytes().to_vec();
    let progress = -100_i8 as u8;
    (zone, fields(&[(2, &[1], 8), (67, &[progress], 8)]))
}

/// The players with their name, team and first vehicle.
fn roster(vehicles: [EntityId; 4]) -> Vec<u8> {
    let vars = (0u16..).zip(NAMES).zip(vehicles);
    let vars: Vec<_> = vars
        .map(|((slot, name), vehicle)| PlayerVars {
            account: Some(90_001_001 + i64::from(slot)),
            name,
            // Bit 7 is the bot flag. Dana is one all the time.
            flags: Some(u32::from(slot % 2 == 1) << 7),
            team: Some(1 + slot as u8 / 2),
            owned: Some(vehicle),
            ..Score::default().vars(slot)
        })
        .collect();
    players(&vars)
}
