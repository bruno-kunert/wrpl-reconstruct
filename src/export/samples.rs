//! The state at requested times.

use std::io::Write;

use serde::Serialize;

use super::rows::{PoseColumns, Scalar, team};
use super::value::{Check, carrier, entity_id, name, objective_id, player_id, provenance};
use super::{ExportError, Exporter, Rows};
use crate::mission::{Mission, MissionGap, Team};
use crate::{
    Association, Cutoff, Freshness, Moment, Observation, StateScope, WorldState, replay_time,
};

#[derive(Default, Serialize)]
struct TimeRow {
    sample_ms: u32,
    status: String,
    packet: Option<u64>,
    through_ms: Option<u32>,
    scope: Option<&'static str>,
    scope_part: Option<u16>,
    live_entities: Option<usize>,
    live_vehicles: Option<usize>,
    vehicles_alive: Option<usize>,
    vehicles_dead: Option<usize>,
    vehicles_without_state: Option<usize>,
}

#[derive(Default, Serialize)]
struct VehicleRow {
    sample_ms: u32,
    vehicle: String,
    owner_slot: Option<i32>,
    current_claim: Option<String>,
    state: Option<String>,
    state_packet: Option<u64>,
    state_age_ms: Option<u32>,
    carrier: Option<&'static str>,
    packet: Option<u64>,
    time_ms: Option<u32>,
    age_ms: Option<u32>,
    provenance: Option<&'static str>,
    frame: Option<&'static str>,
    x: Option<f32>,
    y: Option<f32>,
    z: Option<f32>,
    qx: Option<f32>,
    qy: Option<f32>,
    qz: Option<f32>,
    qw: Option<f32>,
    vx: Option<f32>,
    vy: Option<f32>,
    vz: Option<f32>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct PlayerRow {
    sample_ms: u32,
    slot: u16,
    player: Option<String>,
    player_gap: Option<String>,
    association: &'static str,
    vehicle: Option<String>,
    gap: Option<String>,
    reference: Option<String>,
    packet: u64,
    time_ms: Option<u32>,
    age_ms: Option<u32>,
    bot_flag: Option<bool>,
}

#[derive(Default, Serialize)]
struct MissionRow {
    sample_ms: u32,
    team: Option<u8>,
    objective: Option<String>,
    kind: Option<&'static str>,
    value: Option<Scalar>,
    packet: Option<u64>,
    time_ms: Option<u32>,
    age_ms: Option<u32>,
    gap: Option<String>,
}

/// 0 for a value recorded at the time, `None` for one without a clock.
fn age<T>(value: &Observation<T>, time_ms: u32) -> Option<u32> {
    match value.freshness(time_ms) {
        Freshness::AtCutoff => Some(0),
        Freshness::LastKnown { age_ms } => Some(age_ms),
        Freshness::Untimed => None,
    }
}

impl Exporter<'_> {
    /// Each requested time with the packet that names it.
    fn resolved(&self) -> impl Iterator<Item = Cutoff<Moment>> {
        self.times.iter().map(|&time| self.report.resolve(time))
    }

    /// Each requested time that has a state.
    fn states(&self) -> impl Iterator<Item = (u32, Moment, WorldState)> {
        self.resolved().filter_map(|sample| {
            let at = sample.state?;
            let world = self.report.world_at(at).ok()?;
            Some((sample.requested_ms, at, world))
        })
    }

