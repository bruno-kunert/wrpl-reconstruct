use std::cmp::Ordering;

use wrpl::damage_model::PartHp;
use wrpl::ground_sync::{self, GroundSync, Position, Resolution, Resolver, Stream};
use wrpl::hit_camera::ProjectileProps;
use wrpl::mpi::{self, Message, id};
use wrpl::recording::{PacketProvenance, RecordingPacket};
use wrpl::reflection::{self, Reflection, VarValue};
use wrpl::replica::{self, RecordBody};
use wrpl::{Error, Limits, PacketType, Result, aircraft, ecs, payload, version};

use crate::mission::{
    AirfieldPlace, Area, AreaShape, ObjectiveClass, ObjectiveKind, State as Mission, Team, Value,
};
use crate::projectiles::{self, ProjectileClass};
use crate::stats::Stat;
use crate::timeline::{self, GameplayKind, TimelineIssue, TimelineState};
use crate::vehicle_state::{ReplenishmentKind, RestoredPart};
use crate::weapons::{self, Firing, Trigger, View, WeaponNumber, WeaponPosition, WeaponRecords};
use crate::world::{World, part_change};
use crate::{
    AircraftState, GroundSource, GroundState, Issue, Metric, Motion, PlayerSlot, Provenance,
    UnitState,
};

/// Reflected variables this crate reads, by object category.
mod var {
    /// Categories 0 and 1.
    pub(super) const CREW_LAYOUT: u16 = 2;
    pub(super) const UNIT_STATE: u16 = 22;
    /// Category 1.
    pub(super) const HEALING_CREW_PART: u16 = 73;
    pub(super) const TIME_TO_HEALING_CREW: u16 = 74;
    /// Category 1, tanks.
    pub(super) const IS_CREW_REGENERATING: u16 = 193;
    /// Category 14.
    pub(super) const PLAYER_UID: u16 = 2;
    pub(super) const PUBLIC_FLAGS: u16 = 7;
    pub(super) const TEAM: u16 = 9;
    pub(super) const OWNED_UNIT_REF: u16 = 34;
    pub(super) const ROUND_SCORE: u16 = 38;
    pub(super) const PLAYER_STAT: u16 = 39;
    /// Category 11, index 1.
    pub(super) const SESSION_STATE: u16 = 4;
    /// Category 11, index 4.
    pub(super) const TIME_LEFT: u16 = 6;
    /// Category 15.
    pub(super) const ZONE_SCORE: u16 = 2;
    pub(super) const TICKETS: u16 = 3;
    pub(super) const TEAM_SCORE: u16 = 7;
    /// Category 5.
    pub(super) const ZONE_ARMY: u16 = 2;
    pub(super) const ZONE_FLAGS: u16 = 3;
    /// Category 5, by type of the zone.
    pub(super) const PROGRESS_OR_INTEGRITY: u16 = 67;
    pub(super) const CAPTURING_TEAM: u16 = 68;
    /// Category 6.
    pub(super) const AIRFIELD_ARMY: u16 = 2;
    pub(super) const AIRFIELD_ACTIVE: u16 = 4;
    /// Category 8.
    pub(super) const TASK_STATUS: u16 = 2;
}

pub(crate) struct Decoder {
    format: u32,
    limits: Limits,
    registry: ecs::TemplateRegistry,
    classes: Option<ecs::MessageClasses>,
    scratch: Vec<u8>,
    ground: Resolver,
    /// Set after a seek entry or a missing part, whose template definitions are
    /// unknown: the number of templates before it. Only those are used, because a
    /// definition differs from a reference only by the size of the registry.
    known_templates: Option<usize>,
}

impl Decoder {
    pub(crate) fn new(format: u32, limits: Limits, seek: bool) -> Option<Self> {
        Some(Self {
            format,
            limits,
            registry: ecs::TemplateRegistry::new_for_format(format, &limits)?,
            classes: None,
            scratch: Vec::new(),
            ground: Resolver::new(&limits),
            known_templates: seek.then_some(0),
        })
    }

    /// Called before the first part after a missing one.
    pub(crate) fn enter_after_gap(&mut self) {
        let templates = self.registry.template_slots();
        self.known_templates.get_or_insert(templates);
        self.ground = Resolver::new(&self.limits);
    }

    // Called in playback order. A seek snapshot is never inserted into an
    // ordinary chain. A seek entry uses its own decoder from the snapshot on.
    pub(crate) fn begin_part(&mut self) {
        if self.format == version::FORMAT_18C37 {
            self.classes = None;
        }
    }

