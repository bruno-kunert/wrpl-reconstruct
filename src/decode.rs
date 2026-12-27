use std::cmp::Ordering;

use wrpl::damage_model::PartHp;
use wrpl::ground_sync::{self, GroundSync, Position, Resolution, Resolver, Stream};
use wrpl::mpi::{self, Message, id};
use wrpl::recording::{PacketProvenance, RecordingPacket};
use wrpl::reflection::{self, Reflection, VarValue};
use wrpl::{Error, Limits, PacketType, Result, aircraft, ecs, payload, version};

use crate::stats::Stat;
use crate::timeline::{self, GameplayKind, TimelineIssue, TimelineState};
use crate::world::{World, part_change};
use crate::{
    AircraftState, GroundSource, GroundState, Issue, Metric, Motion, PlayerSlot, Provenance,
    UnitState,
};

/// Reflected variables this crate reads, by object category.
mod var {
    /// Categories 0 and 1.
    pub(super) const UNIT_STATE: u16 = 22;
    /// Category 14.
    pub(super) const PLAYER_UID: u16 = 2;
    pub(super) const TEAM: u16 = 9;
    pub(super) const OWNED_UNIT_REF: u16 = 34;
    pub(super) const ROUND_SCORE: u16 = 38;
    pub(super) const PLAYER_STAT: u16 = 39;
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
                        let (detail, parts) = client_hit_detail(&data);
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
        part_count: data.part_count(),
        parts_reduced,
        parts_zeroed,
    };
    (detail, reduced)
}

fn client_hit_detail(
    data: &wrpl::hit_context::ClientHitContextData<'_>,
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
    at: PacketProvenance,
    world: &mut World,
) -> Result<bool> {
    for value in values {
        match recover(value, Issue::EcsComponent, at, world)? {
            Some(ecs::ComponentValue::UnitStorage(storage)) => world.storage(entity, &storage, at),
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
