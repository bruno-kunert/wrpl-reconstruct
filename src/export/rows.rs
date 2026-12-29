//! The collections of observations, players, vehicles, projectiles and the mission.

use std::collections::{BTreeMap, HashMap};
use std::io::Write;

use serde::Serialize;
use wrpl::recording::PacketProvenance;

use super::value::{
    Check, carrier, class_name, columns, entity_id, frame, name, objective_id, place, player_id,
    provenance, source,
};
use super::{ExportError, Exporter, Rows};
use crate::combat::{CombatKind, Launch, TurretLink};
use crate::mission::{AirfieldPlace, Area, Change, MissionEvent, ObjectiveKind, Team};
use crate::players::PlayerEvent;
use crate::projectiles::Projectile;
use crate::stats::Stat;
use crate::weapons::{Firing, TrackedObject, TurretSlot};
use crate::{Episode, EventKind, Motion, Observation, UnitState, replay_time};

/// The unit type whose turret slot 0 has an established world direction.
const TANK: u8 = 3;

/// Packet, part and time of a record.
pub(super) fn at(at: PacketProvenance) -> (u64, u16, Option<u32>) {
    (at.stream_packet_index, at.part_number, replay_time(at))
}

#[derive(Default, Serialize)]
struct PlayerRow {
    player: String,
    slot: u16,
    occupancy: u32,
    is_recorder: bool,
    team: Option<u8>,
    name: Option<String>,
    since_packet: Option<u64>,
    since_ms: Option<u32>,
    replaced_packet: Option<u64>,
    replaced_ms: Option<u32>,
    last_bot_flag: Option<bool>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct PlayerVehicleRow {
    player: String,
    vehicle: String,
    from_packet: u64,
    from_ms: Option<u32>,
    until_packet: Option<u64>,
    until_ms: Option<u32>,
}

#[derive(Default, Serialize)]
struct StatisticRow<'a> {
    player: &'a str,
    stat: &'a str,
    value: i32,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
}

#[derive(Serialize)]
struct ResultRow {
    row: usize,
    player: Option<String>,
    team: Option<i32>,
    values: BTreeMap<String, i32>,
}

#[derive(Default, Serialize)]
struct VehicleRow {
    vehicle: String,
    entity: String,
    unit_type: Option<u8>,
    model: Option<String>,
    owner_slot: Option<i32>,
    described_packet: u64,
    described_ms: Option<u32>,
    created_packet: u64,
    created_ms: Option<u32>,
    last_state: Option<String>,
    end: &'static str,
    end_packet: Option<u64>,
    end_ms: Option<u32>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct MovementRow<'a> {
    vehicle: &'a str,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    provenance: &'static str,
    carrier: &'static str,
    unit_index: u16,
    frame: &'static str,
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
    mission_seconds: Option<f32>,
    unit_version: Option<u8>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct TurretRow<'a> {
    vehicle: &'a str,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    provenance: &'static str,
    carrier: &'static str,
    unit_version: u8,
    turret_slot: usize,
    yaw_deg: f32,
    elevation_deg: f32,
    commanded_yaw_deg: f32,
    commanded_elevation_deg: f32,
    direction_x: Option<f32>,
    direction_y: Option<f32>,
    direction_z: Option<f32>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct ViewRow<'a> {
    vehicle: &'a str,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    camera_qx: Option<f32>,
    camera_qy: Option<f32>,
    camera_qz: Option<f32>,
    camera_qw: Option<f32>,
    offset_x: Option<f32>,
    offset_y: Option<f32>,
    offset_z: Option<f32>,
    aim_x: Option<f32>,
    aim_y: Option<f32>,
    aim_z: Option<f32>,
    camera_index: Option<u16>,
    zoom: Option<f32>,
    relative_to: Option<String>,
    invalid: Option<String>,
}

#[derive(Default, Serialize)]
struct SensorTargetRow<'a> {
    vehicle: &'a str,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    provenance: &'static str,
    source_0: u8,
    source_1: u8,
    measured_seconds: Option<f32>,
    x: Option<f32>,
    y: Option<f32>,
    z: Option<f32>,
    relative_vx: Option<f32>,
    relative_vy: Option<f32>,
    relative_vz: Option<f32>,
    origin_x: Option<f32>,
    origin_y: Option<f32>,
    origin_z: Option<f32>,
    target_kind: Option<&'static str>,
    target_unit_index: Option<u16>,
    target_entity: Option<String>,
    target_episode: Option<String>,
    target_gap: Option<String>,
    invalid: Option<String>,
}