    pub(crate) fn apply(&mut self, packet: RecordingPacket<'_>, world: &mut World) -> Result<()> {
        let at = packet.provenance;
        let bytes = packet.packet.payload;
        match packet.packet.packet_type() {
            Some(PacketType::ReplayHeaderInfo) => {
                self.classes = recover(payload::msg_id_sync(bytes), Issue::EcsDecode, at, world)?
                    .and_then(|sync| ecs::MessageClasses::from_sync(&sync));
                Ok(())
            }
            Some(PacketType::Ecs) => self.apply_ecs(bytes, at, world),
            Some(PacketType::Mpi) => self.apply_mpi(bytes, at, world),
            Some(PacketType::AircraftSmall) => self.apply_aircraft(bytes, at, world),
            Some(PacketType::Chat) if world.timeline_enabled() => {
                match payload::chat(bytes) {
                    Ok(chat) => {
                        let kind = GameplayKind::Chat(timeline::Chat {
                            sender: chat.sender.into(),
                            text: chat.text.into(),
                            code: chat.code,
                        });
                        world.gameplay(kind, bytes, at);
                    }
                    Err(_) => world.timeline_issue(TimelineIssue::ChatDecode),
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn apply_ecs(&mut self, bytes: &[u8], at: PacketProvenance, world: &mut World) -> Result<()> {
        let message = matches!(
            bytes.first(),
            Some(&(ecs::kind::ENTITY_MSG | ecs::kind::ENTITY_MSG_COMPRESSED))
        );
        if message
            && !self
                .classes
                .as_ref()
                .is_some_and(|c| c.id_bits() == ecs::OBSERVED_MESSAGE_ID_BITS)
        {
            world.issue(Issue::MissingMessageClasses, at);
            return Ok(());
        }
        let packet = ecs::decode(
            bytes,
            ecs::OBSERVED_MESSAGE_ID_BITS,
            &mut self.scratch,
            &self.limits,
        );
        let Some(packet) = recover(packet, Issue::EcsDecode, at, world)? else {
            return Ok(());
        };
        match packet {
            ecs::Packet::Message(message) => {
                match self
                    .classes
                    .as_ref()
                    .and_then(|c| c.class(message.message_id))
                {
                    Some(class) => {
                        world.ecs_reference(message.entity, at);
                        if world.timeline_enabled() {
                            apply_ecs_message(self.format, class, &message, at, world);
                        }
                        if world.weapons.as_ref().is_some_and(|w| w.records.firings) {
                            apply_bullet_or_launch(self.format, class, &message, at, world);
                        }
                        if let Some(projectiles) = &mut world.projectiles {
                            apply_projectile_message(self.format, class, &message, at, projectiles);
                        }
                        if world.states.is_some() {
                            apply_state_message(self.format, class, &message, at, world);
                        }
                    }
                    None => world.issue(Issue::EcsDecode, at),
                }
            }
            ecs::Packet::Creation(mut entries) => {
                for entry in &mut entries {
                    let Some(entry) = recover(entry, Issue::EcsDecode, at, world)? else {
                        return Ok(());
                    };
                    let created = world.create(entry.entity, at)?;
                    if let Some(known) = self.known_templates
                        && let Ok(template) = entry.block.reader().var_u16()
                        && usize::from(template) >= known
                    {
                        world.issue(Issue::EcsRegistryBeforeEntry, at);
                        continue;
                    }
                    let construction = self.registry.construction(&entry.block);
                    let Some(construction) =
                        recover(construction, Issue::EcsConstruction, at, world)?
                    else {
                        continue;
                    };
                    // Still apply the wire declarations, but do not let an
                    // ambiguous duplicate write into the existing episode.
                    if !created {
                        continue;
                    }
                    let components = self.registry.components(&construction);
                    let Some(mut components) = recover(components, Issue::EcsComponent, at, world)?
                    else {
                        continue;
                    };
                    if apply_components(
                        components.by_ref().map(|value| value.map(|v| v.value)),
                        entry.entity,
                        true,
                        at,
                        world,
                    )? {
                        finish_components(components.finish(), at, world)?;
                    }
                }
                finish_ecs(entries.finish(), 0, at, world)?;
            }
            ecs::Packet::Replication(mut entries) => {
                for entry in &mut entries {
                    let Some(entry) = recover(entry, Issue::EcsDecode, at, world)? else {
                        return Ok(());
                    };
                    world.ecs_reference(entry.entity, at);
                    if self.known_templates == Some(0) {
                        world.issue(Issue::EcsRegistryBeforeEntry, at);
                        continue;
                    }
                    let mut changes = entry.changes(&self.registry);
                    if apply_components(
                        changes.by_ref().map(|value| value.map(|v| v.value)),
                        entry.entity,
                        false,
                        at,
                        world,
                    )? {
                        finish_components(changes.finish(), at, world)?;
                    }
                }
                finish_ecs(entries.finish(), 7, at, world)?;
            }
            ecs::Packet::Destruction(mut entries) => {
                for entity in &mut entries {
                    let Some(entity) = recover(entity, Issue::EcsDecode, at, world)? else {
                        return Ok(());
                    };
                    world.destroy(entity, at)?;
                }
                finish_ecs(entries.finish(), 0, at, world)?;
            }
        }
        Ok(())
    }

    fn apply_mpi(&mut self, bytes: &[u8], at: PacketProvenance, world: &mut World) -> Result<()> {
        let Some(Some(envelope)) = recover(mpi::envelope(bytes), Issue::MpiEnvelope, at, world)?
        else {
            return Ok(());
        };
        if world.timeline_enabled() && is_gameplay(&envelope) {
            return self.apply_gameplay(&envelope, bytes, at, world);
        }
        if let Some(w) = &world.weapons
            && is_weapon_message(&envelope, w.records)
        {
            apply_weapon_message(self.format, &envelope, at, world);
            return Ok(());
        }
        if world.mission.is_some() && is_mission(&envelope) {
            self.apply_mission(&envelope, at, world);
            return Ok(());
        }
        if world.projectiles.is_some() && is_projectile_message(&envelope) {
            apply_projectile_mpi(self.format, &envelope, at, world);
            return Ok(());
        }
        if (world.client_camera.is_some() || world.telemetry.is_some())
            && envelope.object.raw == mpi::REPLAY_OBJECT
        {
            apply_replay_object(self.format, &envelope, at, world);
            return Ok(());
        }
        if envelope.object.raw != mpi::GAME_OBJECT
            || !matches!(
                envelope.message,
                id::GROUND_SYNC
                    | id::CLIENT_GROUND_SYNC
                    | id::REFLECTABLES
                    | id::REFLECTABLES_D136
                    | id::REFLECTABLES_UNCOMPRESSED
            )
        {
            return Ok(());
        }
        match envelope.decode_for_format(self.format) {
            Ok(Some(Message::GroundSync(sync))) => self.apply_ground(sync, Stream::F074, at, world),
            Ok(Some(Message::ClientGroundSync(sync))) => {
                self.apply_ground(sync, Stream::F073, at, world)
            }
            Ok(Some(Message::Reflectables(reflectables))) => {
                self.apply_reflectables(reflectables, at, world)
            }
            Err(err @ Error::LimitExceeded { .. }) => Err(err),
            _ => {
                world.issue(Issue::MpiDecode, at);
                Ok(())
            }
        }
    }

    fn apply_gameplay(
        &self,
        envelope: &mpi::Envelope<'_>,
        payload: &[u8],
        at: PacketProvenance,
        world: &mut World,
    ) -> Result<()> {
        let unit = |world: &World, tagged: Option<mpi::TaggedUnitRef>| {
            tagged.map(|r| world.unit_target(r))
        };
        let kind = match envelope.decode_for_format(self.format) {
            Ok(Some(Message::Kill(k))) => GameplayKind::Kill(timeline::Kill {
                offender_player: k.offender_player,
                offender: unit(world, k.offender_ref()),
                victim: unit(world, k.victim_ref()),
                victim_player_hint: k.victim_player_hint,
                projectile_kind: k.projectile_kind,
                death_reason: k.death_reason,
                offender_vehicle: k.offender_vehicle.map(Box::from),
                projectile_name: k.projectile_name.map(Box::from),
                victim_name: k.victim_name_loc.map(Box::from),
            }),
            Ok(Some(Message::Award(a))) => GameplayKind::Award(timeline::Award {
                player: a.player,
                award: a.award.map(Box::from),
                stage: a.stage,
                wp: a.wp,
                exp: a.exp,
            }),
            Ok(Some(Message::SevereDamage(d))) => GameplayKind::SevereDamage(notice(world, &d)),
            Ok(Some(Message::CriticalDamage(d))) => GameplayKind::CriticalDamage(notice(world, &d)),
            Ok(Some(Message::HitContext(h))) => {
                let Some(victim) = envelope.object.unit_entity() else {
                    world.timeline_issue(TimelineIssue::MessageDecode);
                    return Ok(());
                };
                let (detail, parts) = match h.data() {
                    Some(Ok(data)) => {
                        let (detail, parts) = hit_detail(&data, world);
                        (Some(detail), parts)
                    }
                    _ => {
                        world.timeline_issue(TimelineIssue::HitContextDetail);
                        (None, Vec::new())
                    }
                };
                GameplayKind::Hit(timeline::Hit {
                    victim: world.entity_target(victim),
                    offender: unit(world, h.offender_ref()),
                    spawner: unit(world, h.spawner_ref()),
                    detail,
                    parts: world.keep_parts(parts),
                })
            }
            Ok(Some(Message::ClientHitContext(h))) => {
                let Some(recipient) = envelope.object.unit_entity() else {
                    world.timeline_issue(TimelineIssue::MessageDecode);
                    return Ok(());
                };
                let (detail, parts) = match h.data() {
                    Some(Ok(data)) => {
                        let (detail, parts) = client_hit_detail(&data, world);
                        (Some(detail), parts)
                    }
                    _ => {
                        world.timeline_issue(TimelineIssue::HitContextDetail);
                        (None, Vec::new())
                    }
                };
                GameplayKind::ClientHit(timeline::ClientHit {
                    recipient: world.entity_target(recipient),
                    detail,
                    parts: world.keep_parts(parts),
                })
            }
            Ok(Some(Message::UnitRespawn(r))) => match envelope.object.unit_entity() {
                Some(entity) => GameplayKind::UnitRespawned(timeline::UnitRespawn {
                    target: world.entity_target(entity),
                    position: r.position,
                    in_air: r.in_air,
                    spawn_base: r.spawn_base,
                    spawn_area: r.spawn_area,
                }),
                None => {
                    world.timeline_issue(TimelineIssue::MessageDecode);
                    return Ok(());
                }
            },
            Ok(Some(Message::UnitDead)) => match envelope.object.unit_entity() {
                Some(entity) => GameplayKind::UnitDead {
                    target: world.entity_target(entity),
                },
                None => {
                    world.timeline_issue(TimelineIssue::MessageDecode);
                    return Ok(());
                }
            },
            Ok(Some(Message::CompactHealth(c))) => {
                let Some(entity) = envelope.object.unit_entity() else {
                    world.timeline_issue(TimelineIssue::MessageDecode);
                    return Ok(());
                };
                let levels = c.parts().collect();
                world.compact_health(entity, c.unit_version, levels, at);
                return Ok(());
            }
            Err(Error::LimitExceeded { .. }) => {
                world.timeline_issue(TimelineIssue::MessageLimit);
                return Ok(());
            }
            _ => {
                world.timeline_issue(TimelineIssue::MessageDecode);
                return Ok(());
            }
        };
        world.gameplay(kind, payload, at);
        Ok(())
    }

    fn apply_ground(
        &mut self,
        sync: GroundSync<'_>,
        stream: Stream,
        at: PacketProvenance,
        world: &mut World,
    ) -> Result<()> {
        let partial = self.known_templates.is_some();
        apply_ground(sync, &mut self.ground, stream, partial, at, world)
    }

    fn apply_reflectables(
        &mut self,
        reflectables: Reflection<'_>,
        at: PacketProvenance,
        world: &mut World,
    ) -> Result<()> {
        let data = reflectables.data_into(&mut self.scratch, &self.limits);
        let Some(data) = recover(data, Issue::ReflectionDecode, at, world)? else {
            return Ok(());
        };
        let Some(objects) = recover(
            reflection::reflectables(data),
            Issue::ReflectionDecode,
            at,
            world,
        )?
        else {
            return Ok(());
        };
        for object in objects {
            let Some(object) = recover(object, Issue::ReflectionDecode, at, world)? else {
                break;
            };
            let oid = object.object;
            let category = oid.category();
            if let Some(mission) = &mut world.mission
                && matches!(category, 5 | 6 | 8 | 11 | 15)
            {
                match object.vars() {
                    Ok(vars) => {
                        apply_mission_vars(self.format, category, oid.index(), &vars, at, mission);
                    }
                    Err(_) => mission.error(),
                }
                continue;
            }
            let id = match category {
                0 | 1 => var::UNIT_STATE,
                14 => var::OWNED_UNIT_REF,
                _ => continue,
            };
            let Some(vars) = recover(object.vars(), Issue::ReflectionDecode, at, world)? else {
                continue;
            };
            if category == 14
                && let Some(slot) = oid.player_slot()
                && let Some(timeline) = world.timeline_mut()
            {
                apply_player_vars(self.format, &vars, PlayerSlot(slot), at, timeline);
            }
            if world.states.is_some() && category != 14 {
                apply_state_vars(self.format, oid, &vars, at, world);
            }
            let Some(bits) = vars.get(id) else {
                continue;
            };
            let value = reflection::object_var_for_format(self.format, category, id)
                .and_then(|def| def.read(bits));
            match (category, value) {
                (14, Some(VarValue::Entity(entity))) => match oid.player_slot() {
                    Some(slot) => world.owned_unit(PlayerSlot(slot), entity, at),
                    None => world.issue(Issue::ReflectionReference, at),
                },
                (0 | 1, Some(VarValue::U16(state))) => match oid.unit_entity() {
                    Some(entity) => world.unit_status(entity, UnitState::from_wire(state), at)?,
                    // The short selector is not an established main-table
                    // reference for these reflectable recipients.
                    None => world.issue(Issue::ReflectionReference, at),
                },
                _ => world.issue(Issue::ReflectionDecode, at),
            }
        }
        Ok(())
    }

    /// Definitions of objectives, and the messages without a body.
    fn apply_mission(
        &mut self,
        envelope: &mpi::Envelope<'_>,
        at: PacketProvenance,
        world: &mut World,
    ) {
        let Some(mission) = &mut world.mission else {
            return;
        };
        let replicas = match envelope.decode_for_format(self.format) {
            Ok(Some(Message::FadeToDebriefing)) => return mission.debriefing(at),
            Ok(Some(Message::CaptureZoneReset)) => {
                return mission.zone_reset(envelope.object.index(), at);
            }
            Ok(Some(Message::Replicas(replicas))) => replicas,
            // The parser has no evidence for the reset in `0x18C37`.
            Ok(None) => return,
            _ => return mission.error(),
        };
        let Ok(data) = replicas.data_into(&mut self.scratch, &self.limits) else {
            return mission.error();
        };
        let Ok(records) = replica::records_for_format(data, replicas.count, self.format) else {
            return mission.error();
        };
        for record in records {
            match record {
                // Nothing behind an unknown class can be read.
                Ok(record) if matches!(record.body, RecordBody::Unsupported(_)) => {
                    return mission.error();
                }
                Ok(record) => {
                    if apply_definition(&record, at, mission).is_none() {
                        mission.error();
                    }
                }
                Err(_) => return mission.error(),
            }
        }
    }

    fn apply_aircraft(&self, bytes: &[u8], at: PacketProvenance, world: &mut World) -> Result<()> {
        let units = aircraft::decode_for_format(bytes, self.format);
        let Some(mut units) = recover(units, Issue::AircraftDecode, at, world)? else {
            return Ok(());
        };
        for unit in &mut units {
            let Some(unit) = recover(unit, Issue::AircraftDecode, at, world)? else {
                return Ok(());
            };
            world.note(Metric::Type2Record);
            if let Some(body) = unit.body {
                apply_targets(unit.id, &body.targets, Provenance::Observed, at, world);
                if world.states.is_some() && !body.weapons.is_empty() {
                    let vehicle = world.unit_episode(unit.id);
                    if let Some(states) = &mut world.states {
                        states.aircraft_loads(vehicle, &body.weapons, at);
                    }
                }
                let motion = Motion::Aircraft(AircraftState {
                    position: body.position,
                    orientation: body.orientation,
                    velocity: body.velocity,
                });
                world.motion(unit.id, motion, Provenance::Observed, at);
            } else {
                world.note(Metric::AircraftNoBody);
            }
        }
        if recover(units.finish(), Issue::AircraftDecode, at, world)?
            .is_some_and(|tail| tail.padding_bits >= 8)
        {
            world.issue(Issue::AircraftDecode, at);
        }
        Ok(())
    }
}

/// Messages of [`crate::mission`] besides the reflected variables.
fn is_mission(envelope: &mpi::Envelope<'_>) -> bool {
    match envelope.message {
        id::REPLICAS | id::FADE_TO_DEBRIEFING => envelope.object.raw == mpi::GAME_OBJECT,
        id::CAPTURE_ZONE_RESET => envelope.object.category() == 5,
        _ => false,
    }
}

/// One replica, if it defines an objective or an area. `None` if a field that is
/// needed does not decode.
fn apply_definition(
    record: &replica::Record<'_>,
    at: PacketProvenance,
    mission: &mut Mission,
) -> Option<()> {
    use replica::FieldValue as F;
    let class = record.class_name().unwrap_or_default();
    let zone = record.mission_zone();
    if zone.is_none() && !matches!(class, "Airfield" | "MissionArea" | "MissionObjective") {
        return Some(());
    }
    let RecordBody::Containers(containers) = &record.body else {
        return None;
    };
    let field = |container: usize, id: u16| {
        let bits = containers.get(container)?.get(id)?;
        record.field_coder(container, id)?.read(bits)
    };
    let byte = |container, id| match field(container, id)? {
        F::U8(value) => Some(value),
        _ => None,
    };
    let word = |id| match field(0, id)? {
        F::U16(value) => Some(value),
        _ => None,
    };
    let finite = |values: &[f32]| values.iter().all(|v| v.is_finite());
    let point = |id| match field(0, id)? {
        F::Point3(value) if finite(&value) => Some(value),
        _ => None,
    };
    let text = |id| match field(0, id)? {
        F::String(value) => Some(Box::<[u8]>::from(value)),
        _ => None,
    };
    if let Some(zone) = zone {
        let area = mission.zone_area(word(3)?);
        let mut values = vec![
            Value::Owner((byte(0, 2)? as i8).into()),
            Value::Flags(word(4)?),
        ];
        let kind = match zone.zone_type {
            0 => ObjectiveKind::BombingZone(area),
            1 => {
                values.push(Value::Progress(byte(1, 2)? as i8));
                values.push(Value::Capturing(byte(1, 3)? as i8));
                ObjectiveKind::CaptureZone(area)
            }
            _ => ObjectiveKind::OtherZone(record.class_name()?, area),
        };
        mission.define(ObjectiveClass::Zone, zone.zone_id.into(), kind, values, at);
        return Some(());
    }
    match class {
        "MissionArea" => {
            let m = match field(0, 5)? {
                F::Matrix(m) if finite(&m) => m,
                _ => return None,
            };
            let column = |i: usize| [m[3 * i], m[3 * i + 1], m[3 * i + 2]];
            let shape = AreaShape::from_wire(byte(0, 3)?);
            let mut corners = Box::<[[f32; 3]]>::default();
            if shape == AreaShape::Polygon {
                let F::Point3List(points) = field(0, 8)? else {
                    return None;
                };
                corners = points.items().collect();
                if corners.is_empty() || !finite(corners.as_flattened()) {
                    return None;
                }
            }
            let area = Area {
                shape,
                axes: [column(0), column(1), column(2)],
                center: column(3),
                corners,
            };
            mission.area(word(2)?, area, at);
        }
        "Airfield" => {
            let (place, army) = match byte(0, 1)? {
                0 => match field(0, 3)? {
                    F::Entity(entity) => (AirfieldPlace::Unit(entity), None),
                    _ => return None,
                },
                1 => (AirfieldPlace::Runway([point(12)?, point(13)?]), byte(0, 16)),
                2 => (AirfieldPlace::Areas, byte(0, 11)),
                _ => return None,
            };
            let name = text(14).filter(|name| !name.is_empty());
            let kind = ObjectiveKind::Airfield { name, place };
            let army = army.map(|army| Value::Owner((army as i8).into()));
            mission.define(ObjectiveClass::Airfield, word(2)?, kind, army, at);
        }
        _ => {
            let kind = ObjectiveKind::Task {
                name: text(4)?,
                // The game's constructor value for none.
                time_limit_seconds: word(5).filter(|&limit| limit != u16::MAX),
            };
            let status = Value::Status((byte(0, 3)? as i8).into());
            mission.define(ObjectiveClass::Task, byte(0, 1)?.into(), kind, [status], at);
        }
    }
    Some(())
}

/// Reflected variables of the mission, its teams and objectives.
fn apply_mission_vars(
    format: u32,
    category: u8,
    index: u16,
    vars: &ecs::IdFields<'_>,
    at: PacketProvenance,
    mission: &mut Mission,
) {
    use ObjectiveClass::{Airfield, Task, Zone};
    use VarValue as V;
    let ids: &[u16] = match (category, index) {
        (5, _) => &[
            var::ZONE_ARMY,
            var::ZONE_FLAGS,
            var::PROGRESS_OR_INTEGRITY,
            var::CAPTURING_TEAM,
        ],
        (6, _) => &[var::AIRFIELD_ARMY, var::AIRFIELD_ACTIVE],
        (8, _) => &[var::TASK_STATUS],
        (11, 1) => &[var::SESSION_STATE],
        (11, 4) => &[var::TIME_LEFT],
        (15, 1 | 2) => &[var::TICKETS, var::ZONE_SCORE, var::TEAM_SCORE],
        _ => return,
    };
    let zone_type = match category {
        5 => reflection::zone_subclass_type(vars, mission.zone_type(index)),
        _ => None,
    };
    for &id in ids {
        let Some(bits) = vars.get(id) else {
            continue;
        };
        let of_zone = category == 5 && id >= var::PROGRESS_OR_INTEGRITY;
        let def = match (category, zone_type) {
            // Settings of the other zones.
            (5, Some(2..)) if of_zone => continue,
            (5, Some(kind)) if of_zone => {
                reflection::zone_subclass_var_for_format(format, kind, id)
            }
            // Of a zone whose type has no such variable, or is not known.
            (5, None) if of_zone => {
                mission.untyped(index);
                continue;
            }
            (11 | 15, _) => reflection::indexed_var_for_format(format, category, index, id),
            _ => reflection::object_var_for_format(format, category, id),
        };
        let team = Team(index as u8);
        match (category, id, def.and_then(|def| def.read(bits))) {
            (5, var::ZONE_ARMY, Some(V::I8(army))) => {
                mission.value(Zone, index, Value::Owner(army.into()), at);
            }
            (5, var::ZONE_FLAGS, Some(V::I16(bits))) => {
                mission.value(Zone, index, Value::Flags(bits as u16), at);
            }
            (5, _, Some(V::F32(share))) => mission.value(Zone, index, Value::Integrity(share), at),
            (5, var::PROGRESS_OR_INTEGRITY, Some(V::I8(percent))) => {
                mission.value(Zone, index, Value::Progress(percent), at);
            }
            (5, _, Some(V::I8(team))) => mission.value(Zone, index, Value::Capturing(team), at),
            (6, _, Some(V::U8(army))) => {
                mission.value(Airfield, index, Value::Owner((army as i8).into()), at);
            }
            (6, _, Some(V::Bool(active))) => {
                mission.value(Airfield, index, Value::Active(active), at);
            }
            (8, _, Some(V::ObjectiveStatus(status))) => {
                mission.value(Task, index, Value::Status(status), at);
            }
            (11, _, Some(V::U8(state))) => mission.session(state, at),
            (11, _, Some(V::U16(seconds))) => mission.time_left(seconds, at),
            (15, var::TICKETS, Some(V::U16(tickets))) => mission.tickets(team, tickets, at),
            (15, _, Some(V::U16(score))) => mission.zone_score(team, score, at),
            (15, _, Some(V::F32(score))) => mission.team_score(team, score, at),
            _ => mission.error(),
        }
    }
}

/// Category-14 variables for the timeline.
fn apply_player_vars(
    format: u32,
    vars: &ecs::IdFields<'_>,
    slot: PlayerSlot,
    at: PacketProvenance,
    timeline: &mut TimelineState,
) {
    for id in [
        var::PLAYER_UID,
        var::PUBLIC_FLAGS,
        var::TEAM,
        var::ROUND_SCORE,
        var::PLAYER_STAT,
    ] {
        let Some(bits) = vars.get(id) else {
            continue;
        };
        match reflection::object_var_for_format(format, 14, id).and_then(|d| d.read(bits)) {
            Some(VarValue::PlayerUid(uid)) => {
                timeline.identity(slot, uid.account_id, uid.name(), at);
            }
            Some(VarValue::PlayerPublicFlags(flags)) => {
                timeline.bot_flag(slot, flags.is_bot(), at);
            }
            Some(VarValue::U8(team)) => timeline.team(slot, team),
            Some(VarValue::RoundScore { score, .. }) => {
                timeline.stats(slot, [(Stat::Score, score)], at);
            }
            Some(VarValue::PlayerStat(stat)) => {
                let values = Stat::ALL.iter().filter_map(|&s| Some((s, s.of(&stat)?)));
                timeline.stats(slot, values, at);
            }
            _ => timeline.issue(TimelineIssue::MessageDecode),
        }
    }
}

/// Damage-part events for the timeline. Other classes are not decoded.
fn apply_ecs_message(
    format: u32,
    class: u32,
    message: &ecs::EntityMessage<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    use ecs::message_class::{DAMAGE_PART_KILLED, DAMAGE_PART_RESTORED};
    if class != DAMAGE_PART_KILLED && class != DAMAGE_PART_RESTORED {
        return;
    }
    let target = world.entity_target(message.entity);
    // The kind, and every decoded field, which together identify a repeat.
    let (kind, decoded) = match ecs::MessageBody::read_for_format(format, class, &message.body) {
        Ok(ecs::MessageBody::DamagePartKilled(m)) => (
            GameplayKind::PartKilled {
                target,
                part_id: m.part_id,
                global_part_id: m.global_part_id,
            },
            [
                m.part_id.into(),
                m.global_part_id.into(),
                m.u16_04.into(),
                m.padding_bits as i64,
            ],
        ),
        Ok(ecs::MessageBody::DamagePartRestored(m)) => (
            GameplayKind::PartRestored {
                target,
                part_id: m.part_id,
                global_part_id: m.global_part_id,
                target_relative_hp: m.target_relative_hp,
            },
            [
                m.part_id.into(),
                m.global_part_id.into(),
                m.target_relative_hp.to_bits().into(),
                m.padding_bits as i64,
            ],
        ),
        _ => {
            world.timeline_issue(TimelineIssue::EcsMessageDecode);
            return;
        }
    };
    let mut key = [message.entity.0, class].map(u32::to_le_bytes).concat();
    key.extend(decoded.iter().flat_map(|field: &i64| field.to_le_bytes()));
    world.gameplay(kind, &key, at);
}

/// Category 0 and 1 messages of [`weapons`].
fn is_weapon_message(envelope: &mpi::Envelope<'_>, records: WeaponRecords) -> bool {
    matches!(envelope.object.category(), 0 | 1)
        && match envelope.message {
            id::F0CC => records.views,
            id::UNIT_SINGLE_SHOT | id::WEAPON_GROUP_ON | id::WEAPON_GROUP_OFF => records.firings,
            _ => false,
        }
}

fn apply_weapon_message(
    format: u32,
    envelope: &mpi::Envelope<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    let vehicle = envelope
        .object
        .unit_entity()
        .map(|e| world.entity_episode(e));
    let Some(w) = &mut world.weapons else {
        return;
    };
    let (Some(vehicle), Ok(Some(message))) = (vehicle, envelope.decode_for_format(format)) else {
        return w.error();
    };
    let firing = match message {
        Message::F0cc(m) => {
            return match (m.rotation, m.position, m.direction) {
                (Some(camera), Some(offset), Some(aim)) => {
                    let view = View {
                        camera,
                        offset,
                        aim,
                        camera_index: m.index,
                        zoom: m.value,
                        relative_to: m.entity.filter(|_| m.attached == Some(true)),
                    };
                    w.view(vehicle, view, at);
                }
                _ => w.error(),
            };
        }
        Message::UnitSingleShot(m) => m.weapon_number.map(|n| Firing::SingleShot {
            weapon: WeaponNumber(n),
        }),
        Message::WeaponGroupOn(m) => m.trigger.map(|t| Firing::Trigger {
            trigger: Trigger(t.into()),
            pressed: true,
        }),
        Message::WeaponGroupOff(m) => m.trigger.map(|t| Firing::Trigger {
            trigger: Trigger(t.into()),
            pressed: false,
        }),
        _ => None,
    };
    match firing {
        Some(firing) => w.firing(vehicle, firing, at),
        None => w.error(),
    }
}

/// `SpawnBullet` and `UnitLaunchShell`. Other classes are not decoded.
fn apply_bullet_or_launch(
    format: u32,
    class: u32,
    message: &ecs::EntityMessage<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    use ecs::message_class::{SPAWN_BULLET, UNIT_LAUNCH_SHELL};
    if class != SPAWN_BULLET && class != UNIT_LAUNCH_SHELL {
        return;
    }
    let decoded = ecs::MessageBody::read_for_format(format, class, &message.body);
    let (vehicle, firing) = match decoded {
        Ok(ecs::MessageBody::SpawnBullet(b)) => {
            let index = u16::try_from(b.unit).map_err(|_| Issue::InvalidUnitIndex);
            let firing = Firing::Bullet {
                position: b.point3_18,
                velocity: b.point3_24,
                props: b.props,
                indirect: b.flags_00[2],
            };
            (index.and_then(|i| world.unit_episode(i)), Some(firing))
        }
        Ok(ecs::MessageBody::UnitLaunchShell(l)) => (
            world.entity_episode(message.entity),
            Some(Firing::Launch {
                weapon: l.weapon,
                seconds: l.launch_time,
            }),
        ),
        _ => (Err(Issue::EcsDecode), None),
    };
    if let Some(w) = &mut world.weapons {
        match firing {
            Some(firing) => w.firing(vehicle, firing, at),
            None if class == UNIT_LAUNCH_SHELL => w.unread_launch(at),
            None => w.error(),
        }
    }
}

/// Replay singleton (`0x5803`) client camera and aircraft cockpit telemetry.
fn apply_replay_object(
    format: u32,
    envelope: &mpi::Envelope<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    let want_camera = world.client_camera.is_some();
    let want_telemetry = world.telemetry.is_some();
    match envelope.message {
        id::REPLAY_LOCAL_PLAYER => match envelope.decode_for_format(format) {
            Ok(Some(Message::ReplayLocalPlayer(lp))) => {
                if let Some(slot) = lp
                    .local_player_no
                    .and_then(|raw| u16::try_from(raw).ok())
                    .map(PlayerSlot)
                    && let Some(tel) = &mut world.telemetry
                {
                    tel.set_local_player(slot);
                }
                if let Some(cam) = &mut world.client_camera {
                    cam.local_player(&lp, at);
                }
            }
            _ => {
                if let Some(cam) = &mut world.client_camera {
                    cam.error();
                }
                if let Some(tel) = &mut world.telemetry {
                    tel.error();
                }
            }
        },
        id::REPLAY_STATE_WORD if want_camera => match envelope.decode_for_format(format) {
            Ok(Some(Message::ReplayNotice(notice))) => {
                if let mpi::ReplayNoticeKind::StateWord(Some(mode)) = notice.kind
                    && let Some(cam) = &mut world.client_camera
                {
                    cam.mode(mode, at);
                }
            }
            _ => {
                if let Some(cam) = &mut world.client_camera {
                    cam.error();
                }
            }
        },
        id::REPLAY_CAMERA_STATE if want_camera => match envelope.decode_for_format(format) {
            Ok(Some(Message::ReplayCameraState(state))) => {
                let reference = match state.flag_6 {
                    Some(true) => match state.attached_entity() {
                        Some(id) => match world.live_entity_episode(id) {
                            Some(episode) => {
                                crate::client_camera::CameraReference::Attached(episode)
                            }
                            None => {
                                crate::client_camera::CameraReference::AttachedUnresolved(Some(id))
                            }
                        },
                        None => crate::client_camera::CameraReference::AttachedUnresolved(None),
                    },
                    Some(false) => {
                        let hero = world
                            .client_camera
                            .as_ref()
                            .and_then(|cam| cam.local_player_slot())
                            .and_then(|slot| world.player_live_vehicle(slot));
                        match hero {
                            Some((episode, Some(unit_state))) if unit_state.is_dead() => {
                                crate::client_camera::CameraReference::HeroNonAlive {
                                    episode,
                                    state: unit_state,
                                }
                            }
                            Some((episode, _)) => {
                                crate::client_camera::CameraReference::Hero(episode)
                            }
                            None => crate::client_camera::CameraReference::Unavailable,
                        }
                    }
                    None => crate::client_camera::CameraReference::Unavailable,
                };
                if let Some(cam) = &mut world.client_camera {
                    cam.sample(&state, reference, at);
                }
            }
            _ => {
                if let Some(cam) = &mut world.client_camera {
                    cam.error();
                }
            }
        },
        id::REPLAY_FLOAT_BANK if want_telemetry => match envelope.decode_for_format(format) {
            Ok(Some(Message::ReplayFloatBank(bank))) => {
                let episode = world
                    .telemetry
                    .as_ref()
                    .and_then(|tel| tel.local_player_slot())
                    .and_then(|slot| world.player_live_vehicle(slot))
                    .map(|(episode, _)| episode);
                if let Some(tel) = &mut world.telemetry {
                    tel.sample(bank, episode, at);
                }
            }
            _ => {
                if let Some(tel) = &mut world.telemetry {
                    tel.error();
                }
            }
        },
        _ => {}
    }
}

/// Messages of [`crate::vehicle_state`]. Other classes are not decoded.
fn apply_state_message(
    format: u32,
    class: u32,
    message: &ecs::EntityMessage<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    use ecs::message_class::{DAMAGE_PART_RESTORED, DAS_NET_EVENT, REPAIR_SYSTEM_NET_SYNC};
    if ![DAS_NET_EVENT, REPAIR_SYSTEM_NET_SYNC, DAMAGE_PART_RESTORED].contains(&class) {
        return;
    }
    let vehicle = world.entity_episode(message.entity);
    let Some(states) = &mut world.states else {
        return;
    };
    match ecs::MessageBody::read_for_format(format, class, &message.body) {
        Ok(ecs::MessageBody::RepairSystemNetSync(m)) => {
            states.repair(vehicle, m.remaining_repair_seconds, at);
        }
        Ok(ecs::MessageBody::DamagePartRestored(m)) => {
            let part = RestoredPart {
                part_id: m.part_id,
                global_part_id: m.global_part_id,
                target_relative_hp: m.target_relative_hp,
            };
            states.restored(vehicle, part, at);
        }
        Ok(ecs::MessageBody::DasNetEvent(event)) => match event.name() {
            Some("EventAmmoStowageNetSync") => match event.ammo_stowage() {
                Ok(Some(stowage)) => states.stowage(vehicle, &stowage, at),
                _ => states.error(),
            },
            Some("EventFireSystemNetSync" | "EventExtinguishSystemNetSync") => {
                use ecs::DasNetSimpleEvent::{ExtinguishSystemNetSync, FireSystemNetSync};
                match event.simple_event() {
                    Ok(Some((FireSystemNetSync { is_burning, data }, _))) => {
                        states.fire(vehicle, is_burning, &data, at);
                    }
                    Ok(Some((event @ ExtinguishSystemNetSync { .. }, _))) => {
                        states.extinguisher(vehicle, &event, at);
                    }
                    _ => states.error(),
                }
            }
            _ => {}
        },
        _ => states.error(),
    }
}

/// Reflected variables of [`crate::vehicle_state`].
fn apply_state_vars(
    format: u32,
    unit: mpi::ObjectId,
    vars: &ecs::IdFields<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    let category = unit.category();
    for &(id, bits) in &vars.fields {
        let replenishment = ReplenishmentKind::of_variable(id);
        let is_state = match id {
            var::CREW_LAYOUT => true,
            var::HEALING_CREW_PART | var::TIME_TO_HEALING_CREW | var::IS_CREW_REGENERATING => {
                category == 1
            }
            // Aircraft have other variables with these IDs.
            _ => category == 1 && replenishment.is_some(),
        };
        if !is_state {
            continue;
        }
        let value = match id {
            // Only tanks have this ID, so the variables themselves tell the type.
            var::IS_CREW_REGENERATING => reflection::subclass_unit_type(vars, None)
                .and_then(|kind| reflection::subclass_var_for_format(format, kind, id)),
            _ => reflection::object_var_for_format(format, category, id),
        };
        let value = value.and_then(|def| def.read(bits));
        let entity = unit.unit_entity().ok_or(Issue::ReflectionReference);
        let vehicle = entity.and_then(|e| world.entity_episode(e));
        let Some(states) = &mut world.states else {
            return;
        };
        match (value, replenishment) {
            (Some(VarValue::CrewLayout(layout)), _) => states.crew(vehicle, &layout, at),
            (Some(VarValue::F32(seconds)), Some(kind)) => {
                states.replenishment(vehicle, kind, seconds, at);
            }
            (Some(VarValue::F32(seconds)), None) => states.healing(vehicle, seconds, at),
            (Some(VarValue::U16(part)), _) => states.healing_part(vehicle, part, at),
            (Some(VarValue::Bool(is_on)), _) => states.regenerating(vehicle, is_on, at),
            _ => states.error(),
        }
    }
}

/// Sensor targets of a movement record.
fn apply_targets(
    index: u16,
    targets: &aircraft::Targets<'_>,
    provenance: Provenance,
    at: PacketProvenance,
    world: &mut World,
) {
    if !world.weapons.as_ref().is_some_and(|w| w.records.targets) || targets.count == 0 {
        return;
    }
    let vehicle = world.unit_episode(index);
    for target in targets.iter() {
        let mut track = weapons::track(&target);
        track.object = target
            .word_b
            .map(|word| world.tracked_object(word, track.measured_seconds));
        if let Some(w) = &mut world.weapons {
            w.target(vehicle, track, at, provenance);
        }
    }
}

/// Explosions, which name their projectile.
fn apply_projectile_message(
    format: u32,
    class: u32,
    message: &ecs::EntityMessage<'_>,
    at: PacketProvenance,
    projectiles: &mut projectiles::State,
) {
    use ecs::message_class::{MSG_5EF9D823, PROJECTILE_PHYS_PARTIAL_STATE, PROJECTILE_PHYS_STATE};
    match class {
        MSG_5EF9D823 => match ecs::MessageBody::read_for_format(format, class, &message.body) {
            Ok(ecs::MessageBody::Msg5EF9D823(m)) => projectiles.explode(&m, at),
            _ => projectiles.error(),
        },
        PROJECTILE_PHYS_STATE | PROJECTILE_PHYS_PARTIAL_STATE => projectiles.physics_snapshot(),
        _ => {}
    }
}

/// Samples, and hit cameras, which name a projectile with a turret index.
fn is_projectile_message(envelope: &mpi::Envelope<'_>) -> bool {
    match envelope.message {
        id::PROJECTILE_SYNC | id::CLIENT_PROJECTILE_SYNC => envelope.object.raw == mpi::GAME_OBJECT,
        id::HIT_CAMERA => matches!(envelope.object.category(), 0 | 1),
        _ => false,
    }
}

fn apply_projectile_mpi(
    format: u32,
    envelope: &mpi::Envelope<'_>,
    at: PacketProvenance,
    world: &mut World,
) {
    let message = envelope.decode_for_format(format);
    let offender = match &message {
        Ok(Some(Message::HitCamera(camera))) => camera
            .offender_ref()
            .and_then(|unit| world.unit_target(unit).episode()),
        _ => None,
    };
    let Some(projectiles) = &mut world.projectiles else {
        return;
    };
    match message {
        Ok(Some(Message::ProjectileSync(sync))) => {
            for record in sync.records() {
                match record {
                    Ok(record) => projectiles.sample(&record, at),
                    Err(_) => projectiles.error(),
                }
            }
        }
        Ok(Some(Message::HitCamera(camera))) => {
            // Most name a round of a gun, which is no entity.
            let Some(projectile) = camera.projectile.filter(|&p| projectiles.is_live(p)) else {
                return;
            };
            match camera.data() {
                // -1 and 255 name no turret.
                Some(Ok(data)) => {
                    let index = u8::try_from(data.offender_turret_index).ok();
                    if let Some(index) = index.filter(|&t| t != u8::MAX) {
                        let turret = projectiles::CameraTurret {
                            offender,
                            index,
                            props: match data.projectile_props {
                                ProjectileProps::PropsId(props) => Some(props),
                                ProjectileProps::Inline(_) => None,
                            },
                        };
                        projectiles.camera(projectile, turret, at);
                    }
                }
                _ => projectiles.error(),
            }
        }
        _ => projectiles.error(),
    }
}

/// Messages the timeline decodes. None of them changes reconstruction state.
fn is_gameplay(envelope: &mpi::Envelope<'_>) -> bool {
    let category = envelope.object.category();
    match envelope.message {
        id::KILL | id::AWARD | id::SEVERE_DAMAGE | id::CRITICAL_DAMAGE => {
            envelope.object.raw == mpi::GAME_OBJECT
        }
        id::HIT_CONTEXT | id::CLIENT_HIT_CONTEXT | id::UNIT_DEAD | id::UNIT_RESPAWN => {
            matches!(category, 0 | 1)
        }
        id::COMPACT_HEALTH => matches!(category, 16 | 17),
        _ => false,
    }
}

fn notice(world: &World, d: &mpi::Damage<'_>) -> timeline::DamageNotice {
    timeline::DamageNotice {
        victim: d.victim_ref().map(|r| world.unit_target(r)),
        offender_player: d.offender_player,
        offender: d.offender_ref().map(|r| world.unit_target(r)),
        offender_vehicle: d.offender_vehicle.as_deref().map(Box::from),
    }
}

fn round_start(
    number: u32,
    [horizontal_speed, vertical_speed]: [f32; 2],
    altitude: Option<f32>,
    world: &World,
) -> Option<timeline::RoundStart> {
    // Streams before version 9 have no altitude, and the speed at the hit in this place.
    let altitude = altitude?;
    world.is_round(number).then_some(timeline::RoundStart {
        horizontal_speed,
        vertical_speed,
        altitude,
    })
}

fn hit_detail(
    data: &wrpl::hit_context::HitContextData<'_>,
    world: &mut World,
) -> (timeline::HitDetail, Vec<timeline::PartChange>) {
    let (mut parts_reduced, mut parts_zeroed) = (0, 0);
    let mut reduced = Vec::new();
    let mut invalid_grade = false;
    for (part, index) in data.parts().into_iter().flatten().zip(0..) {
        // Pre-hit HP is exact. The post-hit value can be a grade.
        let pre = part.pre_hp_fixed();
        let Some(post) = part.post_hp() else {
            invalid_grade = true;
            continue;
        };
        if let Some((Ordering::Less, change)) = part_change(index, PartHp::Exact(pre), post) {
            parts_reduced += 1;
            reduced.push(change);
        }
        parts_zeroed += u16::from(pre != 0 && *post.hp_range().end() == 0);
    }
    if invalid_grade {
        // The part is not counted. The entry keeps the rest.
        world.timeline_issue(TimelineIssue::HitContextDetail);
    }
    let detail = timeline::HitDetail {
        mission_seconds: data.time,
        projectile_uid: data.projectile_uid,
        props: data.props_id_raw,
        weapon: WeaponPosition(data.weapon_index),
        position: data.pos,
        flight: timeline::HitFlight {
            is_explosion: data.just_explosion,
            direction: data.dir,
            speed: data.speed,
            distance_from_launch: data.shot_distance,
            start: round_start(
                data.projectile_uid,
                data.start_vel,
                data.start_altitude,
                world,
            ),
        },
        part_count: data.part_count(),
        parts_reduced,
        parts_zeroed,
    };
    (detail, reduced)
}

fn client_hit_detail(
    data: &wrpl::hit_context::ClientHitContextData<'_>,
    world: &World,
) -> (timeline::ClientHitDetail, Vec<timeline::PartChange>) {
    let (mut parts_reduced, mut parts_zeroed) = (0, 0);
    let mut reduced = Vec::new();
    for (part, index) in data.parts().into_iter().flatten().zip(0..) {
        // Both values are exact in the client message.
        let (pre, post) = (part.pre_hp_fixed(), part.post_hp_fixed());
        let change = part_change(index, PartHp::Exact(pre), PartHp::Exact(post));
        if let Some((Ordering::Less, change)) = change {
            parts_reduced += 1;
            reduced.push(change);
        }
        parts_zeroed += u16::from(pre != 0 && post == 0);
    }
    let detail = timeline::ClientHitDetail {
        role: timeline::ClientDamageRole::from_wire(data.damage_role),
        mission_seconds: data.time,
        projectile_uid: data.projectile_uid,
        position: data.pos,
        flight: timeline::HitFlight {
            is_explosion: data.just_explosion,
            direction: data.dir,
            speed: data.speed,
            distance_from_launch: data.shot_distance,
            start: round_start(
                data.projectile_uid,
                data.start_vel,
                data.start_altitude,
                world,
            ),
        },
        part_count: data.part_count(),
        parts_reduced,
        parts_zeroed,
    };
    (detail, reduced)
}

fn apply_ground(
    sync: GroundSync<'_>,
    resolver: &mut Resolver,
    stream: Stream,
    partial: bool,
    at: PacketProvenance,
    world: &mut World,
) -> Result<()> {
    let (source, metric) = match stream {
        Stream::F074 => (GroundSource::F074, Metric::GroundRecordF074),
        Stream::F073 => (GroundSource::F073, Metric::GroundRecordF073),
    };
    let mission_seconds = sync.time();
    // Every record passes through the stream's history, whether or not it
    // resolves to a live entity or carries any movement.
    let mut records = resolver.records(stream, &sync);
    while let Some(resolved) = records.next_record() {
        let Some(resolved) = recover(resolved, Issue::GroundDecode, at, world)? else {
            return Ok(());
        };
        world.note(metric);
        // The loads are outside of the delta, so they need no base.
        if world.states.is_some()
            && let Some(loads) = resolved.record.weapon_loads()
        {
            let vehicle = world.unit_episode(resolved.record.id);
            if let Some(states) = &mut world.states {
                states.turret_loads(vehicle, loads, at);
            }
        }
        let (state, provenance) = match &resolved.resolution {
            Resolution::Inline(state) => (*state, Provenance::Observed),
            Resolution::Complete(state) => (state, Provenance::Observed),
            Resolution::Delta(state) => (state, Provenance::Reconstructed),
            Resolution::NoPayload => {
                world.note(Metric::GroundNoPayload);
                continue;
            }
            Resolution::MissingBase { .. } => {
                world.issue(
                    if partial {
                        Issue::GroundBaseBeforeEntry
                    } else {
                        Issue::MissingGroundBase
                    },
                    at,
                );
                continue;
            }
            Resolution::Malformed(_) => {
                world.issue(Issue::GroundDecode, at);
                continue;
            }
        };
        apply_ground_state(
            resolved.record.id,
            state,
            source,
            mission_seconds,
            provenance,
            at,
            world,
        );
    }
    recover(records.finish(), Issue::GroundDecode, at, world)?;
    Ok(())
}

fn apply_ground_state(
    index: u16,
    state: &ground_sync::UnitState<'_>,
    source: GroundSource,
    mission_seconds: f32,
    provenance: Provenance,
    at: PacketProvenance,
    world: &mut World,
) {
    if world.weapons.as_ref().is_some_and(|w| w.records.turrets) {
        let vehicle = world.unit_episode(index);
        let hull = state.motion.as_ref().map(|m| m.rotation);
        let record = (source, state.unit_version, hull);
        if let Some(w) = &mut world.weapons {
            w.turrets(vehicle, state.slots, record, at, provenance);
        }
    }
    apply_targets(index, &state.targets, provenance, at, world);
    let Some(motion) = &state.motion else {
        world.note(Metric::GroundNoMotion);
        return;
    };
    if matches!(motion.position, Position::Packed(_)) {
        world.issue(Issue::MissingGroundHeightDatum, at);
    }
    let motion = Motion::Ground(GroundState {
        source,
        mission_seconds,
        unit_version: state.unit_version,
        position: motion.position,
        rotation: motion.rotation,
        velocity: motion.velocity,
    });
    world.motion(index, motion, provenance, at);
}

fn apply_components<'a>(
    values: impl Iterator<Item = Result<ecs::ComponentValue<'a>>>,
    entity: ecs::EntityId,
    creation: bool,
    at: PacketProvenance,
    world: &mut World,
) -> Result<bool> {
    for value in values {
        match recover(value, Issue::EcsComponent, at, world)? {
            Some(ecs::ComponentValue::UnitStorage(storage)) => world.storage(entity, &storage, at),
            Some(value) if world.projectiles.is_some() => {
                use ecs::ComponentValue as V;
                let (class, descriptor) = match &value {
                    V::Rocket(p) => (ProjectileClass::Rocket, p),
                    V::Bomb(p) => (ProjectileClass::Bomb, p),
                    V::Torpedo(p) => (ProjectileClass::Torpedo, p),
                    V::Payload(p) => (ProjectileClass::Payload, p),
                    V::Jettisoned(p) => (ProjectileClass::Jettisoned, p),
                    _ => continue,
                };
                if creation {
                    world.projectile(entity, class, descriptor, at);
                } else if let Some(projectiles) = &mut world.projectiles {
                    projectiles.unused(descriptor.time, at);
                }
            }
            Some(_) => (),
            None => return Ok(false),
        }
    }
    Ok(true)
}

fn finish_components(
    result: Result<Option<ecs::Undecoded<'_>>>,
    at: PacketProvenance,
    world: &mut World,
) -> Result<()> {
    if recover(result, Issue::EcsComponent, at, world)?
        .flatten()
        .is_some()
    {
        world.issue(Issue::EcsComponent, at);
    }
    Ok(())
}

fn finish_ecs(
    result: Result<u64>,
    padding: u64,
    at: PacketProvenance,
    world: &mut World,
) -> Result<()> {
    if recover(result, Issue::EcsDecode, at, world)?.is_some_and(|bits| bits > padding) {
        world.issue(Issue::EcsDecode, at);
    }
    Ok(())
}

fn recover<T>(
    result: Result<T>,
    issue: Issue,
    at: PacketProvenance,
    world: &mut World,
) -> Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err @ Error::LimitExceeded { .. }) => Err(err),
        Err(_) => {
            world.issue(issue, at);
            Ok(None)
        }
    }
}
