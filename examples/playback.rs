//! One recording at many times: the world, a player with their vehicle, missiles
//! in flight and the mission.
//!
//! Usage: `playback SLOT SECONDS PART.wrpl...`
//! Prints the state every so many seconds. The recording is read once.

use std::error::Error;

use wrpl_reconstruct::mission::Team;
use wrpl_reconstruct::stats::Stat;
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Moment, Options, PlayerSlot, RecordingError, reconstruct};

const USAGE: &str = "usage: playback SLOT SECONDS PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let mut number = || args.next()?.to_str()?.parse::<u32>().ok();
    let slot = number().and_then(|slot| u16::try_from(slot).ok());
    let slot = PlayerSlot(slot.ok_or(USAGE)?);
    let every_ms = number()
        .and_then(|s| s.checked_mul(1000))
        .filter(|&ms| ms > 0);
    let every_ms = every_ms.ok_or(USAGE)?;
    if args.len() == 0 {
        return Err(USAGE.into());
    }
    let recording = Recording::from_paths(args, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    let options = Options {
        // Both are necessary for the world at any time.
        max_world_changes: 1_000_000,
        max_track_points: 10_000_000,
        max_timeline_events: 1_000_000,
        max_projectile_samples: 1_000_000,
        max_mission_events: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let combat = report.combat();
    let players = combat.players().ok_or("requested above")?;
    let projectiles = report.projectiles.as_ref().ok_or("requested above")?;
    let mission = report.mission.as_ref().ok_or("requested above")?;

    let last = report.final_state.summary.through_ms.unwrap_or(0);
    for time_ms in (0..=last).step_by(every_ms as usize) {
        // One packet for all lookups, so that they show the same moment.
        let resolved = report.resolve(time_ms);
        let Some(at @ Moment::Packet(packet)) = resolved.state else {
            println!("{time_ms:>8} ms  no state, {:?}", resolved.status);
            continue;
        };
        let world = report.world_at(at).map_err(|e| format!("{e:?}"))?;
        let (alive, dead) = (world.summary.vehicles_alive, world.summary.vehicles_dead);
        println!("{time_ms:>8} ms  {alive} vehicles alive, {dead} dead");

        match players.at(slot, at) {
            Ok(player) => {
                let kills = player
                    .statistic_at(Stat::Kills, at)
                    .map(|kills| kills.value);
                println!("  player {}: kills {kills:?}", player.id);
                if let Ok(Some(own)) = player.vehicle_at(at) {
                    let vehicle = report.vehicle_at(own.episode, at);
                    let vehicle = vehicle.map_err(|e| format!("{e:?}"))?;
                    // The latest sample of each carrier, however old it is.
                    for sample in vehicle.iter().flat_map(|vehicle| vehicle.motion()) {
                        let [x, y, z] = sample.value.pose().position;
                        let age = sample.freshness(time_ms);
                        println!("  in {} at ({x:.0}, {y:.0}, {z:.0}), {age:?}", own.episode);
                    }
                }
            }
            Err(gap) => println!("  player {}: {gap:?}", slot.0),
        }

        for missile in projectiles.list.iter().filter(|p| p.is_missile()) {
            let live = projectiles.at(missile.episode.entity, packet);
            if live.is_none_or(|live| live.episode != missile.episode) {
                continue;
            }
            let samples = &missile.samples;
            let next = samples.partition_point(|s| s.at.stream_packet_index <= packet);
            let latest = next.checked_sub(1).map(|i| samples[i].position);
            let [x, y, z] = latest.unwrap_or(missile.created.position);
            println!("  missile {} at ({x:.0}, {y:.0}, {z:.0})", missile.episode);
        }

        for team in Team::BOTH {
            if let Ok(state) = mission.team_at(team, at) {
                let tickets = state.tickets.map(|tickets| tickets.value);
                println!("  team {team}: tickets {tickets:?}");
            }
        }
        for objective in &mission.objectives {
            if let Ok(state) = mission.objective_at(objective.id, at)
                && let Some(owner) = state.owner.and_then(|owner| owner.value)
            {
                println!("  {} belongs to team {owner}", objective.id);
            }
        }
    }
    Ok(())
}