#[derive(Serialize)]
struct ProjectileRow {
    projectile: String,
    entity: String,
    class: String,
    guidance: Option<String>,
    weapon: WeaponValue,
    props: u32,
    launcher: Launcher,
    created: Created,
    end: String,
    removed: Option<Place>,
    explosions: usize,
    samples: usize,
    omitted: u64,
    longest_gap_ms: Option<u32>,
    launch_message: LaunchMessage,
    turret: Option<TurretValue>,
    hits_incomplete: bool,
    invalid: Option<String>,
}

#[derive(Serialize)]
pub(super) struct WeaponValue {
    key: u32,
    trigger: u16,
    index: u16,
}

impl From<wrpl::weapon::WeaponKey> for WeaponValue {
    fn from(weapon: wrpl::weapon::WeaponKey) -> Self {
        Self {
            key: weapon.0,
            trigger: weapon.trigger(),
            index: weapon.index(),
        }
    }
}

#[derive(Serialize)]
struct Launcher {
    entity: String,
    vehicle: Option<String>,
    gap: Option<String>,
    owner_slot: Option<i32>,
    player: Option<String>,
}

#[derive(Serialize)]
struct Created {
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    seconds: Option<f32>,
    position: Option<[f32; 3]>,
    orientation: Option<[f32; 4]>,
    velocity: Option<[f32; 3]>,
}

#[derive(Serialize)]
pub(super) struct Place {
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
}

impl From<PacketProvenance> for Place {
    fn from(provenance: PacketProvenance) -> Self {
        let (packet, part, time_ms) = at(provenance);
        Self {
            packet,
            part,
            time_ms,
        }
    }
}

#[derive(Serialize)]
struct LaunchMessage {
    status: &'static str,
    event: Option<u64>,
}

#[derive(Serialize)]
struct TurretValue {
    basis: &'static str,
    slot: u8,
    packet: u64,
}

#[derive(Default, Serialize)]
struct SampleRow<'a> {
    projectile: &'a str,
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    tick: Option<i32>,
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
    lost_seconds: Option<f32>,
    target_x: Option<f32>,
    target_y: Option<f32>,
    target_z: Option<f32>,
    target_vx: Option<f32>,
    target_vy: Option<f32>,
    target_vz: Option<f32>,
    invalid: Option<String>,
}

#[derive(Serialize)]
struct ObjectiveRow {
    objective: String,
    class: &'static str,
    index: u16,
    occurrence: u32,
    kind: String,
    defined: Place,
    name: Option<String>,
    time_limit_seconds: Option<u16>,
    area_index: Option<u16>,
    areas: Vec<AreaValue>,
    ship: Option<String>,
    runway: Option<[[f32; 3]; 2]>,
    invalid: Option<String>,
}

#[derive(Serialize)]
struct AreaValue {
    from: Place,
    shape: String,
    center: Option<[f32; 3]>,
    axes: Option<[[f32; 3]; 3]>,
    half_axes: Option<[[f32; 3]; 3]>,
    corners: Option<Vec<[f32; 3]>>,
}

#[derive(Default, Serialize)]
struct MissionEventRow {
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    provenance: &'static str,
    kind: &'static str,
    team: Option<u8>,
    objective: Option<String>,
    is_first: bool,
    before: Option<Scalar>,
    after: Option<Scalar>,
}

/// A value of the mission. `None` for an owner or a capturing team is no team.
#[derive(Serialize)]
#[serde(untagged)]
pub(super) enum Scalar {
    Integer(i64),
    Number(f32),
    Bool(bool),
    Name(String),
}

pub(super) fn team(team: Option<Team>) -> Option<Scalar> {
    team.map(|team| Scalar::Integer(team.0.into()))
}

#[derive(Serialize)]
struct CaptureRow {
    packet: u64,
    part: u16,
    time_ms: Option<u32>,
    objective: String,
    team: u8,
    credited: Vec<String>,
    ambiguous: bool,
    incomplete: bool,
}