    pub(super) fn sample_times<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<TimeRow>()?;
        for sample in self.resolved() {
            let mut row = TimeRow {
                sample_ms: sample.requested_ms,
                status: name(sample.status),
                ..TimeRow::default()
            };
            if let Some(at) = sample.state
                && let Ok(world) = self.report.world_at(at)
            {
                let summary = world.summary;
                let (scope, part) = match summary.scope {
                    StateScope::FromStart => ("from_start", None),
                    StateScope::SinceSeekEntry { anchor_part } => {
                        ("since_seek_entry", Some(anchor_part))
                    }
                    StateScope::SinceMissingPart { part } => ("since_missing_part", Some(part)),
                };
                row = TimeRow {
                    packet: match at {
                        Moment::Packet(packet) => Some(packet),
                        Moment::Time(_) => None,
                    },
                    through_ms: summary.through_ms,
                    scope: Some(scope),
                    scope_part: part,
                    live_entities: Some(summary.live_entities),
                    live_vehicles: Some(summary.live_vehicles),
                    vehicles_alive: Some(summary.vehicles_alive),
                    vehicles_dead: Some(summary.vehicles_dead),
                    vehicles_without_state: Some(summary.vehicles_without_state),
                    ..row
                };
            }
            rows.push(&row)?;
        }
        Ok(())
    }

    pub(super) fn sampled_vehicles<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<VehicleRow>()?;
        for (sample_ms, _, world) in self.states() {
            let vehicles = world.vehicles();
            for (entity, vehicle) in vehicles.filter(|(e, _)| self.has_vehicle(e.episode)) {
                let row = || VehicleRow {
                    sample_ms,
                    vehicle: entity.episode.to_string(),
                    owner_slot: vehicle.owner_slot.map(|o| o.value),
                    current_claim: entity.current_claim.map(name),
                    state: vehicle.state.map(|s| name(s.value)),
                    state_packet: vehicle.state.map(|s| s.at.stream_packet_index),
                    state_age_ms: vehicle.state.and_then(|s| age(&s, sample_ms)),
                    ..VehicleRow::default()
                };
                let mut has_moved = false;
                for sample in vehicle.motion() {
                    has_moved = true;
                    let mut check = Check::default();
                    let pose = PoseColumns::new(&sample.value, &mut check);
                    rows.push(&VehicleRow {
                        carrier: Some(carrier(&sample.value)),
                        packet: Some(sample.at.stream_packet_index),
                        time_ms: sample.time_ms(),
                        age_ms: age(&sample, sample_ms),
                        provenance: Some(provenance(sample.provenance)),
                        frame: Some(pose.frame),
                        x: pose.position[0],
                        y: pose.position[1],
                        z: pose.position[2],
                        qx: pose.orientation[0],
                        qy: pose.orientation[1],
                        qz: pose.orientation[2],
                        qw: pose.orientation[3],
                        vx: pose.velocity[0],
                        vy: pose.velocity[1],
                        vz: pose.velocity[2],
                        invalid: check.finish(),
                        ..row()
                    })?;
                }
                if !has_moved {
                    rows.push(&row())?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn sampled_players<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<PlayerRow>()?;
        let Some(players) = &self.players else {
            return Ok(());
        };
        for (sample_ms, at, world) in self.states() {
            for state in &world.players {
                let holder = players.at(state.slot, at);
                let bot_flag = holder.and_then(|p| p.bot_flag_at(at)).ok();
                let player = holder.map(|p| p.id);
                let is_selected = match player {
                    Ok(player) => self.has_player(player),
                    Err(_) => {
                        let slots = &self.options.players;
                        self.selection.is_none() || slots.contains(&state.slot)
                    }
                };
                if !is_selected {
                    continue;
                }
                let (association, vehicle, gap) = match state.association {
                    Association::Cleared => ("cleared", None, None),
                    Association::Resolved(v) => ("resolved", Some(v.to_string()), None),
                    Association::Unresolved(gap) => ("unresolved", None, Some(name(gap))),
                };
                let reference = state.owned_unit;
                rows.push(&PlayerRow {
                    sample_ms,
                    slot: state.slot.0,
                    player: player.ok().map(player_id),
                    player_gap: player.err().map(name),
                    association,
                    vehicle,
                    gap,
                    reference: (reference.value.0 != 0).then(|| entity_id(reference.value)),
                    packet: reference.at.stream_packet_index,
                    time_ms: reference.time_ms(),
                    age_ms: age(&reference, sample_ms),
                    bot_flag: bot_flag.map(|flag| flag.value),
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn sampled_mission<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<MissionRow>()?;
        let Some(mission) = &self.report.mission else {
            return Ok(());
        };
        for sample in self.resolved() {
            if let Some(at) = sample.state {
                for row in mission_rows(mission, sample.requested_ms, at) {
                    rows.push(&row)?;
                }
            }
        }
        Ok(())
    }
}

/// The values of the match, of both teams and of each objective, or the reason why
/// there are none.
fn mission_rows(mission: &Mission, sample_ms: u32, at: Moment) -> Vec<MissionRow> {
    let mut rows = Vec::new();
    let mut add = |subject: (Option<u8>, Option<String>), values: Result<Vec<_>, MissionGap>| {
        let (team, objective) = subject;
        let row = || MissionRow {
            sample_ms,
            team,
            objective: objective.clone(),
            ..MissionRow::default()
        };
        match values {
            Ok(values) => rows.extend(values.into_iter().flatten().map(
                |Observation { value, at, .. }: Observation<(&'static str, Option<Scalar>)>| {
                    MissionRow {
                        kind: Some(value.0),
                        value: value.1,
                        packet: Some(at.stream_packet_index),
                        time_ms: replay_time(at),
                        age_ms: age(&Observation::observed((), at), sample_ms),
                        ..row()
                    }
                },
            )),
            Err(gap) => rows.push(MissionRow {
                gap: Some(name(gap)),
                ..row()
            }),
        }
    };
    let integer = |v: i64| Some(Scalar::Integer(v));
    add(
        (None, None),
        mission.match_at(at).map(|state| {
            vec![
                state
                    .phase
                    .map(|o| o.map(|v| ("phase", Some(Scalar::Name(name(v)))))),
                state
                    .time_left
                    .map(|o| o.map(|v| ("time_left", integer(v.into())))),
            ]
        }),
    );
    for side in Team::BOTH {
        add(
            (Some(side.0), None),
            mission.team_at(side, at).map(|state| {
                vec![
                    state
                        .tickets
                        .map(|o| o.map(|v| ("tickets", integer(v.into())))),
                    state
                        .zone_score
                        .map(|o| o.map(|v| ("zone_score", integer(v.into())))),
                    state
                        .team_score
                        .map(|o| o.map(|v| ("team_score", Some(Scalar::Number(v))))),
                ]
            }),
        );
    }
    let states = mission.objectives_at(at);
    for (i, objective) in mission.objectives.iter().enumerate() {
        let state = states.as_ref().map_or_else(|&gap| Err(gap), |all| all[i]);
        add(
            (None, Some(objective_id(objective.id))),
            state.map(|state| {
                vec![
                    state.owner.map(|o| o.map(|v| ("owner", team(v)))),
                    state
                        .progress
                        .map(|o| o.map(|v| ("progress", integer(v.into())))),
                    state.capturing.map(|o| o.map(|v| ("capturing", team(v)))),
                    state
                        .integrity
                        .map(|o| o.map(|v| ("integrity", Some(Scalar::Number(v))))),
                    state
                        .flags
                        .map(|o| o.map(|v| ("flags", integer(v.0.into())))),
                    state
                        .active
                        .map(|o| o.map(|v| ("active", Some(Scalar::Bool(v))))),
                    state
                        .status
                        .map(|o| o.map(|v| ("status", Some(Scalar::Name(name(v)))))),
                ]
            }),
        );
    }
    rows
}