/// What the event ledger says about one vehicle.
#[derive(Default)]
struct Life {
    created: Option<PacketProvenance>,
    removed: Option<PacketProvenance>,
    state: Option<UnitState>,
}

impl<'a> Exporter<'a> {
    fn known_players(&self) -> &[crate::players::Player<'a>] {
        self.players.as_ref().map_or(&[], |players| players.list())
    }

    pub(super) fn players<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<PlayerRow>()?;
        // A recorder does not change its slot, so it is the last account there.
        let recorder = self.report.recorder.and_then(|slot| {
            let players = self.players.as_ref()?.of_slot(slot);
            Some(players.last()?.id)
        });
        let ended = self.report.timeline.as_ref().and_then(|t| t.ended);
        for player in self
            .known_players()
            .iter()
            .filter(|p| self.has_player(p.id))
        {
            let mut check = Check::default();
            // A later flag can be left out, unless the account had left the slot before.
            let is_last = ended.is_none_or(|ended| {
                let replaced = player.replaced.map(|at| at.stream_packet_index);
                replaced.is_some_and(|at| at < ended.stream_packet_index)
            });
            let flag = player.bot_flag().last().filter(|_| is_last);
            let recorded = player.record.and_then(|r| r.name.as_deref());
            let recorded = recorded.filter(|_| self.options.names);
            let name = recorded.map(|bytes| match rows.is_csv() {
                true => check.cell("name", bytes),
                false => check.text("name", bytes),
            });
            let (since_packet, since_ms) = place(player.since);
            let (replaced_packet, replaced_ms) = place(player.replaced);
            rows.push(&PlayerRow {
                player: player_id(player.id),
                slot: player.id.slot.0,
                occupancy: player.id.occupancy,
                is_recorder: recorder == Some(player.id),
                team: player.record.and_then(|r| r.team),
                name,
                since_packet,
                since_ms,
                replaced_packet,
                replaced_ms,
                last_bot_flag: flag.map(|flag| flag.value),
                invalid: check.finish(),
            })?;
        }
        Ok(())
    }

    pub(super) fn player_vehicles<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<PlayerVehicleRow>()?;
        for player in self
            .known_players()
            .iter()
            .filter(|p| self.has_player(p.id))
        {
            for held in &player.vehicles {
                let (until_packet, until_ms) = place(held.until);
                rows.push(&PlayerVehicleRow {
                    player: player_id(player.id),
                    vehicle: held.episode.to_string(),
                    from_packet: held.from.stream_packet_index,
                    from_ms: replay_time(held.from),
                    until_packet,
                    until_ms,
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn statistics<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<StatisticRow<'_>>()?;
        for player in self
            .known_players()
            .iter()
            .filter(|p| self.has_player(p.id))
        {
            let id = player_id(player.id);
            for &stat in Stat::ALL {
                let stat_name = name(stat);
                for value in player.statistic(stat) {
                    let (packet, part, time_ms) = at(value.at);
                    rows.push(&StatisticRow {
                        player: &id,
                        stat: &stat_name,
                        value: value.value,
                        packet,
                        part,
                        time_ms,
                    })?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn results<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        let (Ok(Some(results)), Some(players)) = (&self.results, &self.players) else {
            return Ok(());
        };
        // Each row is of at most one player, by place in the list.
        let mut owners = vec![None; results.rows.len()];
        for (player, row) in players.list().iter().zip(players.results(results)) {
            let place = row.and_then(|row| results.rows.iter().position(|r| std::ptr::eq(r, row)));
            if let Some(place) = place {
                owners[place] = Some(player.id);
            }
        }
        for (row, (result, player)) in results.rows.iter().zip(owners).enumerate() {
            let is_selected = match player {
                Some(player) => self.has_player(player),
                None => self.selection.is_none(),
            };
            if !is_selected {
                continue;
            }
            let values = result.values.iter();
            rows.push(&ResultRow {
                row,
                player: player.map(player_id),
                team: result.team,
                values: values.map(|(&stat, &value)| (name(stat), value)).collect(),
            })?;
        }
        Ok(())
    }

    fn lives(&self) -> BTreeMap<Episode, Life> {
        let vehicles = self.report.vehicles.iter();
        let mut lives: BTreeMap<_, Life> = vehicles.map(|v| (v.episode, Life::default())).collect();
        for event in &self.report.events {
            let Some(life) = event.value.episode().and_then(|e| lives.get_mut(&e)) else {
                continue;
            };
            match event.value {
                EventKind::EntityCreated(_) => life.created = Some(event.at),
                EventKind::EntityRemoved(_) => life.removed = Some(event.at),
                EventKind::UnitStatusObserved { state, .. } => life.state = Some(state),
                _ => {}
            }
        }
        lives
    }

    pub(super) fn vehicles<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<VehicleRow>()?;
        let report = self.report;
        let lives = self.lives();
        for vehicle in report
            .vehicles
            .iter()
            .filter(|v| self.has_vehicle(v.episode))
        {
            let (episode, life) = (vehicle.episode, &lives[&vehicle.episode]);
            let gap = report.part_gaps.iter().find(|gap| {
                gap.next
                    .is_none_or(|next| next.stream_packet_index > episode.first_packet)
            });
            let (end, end_at) = match (life.removed, gap) {
                (Some(removed), _) => ("removed", Some(removed)),
                _ if report.coverage.omitted_events > 0 => ("unknown", None),
                (None, Some(gap)) => ("missing_part", gap.next),
                (None, None) => ("open", None),
            };
            let (end_packet, end_ms) = place(end_at);
            let mut check = Check::default();
            let model = vehicle.model.as_deref().map(|bytes| match rows.is_csv() {
                true => check.cell("model", bytes),
                false => check.text("model", bytes),
            });
            rows.push(&VehicleRow {
                vehicle: episode.to_string(),
                entity: entity_id(episode.entity),
                unit_type: vehicle.unit_type,
                model,
                owner_slot: vehicle.owner_slot,
                described_packet: vehicle.at.stream_packet_index,
                described_ms: replay_time(vehicle.at),
                created_packet: episode.first_packet,
                created_ms: life.created.and_then(replay_time),
                last_state: life
                    .state
                    .filter(|_| life.removed.is_some() || report.coverage.omitted_events == 0)
                    .map(name),
                end,
                end_packet,
                end_ms,
                invalid: check.finish(),
            })?;
        }
        Ok(())
    }

    pub(super) fn movement<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<MovementRow<'_>>()?;
        let tracks = self.report.tracks.iter();
        for track in tracks.filter(|t| self.has_vehicle(t.episode)) {
            let vehicle = track.episode.to_string();
            for point in &track.points {
                let (packet, part, time_ms) = at(point.at);
                let mut check = Check::default();
                let pose = PoseColumns::new(&point.motion, &mut check);
                let (mission_seconds, unit_version) = match &point.motion {
                    Motion::Ground(g) => (
                        check.number("mission_seconds", g.mission_seconds),
                        Some(g.unit_version),
                    ),
                    Motion::Aircraft(_) => (None, None),
                };
                rows.push(&MovementRow {
                    vehicle: &vehicle,
                    packet,
                    part,
                    time_ms,
                    provenance: provenance(point.provenance),
                    carrier: carrier(&point.motion),
                    unit_index: point.unit_index.get(),
                    frame: pose.frame,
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
                    mission_seconds,
                    unit_version,
                    invalid: check.finish(),
                })?;
            }
        }
        Ok(())
    }

    fn armed(&self) -> impl Iterator<Item = &'a crate::weapons::VehicleWeapons> {
        let vehicles = self.report.weapons.iter().flat_map(|w| &w.vehicles);
        vehicles.filter(|v| self.has_vehicle(v.episode))
    }

    pub(super) fn turret_angles<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<TurretRow<'_>>()?;
        for vehicle in self.armed() {
            let unit_type = self
                .report
                .vehicle(vehicle.episode)
                .and_then(|v| v.unit_type);
            let id = vehicle.episode.to_string();
            for state in &vehicle.states {
                let (packet, part, time_ms) = at(state.at);
                for (slot, turret) in vehicle.turrets(&state.value).iter().enumerate() {
                    let Some(turret) = turret else {
                        continue;
                    };
                    let (current, commanded) = (turret.current(), turret.commanded());
                    let hull = state
                        .value
                        .hull
                        .filter(|_| slot == 0 && unit_type == Some(TANK));
                    let mut check = Check::default();
                    let direction = hull.map(|hull| current.direction(hull.quaternion()));
                    let direction = direction.and_then(|d| check.vector("direction", d));
                    let [direction_x, direction_y, direction_z] = columns(direction);
                    rows.push(&TurretRow {
                        vehicle: &id,
                        packet,
                        part,
                        time_ms,
                        provenance: provenance(state.provenance),
                        carrier: source(state.value.source),
                        unit_version: state.value.unit_version,
                        turret_slot: slot,
                        yaw_deg: current.yaw_degrees,
                        elevation_deg: current.elevation_degrees,
                        commanded_yaw_deg: commanded.yaw_degrees,
                        commanded_elevation_deg: commanded.elevation_degrees,
                        direction_x,
                        direction_y,
                        direction_z,
                        invalid: check.finish(),
                    })?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn views<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<ViewRow<'_>>()?;
        for vehicle in self.armed() {
            let id = vehicle.episode.to_string();
            for view in &vehicle.views {
                let (packet, part, time_ms) = at(view.at);
                let view = &view.value;
                let mut check = Check::default();
                let camera = columns(check.vector("camera", view.camera));
                let offset = columns(check.vector("offset", view.offset));
                let aim = columns(check.vector("aim", view.aim));
                rows.push(&ViewRow {
                    vehicle: &id,
                    packet,
                    part,
                    time_ms,
                    camera_qx: camera[0],
                    camera_qy: camera[1],
                    camera_qz: camera[2],
                    camera_qw: camera[3],
                    offset_x: offset[0],
                    offset_y: offset[1],
                    offset_z: offset[2],
                    aim_x: aim[0],
                    aim_y: aim[1],
                    aim_z: aim[2],
                    camera_index: view.camera_index,
                    zoom: view.zoom.and_then(|zoom| check.number("zoom", zoom)),
                    relative_to: view.relative_to.map(entity_id),
                    invalid: check.finish(),
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn sensor_targets<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<SensorTargetRow<'_>>()?;
        for vehicle in self.armed() {
            let id = vehicle.episode.to_string();
            for seen in &vehicle.targets {
                let (packet, part, time_ms) = at(seen.at);
                let target = &seen.value;
                let mut check = Check::default();
                let mut vector = |field, value: Option<[f32; 3]>| {
                    columns(value.and_then(|value| check.vector(field, value)))
                };
                let position = vector("position", target.position);
                let velocity = vector("relative_velocity", target.relative_velocity);
                let origin = vector("origin", target.origin);
                let (kind, index, entity, episode) = match target.object {
                    None => (None, None, None, None),
                    Some(TrackedObject::Unit { index, episode }) => {
                        (Some("unit"), Some(index), None, Some(episode.map_err(name)))
                    }
                    Some(TrackedObject::Entity { id, episode }) => {
                        let episode = episode.map_err(name);
                        (Some("entity"), None, Some(entity_id(id)), Some(episode))
                    }
                };
                let (target_episode, target_gap) = match episode {
                    None => (None, None),
                    Some(Ok(episode)) => (Some(episode.to_string()), None),
                    Some(Err(gap)) => (None, Some(gap)),
                };
                rows.push(&SensorTargetRow {
                    vehicle: &id,
                    packet,
                    part,
                    time_ms,
                    provenance: provenance(seen.provenance),
                    source_0: target.source[0],
                    source_1: target.source[1],
                    measured_seconds: check.number("measured_seconds", target.measured_seconds),
                    x: position[0],
                    y: position[1],
                    z: position[2],
                    relative_vx: velocity[0],
                    relative_vy: velocity[1],
                    relative_vz: velocity[2],
                    origin_x: origin[0],
                    origin_y: origin[1],
                    origin_z: origin[2],
                    target_kind: kind,
                    target_unit_index: index,
                    target_entity: entity,
                    target_episode,
                    target_gap,
                    invalid: check.finish(),
                })?;
            }
        }
        Ok(())
    }

    /// The ID of an episode if it is a known vehicle, or the reason why there is none.
    /// A message can name any entity.
    pub(super) fn vehicle_id(
        &self,
        episode: Result<Episode, impl std::fmt::Debug>,
    ) -> Result<String, String> {
        let episode = episode.map_err(name)?;
        match self.report.vehicle(episode) {
            Some(_) => Ok(episode.to_string()),
            None => Err("not_identified".to_owned()),
        }
    }

    pub(super) fn has_projectile(&self, projectile: &Projectile) -> bool {
        match projectile.launcher_episode {
            Ok(launcher) => self.has_vehicle(launcher),
            Err(_) => self.selection.is_none(),
        }
    }

    pub(super) fn projectiles<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        // The owner of each launcher at the launch.
        let mut players = BTreeMap::new();
        for player in self.known_players() {
            for entry in &player.history {
                if let PlayerEvent::ProjectileLaunched(p) = entry.event {
                    players.insert(p.episode, player.id);
                }
            }
        }
        // The numbers of the launch messages, by their place in the report.
        let mut messages = HashMap::new();
        for (number, entry) in self.numbered() {
            if let CombatKind::Firing { shot, .. } = entry.kind
                && matches!(shot[0].value, Firing::Launch { .. })
            {
                messages.insert(std::ptr::from_ref(&shot[0]), number);
            }
        }
        let number =
            |message: &Observation<Firing>| messages.get(&std::ptr::from_ref(message)).copied();
        let list = self.report.projectiles.iter().flat_map(|p| &p.list);
        for p in list.filter(|p| self.has_projectile(p)) {
            let mut check = Check::default();
            let (packet, part, time_ms) = at(p.created.at);
            let (status, event) = match self.combat.launch_of(p) {
                Some(Launch::Message(message)) => ("matched", number(message)),
                Some(Launch::Ambiguous) => ("ambiguous", None),
                Some(Launch::Incomplete(message)) => ("incomplete", message.and_then(number)),
                Some(Launch::Missing) | None => ("missing", None),
            };
            let launcher = self.vehicle_id(p.launcher_episode);
            let turret = |basis, slot: Observation<TurretSlot>| TurretValue {
                basis,
                slot: slot.value.0,
                packet: slot.at.stream_packet_index,
            };
            rows.push(&ProjectileRow {
                projectile: p.episode.to_string(),
                entity: entity_id(p.episode.entity),
                class: name(p.class),
                guidance: p.guidance.map(name),
                weapon: p.weapon.into(),
                props: p.props,
                launcher: Launcher {
                    entity: entity_id(p.launcher),
                    vehicle: launcher.as_ref().ok().cloned(),
                    gap: launcher.err(),
                    owner_slot: p.launcher_slot,
                    player: players.get(&p.episode).map(|&id| player_id(id)),
                },
                created: Created {
                    packet,
                    part,
                    time_ms,
                    seconds: check.number("seconds", p.created.seconds),
                    position: check.vector("position", p.created.position),
                    orientation: check.vector("orientation", p.created.orientation),
                    velocity: check.vector("velocity", p.created.velocity),
                },
                end: name(p.end()),
                removed: p.removed.map(Place::from),
                explosions: p.explosions.len(),
                samples: p.samples.len(),
                omitted: p.omitted,
                longest_gap_ms: p.longest_gap_ms(),
                launch_message: LaunchMessage { status, event },
                turret: self.combat.turret_of(p).map(|link| match link {
                    TurretLink::Recorded(slot) => turret("recorded", slot),
                    TurretLink::SameWeapon(slot) => turret("same_weapon", slot),
                    TurretLink::Incomplete(slot) => turret("incomplete", slot),
                }),
                hits_incomplete: self.combat.hits_incomplete(p),
                invalid: check.finish(),
            })?;
        }
        Ok(())
    }

    pub(super) fn projectile_samples<W: Write>(
        &self,
        rows: &mut Rows<W>,
    ) -> Result<(), ExportError> {
        rows.table::<SampleRow<'_>>()?;
        let list = self.report.projectiles.iter().flat_map(|p| &p.list);
        for p in list.filter(|p| self.has_projectile(p)) {
            let projectile = p.episode.to_string();
            for sample in &p.samples {
                let (packet, part, time_ms) = at(sample.at);
                let mut check = Check::default();
                let position = columns(check.vector("position", sample.position));
                let motion = sample.motion.as_ref();
                let orientation = motion.map(|m| m.orientation.quaternion());
                let orientation = orientation.and_then(|q| check.vector("orientation", q));
                let orientation = columns(orientation);
                let velocity = motion.and_then(|m| check.vector("velocity", m.velocity));
                let velocity = columns(velocity);
                let lost = motion.and_then(|m| m.lost_seconds);
                let target = motion.and_then(|m| m.target);
                let place = target.and_then(|t| check.vector("target_position", t.position));
                let place = columns(place);
                let moving = target.and_then(|t| check.vector("target_velocity", t.velocity));
                let moving = columns(moving);
                rows.push(&SampleRow {
                    projectile: &projectile,
                    packet,
                    part,
                    time_ms,
                    tick: motion.map(|m| m.tick),
                    x: position[0],
                    y: position[1],
                    z: position[2],
                    qx: orientation[0],
                    qy: orientation[1],
                    qz: orientation[2],
                    qw: orientation[3],
                    vx: velocity[0],
                    vy: velocity[1],
                    vz: velocity[2],
                    lost_seconds: lost.and_then(|s| check.number("lost_seconds", s)),
                    target_x: place[0],
                    target_y: place[1],
                    target_z: place[2],
                    target_vx: moving[0],
                    target_vy: moving[1],
                    target_vz: moving[2],
                    invalid: check.finish(),
                })?;
            }
        }
        Ok(())
    }

    pub(super) fn objectives<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        for objective in self.report.mission.iter().flat_map(|m| &m.objectives) {
            let mut check = Check::default();
            let kind = match &objective.kind {
                ObjectiveKind::CaptureZone(_) => "capture_zone".to_owned(),
                ObjectiveKind::BombingZone(_) => "bombing_zone".to_owned(),
                ObjectiveKind::OtherZone(class, _) => name(format_args!("{class}")),
                ObjectiveKind::Airfield { .. } => "airfield".to_owned(),
                ObjectiveKind::Task { .. } => "task".to_owned(),
            };
            let (named, time_limit_seconds, ship, runway) = match &objective.kind {
                ObjectiveKind::Airfield { name, place } => {
                    let (ship, runway) = match place {
                        AirfieldPlace::Unit(ship) => (Some(entity_id(*ship)), None),
                        AirfieldPlace::Runway([a, b]) => {
                            let ends = [*a, *b].map(|end| check.vector("runway", end));
                            (None, ends[0].zip(ends[1]).map(|(a, b)| [a, b]))
                        }
                        AirfieldPlace::Areas => (None, None),
                    };
                    (name.as_deref(), None, ship, runway)
                }
                ObjectiveKind::Task {
                    name,
                    time_limit_seconds,
                } => (Some(&**name), *time_limit_seconds, None, None),
                _ => (None, None, None, None),
            };
            let zone = objective.kind.zone_area();
            let areas = zone.map_or(&[][..], |zone| &zone.shapes).iter();
            let areas = areas.map(|area| area_value(&area.value, area.at, &mut check));
            let areas = areas.collect();
            rows.push(&ObjectiveRow {
                objective: objective_id(objective.id),
                class: class_name(objective.id.class),
                index: objective.id.index,
                occurrence: objective.id.occurrence,
                kind,
                defined: objective.created.into(),
                name: named.map(|bytes| check.text("name", bytes)),
                time_limit_seconds,
                area_index: zone.map(|zone| zone.index),
                areas,
                ship,
                runway,
                invalid: check.finish(),
            })?;
        }
        Ok(())
    }

    pub(super) fn mission_events<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        rows.table::<MissionEventRow>()?;
        for event in self.report.mission.iter().flat_map(|m| &m.events) {
            let (packet, part, time_ms) = at(event.at);
            let (kind, value) = mission_value(&event.value);
            let (is_first, before, after) = value.unwrap_or_default();
            rows.push(&MissionEventRow {
                packet,
                part,
                time_ms,
                provenance: provenance(event.provenance),
                kind,
                team: event.value.team().map(|team| team.0),
                objective: event.value.objective().map(objective_id),
                is_first,
                before,
                after,
            })?;
        }
        Ok(())
    }

    pub(super) fn captures<W: Write>(&self, rows: &mut Rows<W>) -> Result<(), ExportError> {
        let captures = self.players.as_ref().and_then(|players| players.captures());
        for capture in captures.unwrap_or_default() {
            let (packet, part, time_ms) = at(capture.at);
            rows.push(&CaptureRow {
                packet,
                part,
                time_ms,
                objective: objective_id(capture.zone),
                team: capture.team.0,
                credited: capture.credited.iter().map(|&id| player_id(id)).collect(),
                ambiguous: capture.ambiguous,
                incomplete: capture.incomplete,
            })?;
        }
        Ok(())
    }
}

/// The position, orientation and velocity of a sample as columns.
pub(super) struct PoseColumns {
    pub(super) frame: &'static str,
    pub(super) position: [Option<f32>; 3],
    pub(super) orientation: [Option<f32>; 4],
    pub(super) velocity: [Option<f32>; 3],
}

impl PoseColumns {
    pub(super) fn new(motion: &Motion, check: &mut Check) -> Self {
        let pose = motion.pose();
        Self {
            frame: frame(pose.frame),
            position: columns(check.vector("position", pose.position)),
            orientation: columns(check.vector("orientation", pose.orientation)),
            velocity: columns(check.vector("velocity", pose.velocity)),
        }
    }
}

fn area_value(area: &Area, from: PacketProvenance, check: &mut Check) -> AreaValue {
    let mut matrix = |axes: [[f32; 3]; 3]| {
        let is_finite = axes.as_flattened().iter().all(|v| v.is_finite());
        // Names the field if it is not.
        is_finite.then_some(axes).or_else(|| {
            check.number("axes", f32::NAN);
            None
        })
    };
    let axes = matrix(area.axes);
    let half_axes = area.half_axes().and_then(&mut matrix);
    let corners = area.corners.iter();
    let corners = corners.map(|&corner| check.vector("corners", corner));
    let corners = corners.collect();
    AreaValue {
        from: from.into(),
        shape: name(area.shape),
        center: check.vector("center", area.center),
        axes,
        half_axes,
        corners,
    }
}

/// Whether the value is the first one, the one before and the one after.
type Values = (bool, Option<Scalar>, Option<Scalar>);

fn values<T: Copy>(change: Change<T>, scalar: impl Fn(T) -> Option<Scalar>) -> Option<Values> {
    let before = change.before.and_then(&scalar);
    Some((change.before.is_none(), before, scalar(change.after)))
}

fn mission_value(event: &MissionEvent) -> (&'static str, Option<Values>) {
    use MissionEvent as E;
    let integer = |v: i64| Some(Scalar::Integer(v));
    match *event {
        E::Session(c) => ("phase", values(c, |v| Some(Scalar::Name(name(v))))),
        E::TimeLeft(c) => ("time_left", values(c, |v| integer(v.into()))),
        E::Tickets(_, c) => ("tickets", values(c, |v| integer(v.into()))),
        E::ZoneScore(_, c) => ("zone_score", values(c, |v| integer(v.into()))),
        // The reconstruction keeps only finite scores and shares.
        E::TeamScore(_, c) => ("team_score", values(c, |v| Some(Scalar::Number(v)))),
        E::Defined(_) => ("defined", None),
        E::AreaChanged(_) => ("area_changed", None),
        E::Owner(_, c) => ("owner", values(c, team)),
        E::Progress(_, c) => ("progress", values(c, |v| integer(v.into()))),
        E::Capturing(_, c) => ("capturing", values(c, team)),
        E::Integrity(_, c) => ("integrity", values(c, |v| Some(Scalar::Number(v)))),
        E::Flags(_, c) => ("flags", values(c, |v| integer(v.0.into()))),
        E::Active(_, c) => ("active", values(c, |v| Some(Scalar::Bool(v)))),
        E::Status(_, c) => ("status", values(c, |v| Some(Scalar::Name(name(v))))),
        E::ZoneReset(_) => ("zone_reset", None),
        E::Debriefing => ("debriefing", None),
    }
}
