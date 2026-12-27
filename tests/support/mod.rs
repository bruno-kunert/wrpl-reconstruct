//! Builders for synthetic recordings, written from the parser's decoders.
//! Shared by the tests and the `demo_recording` example. Each user needs only
//! some of them.
#![allow(dead_code)]

use wrpl::ecs::{self, EntityId};
use wrpl::mpi::{GAME_OBJECT, id};
use wrpl::version::FORMAT_18C37;
use wrpl::{FILE_ID, HEADER_LEN, PacketType};

#[derive(Default)]
pub struct Bits {
    pub bytes: Vec<u8>,
    pub len: u32,
}

impl Bits {
    pub fn put(&mut self, value: u32, n: u32) {
        for shift in (0..n).rev() {
            if self.len.is_multiple_of(8) {
                self.bytes.push(0);
            }
            *self.bytes.last_mut().unwrap() |= ((value >> shift & 1) as u8) << (7 - self.len % 8);
            self.len += 1;
        }
    }

    pub fn bytes(&mut self, data: &[u8]) {
        for &v in data {
            self.put(u32::from(v), 8);
        }
    }

    pub fn align(&mut self) {
        self.put(0, self.len.next_multiple_of(8) - self.len);
    }

    pub fn append(&mut self, other: &Bits) {
        for k in 0..other.len {
            self.put(u32::from(other.bytes[k as usize / 8] >> (7 - k % 8) & 1), 1);
        }
    }

    pub fn of(data: &[u8]) -> Self {
        let mut w = Self::default();
        w.bytes(data);
        w
    }
}

pub fn leb(mut value: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    while value >= 128 {
        bytes.push(value as u8 | 0x80);
        value >>= 7;
    }
    bytes.push(value as u8);
    bytes
}

pub fn fields(input: &[(u16, &[u8], u32)]) -> Bits {
    let width = 16 - input.iter().map(|f| f.0).max().unwrap().leading_zeros();
    let size_offset = 4
        + input.iter().map(|f| f.2).sum::<u32>().div_ceil(8)
        + (input.len() as u32 * width).div_ceil(8);
    let mut w = Bits::default();
    w.bytes(&(size_offset as u16).to_le_bytes());
    w.bytes(&((width as u16) << 12 | input.len() as u16).to_le_bytes());
    for &(_, data, len) in input {
        for k in 0..len {
            w.put(u32::from(data[k as usize / 8] >> (7 - k % 8) & 1), 1);
        }
    }
    w.align();
    for &(id, ..) in input {
        w.put(u32::from(id), width);
    }
    w.align();
    for &(_, _, len) in input {
        w.put(0, 3);
        w.bytes(&leb(len));
    }
    w
}

pub fn wire_entity(id: EntityId) -> [u8; 2] {
    ((id.index() as u16) << 2 | (id.generation() as u16) << 1 | 1).to_le_bytes()
}

pub fn create(id: EntityId, define: bool, index: u16, owner: i32, unit_type: u8) -> Vec<u8> {
    create_model(id, define, index, owner, unit_type, None)
}

/// A UnitStorage string: its length and bytes.
pub fn string(value: &[u8]) -> Vec<u8> {
    [leb(value.len() as u32), value.to_vec()].concat()
}

pub fn create_model(
    id: EntityId,
    define: bool,
    index: u16,
    owner: i32,
    unit_type: u8,
    model: Option<&[u8]>,
) -> Vec<u8> {
    let (index, owner) = (u32::from(index).to_le_bytes(), owner.to_le_bytes());
    let model = model.map(string);
    let mut input: Vec<(u16, &[u8], u32)> = vec![(0, &index, 32)];
    let unit_types = [unit_type];
    input.push((3, &unit_types, 8));
    if let Some(model) = &model {
        input.push((6, model, 8 * model.len() as u32));
    }
    input.extend([(13, &owner[..], 32), (14, &[0x80][..], 1)]);
    let storage = fields(&input);
    let mut block = vec![0]; // template id
    if define {
        block.extend([1, b'v', 1, 0, 0]); // name, component count, component index
        let (name, ty) = if unit_type == 0 {
            (b"unit_storage__aircraft".as_slice(), 0)
        } else {
            (b"unit_storage__tank".as_slice(), 1)
        };
        block.extend(ecs::fnv1a(name).to_le_bytes());
        block.extend(ecs::type_hash::UNIT_STORAGE[ty].to_le_bytes());
    }
    block.extend([0, 1, 0]); // no strings, one component, first index delta
    block.extend(leb(storage.len));
    block.extend(storage.bytes);
    let mut data = vec![ecs::kind::CREATION, 0];
    data.extend(wire_entity(id));
    data.extend(leb(block.len() as u32));
    data.extend(block);
    data
}

pub fn update_storage(id: EntityId, fields: Bits) -> Vec<u8> {
    let mut update = Bits::default();
    update.put(1, 1); // one change, using the construction's component index 0
    update.bytes(&[0]);
    update.bytes(&leb(fields.len));
    update.bytes(&fields.bytes);
    update.put(0, 1); // end of changes
    let mut packet = Bits::default();
    packet.bytes(&[ecs::kind::REPLICATION, 0, 0, 0, 0, 0, 0]);
    packet.put(1, 1); // one update block
    packet.bytes(&wire_entity(id));
    packet.bytes(&leb(update.bytes.len() as u32));
    packet.bytes(&update.bytes);
    packet.put(0, 1); // end of update blocks
    packet.bytes
}

pub fn destroy(id: EntityId) -> Vec<u8> {
    [vec![ecs::kind::DESTRUCTION, 0], wire_entity(id).to_vec()].concat()
}

pub fn mpi(message: u16, body: &[u8]) -> Vec<u8> {
    [
        GAME_OBJECT.to_le_bytes().as_slice(),
        &message.to_le_bytes(),
        body,
    ]
    .concat()
}

pub fn reflection(recipient: &[u8], field: u16, bytes: &[u8]) -> Vec<u8> {
    let w = fields(&[(field, bytes, 8 * bytes.len() as u32)]);
    reflect(&[(recipient.to_vec(), w)])
}

pub fn owned(slot: u16, entity: EntityId) -> Vec<u8> {
    reflection(&(14 << 11 | slot).to_le_bytes(), 34, &wire_entity(entity))
}

pub fn status(id: EntityId, state: u16) -> Vec<u8> {
    let recipient = [&[0xff, 0x07][..], &leb(id.0)].concat();
    reflection(&recipient, 22, &state.to_le_bytes())
}

pub fn aircraft(format: u32, index: u16) -> Vec<u8> {
    aircraft_at(format, index, [1.0, 2.0, 3.0])
}

pub fn aircraft_at(format: u32, index: u16, position: [f32; 3]) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(1, 1);
    w.bytes(&leb(u32::from(index)));
    w.put(0, 3); // body present, both flags clear
    w.put(0, 1);
    w.bytes(&[0; 4]);
    w.put(0, 2);
    w.put(0, 8); // no weapons
    for p in position {
        w.bytes(&p.to_le_bytes());
    }
    w.bytes(&[0; 8]);
    w.align();
    w.bytes(&[0; 7]);
    if format == FORMAT_18C37 {
        w.put(0, 1);
    }
    w.bytes(&[0; 3]); // engines, sensors, countermeasures
    w.put(0, 6); // targets, pair and optional length block
    w.put(1, 1);
    w.bytes(&leb(u32::from(wrpl::aircraft::END_ID)));
    w.bytes(&[0; 12]);
    w.bytes
}

/// A ground state at (4, 5, 6) for unit index 7.
pub fn motion() -> Vec<u8> {
    let mut w = Bits::default();
    w.bytes(&[9]);
    w.put(1, 1); // unit version and motion present
    w.bytes(&[0; 6]);
    w.put(0, 1);
    w.put(1, 1); // packed angles, absolute position
    for p in [4.0_f32, 5.0, 6.0] {
        w.bytes(&p.to_le_bytes());
    }
    w.bytes(&[0; 9]);
    w.put(0, 1);
    w.bytes(&[0]); // velocity, angular and optional drive absent
    w.put(0, 5); // X (and its two absent flags), Y, list
    w.put(0, 2);
    w.bytes(&[0; 2]);
    w.put(0, 4); // no slots, sensors, countermeasures or targets
    w.bytes
}

/// A delta that repeats `raw`. Each 4-bit RLE code 4 emits one zero byte.
pub fn zero_delta(raw: &[u8]) -> Vec<u8> {
    let mut delta = vec![0x44; raw.len().div_ceil(2)];
    let even = raw.len().is_multiple_of(2);
    delta.push(if even { 0xde } else { 0x6f });
    delta
}

pub fn ground(format: u32, message: u16, seq: u16, dist: u8, data: &[u8]) -> Vec<u8> {
    let mut w = Bits::default();
    w.bytes(&[7, 0, 8, 0]);
    w.bytes(&400.0_f32.to_le_bytes());
    w.bytes(&[0, 0]);
    w.put(1, 1);
    w.put(0, 6);
    w.bytes(&[0]); // unit present, flags clear, no slots
    w.put(1, 1);
    w.put(u32::from(dist == 0), 1);
    w.put(u32::from(dist), 5);
    w.put(u32::from(seq & 255), 8);
    w.put(u32::from(seq >> 8), 5);
    w.bytes(&leb(data.len() as u32));
    w.align();
    w.bytes(data);
    w.put(0, 3);
    w.align();
    if format == FORMAT_18C37 {
        w.put(0, 1);
        w.align();
    }
    mpi(message, &[leb(w.len), w.bytes].concat())
}

pub type Packet = (PacketType, Option<u32>, Vec<u8>);
pub fn part(format: u32, number: u16, recorder: i32, packets: Vec<Packet>) -> Vec<u8> {
    let mut header = vec![0; HEADER_LEN];
    header[0..4].copy_from_slice(&FILE_ID.to_le_bytes());
    header[4..8].copy_from_slice(&format.to_le_bytes());
    header[740..742].copy_from_slice(&number.to_le_bytes());
    header[932..936].copy_from_slice(&recorder.to_le_bytes());
    let bodies: Vec<Vec<u8>> = packets
        .into_iter()
        .map(|(kind, time, data)| {
            let kind = kind as u16 | if time.is_none() { 0x10 } else { 0 };
            let time = time.map_or(Vec::new(), |t| t.to_le_bytes().to_vec());
            [&kind.to_le_bytes()[..], &time, &data].concat()
        })
        .collect();
    raw_part(&header, &bodies)
}

/// A part from its header and packets of less than 8 KiB.
pub fn raw_part(header: &[u8], packets: &[Vec<u8>]) -> Vec<u8> {
    let mut raw = Vec::new();
    for body in packets {
        if body.len() < 0x40 {
            raw.push(0x80 | body.len() as u8);
        } else {
            raw.extend((body.len() as u16 | 0x4000).to_be_bytes());
        }
        raw.extend(body);
    }
    let level = ruzstd::encoding::CompressionLevel::Fastest;
    let stream = ruzstd::encoding::compress_to_vec(&raw[..], level);
    [header, &stream].concat()
}

pub fn next(number: u16) -> Packet {
    (PacketType::NextSegment, None, number.to_le_bytes().to_vec())
}

pub fn end(time: u32) -> Packet {
    (PacketType::EndMarker, Some(time), vec![])
}

/// Several reflectable objects in one uncompressed `0xF0AA` list.
pub fn reflect(objects: &[(Vec<u8>, Bits)]) -> Vec<u8> {
    let mut data = (objects.len() as u16).to_le_bytes().to_vec();
    for (recipient, w) in objects {
        data.extend(((recipient.len() + w.bytes.len()) as u16).to_le_bytes());
        data.extend(recipient);
        data.extend(&w.bytes);
    }
    mpi(id::REFLECTABLES_UNCOMPRESSED, &data)
}

/// MPI field table (`mpi::FieldTable`): fields in ascending index order.
pub fn table(input: &[(u8, Bits)]) -> Vec<u8> {
    let mask = input.iter().fold(0u32, |m, (i, _)| m | 1 << i);
    let mut data = Bits::default();
    for (_, value) in input {
        data.append(value);
    }
    data.align();
    let mut sizes = Bits::default();
    for (_, value) in input {
        match [1, 8, 16, 32, 64, 96, 128]
            .iter()
            .position(|&n| n == value.len)
        {
            Some(code) => sizes.put(code as u32 + 1, 3),
            None => {
                sizes.put(0, 3);
                sizes.bytes(&leb(value.len));
            }
        }
    }
    sizes.align();
    let mask = leb(mask);
    let offset = (2 + mask.len() + data.bytes.len()) as u16;
    [
        offset.to_le_bytes().as_slice(),
        &mask,
        &data.bytes,
        &sizes.bytes,
    ]
    .concat()
}

/// Unit recipient through the object extension (`ObjectId::unit_entity`).
pub fn unit_object(category: u16, entity: EntityId) -> Vec<u8> {
    [
        (category << 11 | 0x7ff).to_le_bytes().as_slice(),
        &leb(entity.0),
    ]
    .concat()
}

pub fn mpi_to(object: &[u8], message: u16, body: &[u8]) -> Vec<u8> {
    [object, &message.to_le_bytes(), body].concat()
}

pub fn i32f(v: i32) -> Bits {
    Bits::of(&v.to_le_bytes())
}

pub fn u16f(v: u16) -> Bits {
    Bits::of(&v.to_le_bytes())
}

/// `0xF058`: credited slot 3, victim hint -1, bomb, death reason 5.
pub fn kill(victim: u16, offender: u16) -> Vec<u8> {
    kill_by(3, victim, offender)
}

pub fn kill_by(player: i32, victim: u16, offender: u16) -> Vec<u8> {
    mpi(
        id::KILL,
        &table(&[
            (1, i32f(player)),
            (3, u16f(victim)),
            (4, u16f(offender)),
            (5, i32f(-1)),
            (6, Bits::of(&[2])),
            (11, i32f(5)),
        ]),
    )
}

/// `0xF058` with the offender's vehicle name.
pub fn kill_from(player: i32, victim: u16, offender: u16, vehicle: &[u8]) -> Vec<u8> {
    mpi(
        id::KILL,
        &table(&[
            (1, i32f(player)),
            (2, Bits::of(&string(vehicle))),
            (3, u16f(victim)),
            (4, u16f(offender)),
        ]),
    )
}

/// `0xF157` with the offender's vehicle name.
pub fn damage_from(player: i32, victim: u16, offender: u16, vehicle: &[u8]) -> Vec<u8> {
    mpi(
        id::SEVERE_DAMAGE,
        &table(&[
            (1, u16f(victim)),
            (2, i32f(player)),
            (3, Bits::of(&string(vehicle))),
            (4, u16f(offender)),
        ]),
    )
}

/// `0xF157` / `0xF056`: victim, credited slot 4, offender unit.
pub fn damage(message: u16, victim: u16, offender: u16) -> Vec<u8> {
    mpi(
        message,
        &table(&[(1, u16f(victim)), (2, i32f(4)), (4, u16f(offender))]),
    )
}

pub fn award(player: i32, name: &[u8], stage: i32, wp: i32, exp: i32) -> Vec<u8> {
    mpi(
        id::AWARD,
        &table(&[
            (1, i32f(player)),
            (2, Bits::of(&string(name))),
            (3, i32f(stage)),
            (4, i32f(wp)),
            (5, i32f(exp)),
        ]),
    )
}

/// `0xF030` at (1, 2, 3), in the air, from spawn base 4.
pub fn respawn(unit: EntityId) -> Vec<u8> {
    let mut position = Bits::default();
    for p in [1.0_f32, 2.0, 3.0] {
        position.bytes(&p.to_le_bytes());
    }
    let mut in_air = Bits::default();
    in_air.put(1, 1);
    let body = table(&[(2, position), (6, in_air), (8, i32f(4))]);
    mpi_to(&unit_object(1, unit), id::UNIT_RESPAWN, &body)
}

/// A type-3 packet: sender, text, code, two flags and an empty string.
pub fn chat(sender: &[u8], text: &[u8]) -> Vec<u8> {
    let mut w = Bits::default();
    for s in [sender, text] {
        w.bytes(&leb(s.len() as u32));
        w.bytes(s);
    }
    w.bytes(&[1]);
    w.put(0, 2);
    w.bytes(&[0]);
    w.bytes
}

/// HitContext part health (`hit_context::PartHealth`).
#[derive(Clone, Copy)]
pub enum Hp {
    Unchanged,
    Zero,
    Damaged(Option<u16>, Option<u8>),
}

/// `0xF15F` to `victim` with a version-1 context stream.
pub fn hit(
    victim: EntityId,
    offender: u16,
    spawner: u16,
    time: f32,
    uid: u32,
    parts: &[Hp],
) -> Vec<u8> {
    let mut s = Bits::default();
    s.bytes(&1u16.to_le_bytes()); // version
    s.bytes(&time.to_le_bytes());
    s.bytes(&[0]); // props id
    s.bytes(&uid.to_le_bytes());
    // weapon, bullet set, ammo, 4 vectors, speed, travel, piercing, seed,
    // stability
    s.bytes(&[0; 96]);
    s.bytes(&[0]); // no turrets
    s.bytes(&leb(parts.len() as u32));
    for &p in parts {
        match p {
            Hp::Unchanged => s.put(0, 1),
            Hp::Zero => s.put(0b11, 2),
            Hp::Damaged(hp, grade) => {
                s.put(0b10, 2);
                s.put(u32::from(hp.is_some()), 1);
                if let Some(hp) = hp {
                    s.bytes(&hp.to_le_bytes());
                }
                s.put(u32::from(grade.is_some()), 1);
                if let Some(grade) = grade {
                    s.bytes(&[grade]);
                }
            }
        }
    }
    let mut stream = Bits::of(&leb(s.len));
    stream.bytes(&s.bytes);
    mpi_to(
        &unit_object(0, victim),
        id::HIT_CONTEXT,
        &table(&[(1, u16f(offender)), (2, stream), (3, u16f(spawner))]),
    )
}

pub fn simple_hit(victim: EntityId) -> Vec<u8> {
    hit(victim, 0xFFFF, 0xFFFF, 1.5, 77, &[Hp::Unchanged])
}

pub fn unit_dead(victim: EntityId) -> Vec<u8> {
    mpi_to(&unit_object(1, victim), id::UNIT_DEAD, &[])
}

/// `0xF0CB` on a damage-model recipient: `None` is the default (full) part,
/// `Some((grade, state))` a quantized one.
pub fn compact(
    category: u16,
    entity: EntityId,
    version: u8,
    parts: &[Option<(u8, u8)>],
) -> Vec<u8> {
    let mut s = Bits::default();
    s.bytes(&[version]);
    s.put(0, 1); // no metaparts
    s.bytes(&(parts.len() as u16).to_le_bytes());
    for p in parts {
        match *p {
            None => s.put(0, 1),
            Some((grade, state)) => {
                s.put(1, 1);
                s.put(u32::from(grade << 2 | state), 6);
            }
        }
    }
    let body = [leb(s.len), s.bytes].concat();
    mpi_to(&unit_object(category, entity), id::COMPACT_HEALTH, &body)
}

/// Type-8 class table: 40 received classes (6-bit ids), the two damage-part
/// classes sorted last.
pub fn class_sync() -> Vec<u8> {
    let hashes: Vec<u32> = (1..=38)
        .chain([
            ecs::message_class::DAMAGE_PART_KILLED,
            ecs::message_class::DAMAGE_PART_RESTORED,
        ])
        .collect();
    let mut t8 = (hashes.len() as u16).to_le_bytes().to_vec();
    t8.extend(hashes.iter().flat_map(|h| h.to_le_bytes()));
    t8.extend(0u16.to_le_bytes());
    t8
}

pub const PART_KILLED_ID: u32 = 38;
pub const PART_RESTORED_ID: u32 = 39;

pub fn ecs_message(entity: EntityId, message_id: u32, body: &[u8]) -> Vec<u8> {
    let mut w = Bits::default();
    w.bytes(&[ecs::kind::ENTITY_MSG]);
    w.bytes(&wire_entity(entity));
    w.put(message_id, 6);
    w.put(message_id.count_ones() % 2, 1);
    w.align();
    w.bytes(body);
    w.bytes
}

pub fn part_killed(entity: EntityId, part: i16, global: i16, word: u16) -> Vec<u8> {
    let body = [part.to_le_bytes(), global.to_le_bytes(), word.to_le_bytes()].concat();
    ecs_message(entity, PART_KILLED_ID, &body)
}

pub fn part_restored(entity: EntityId, part: i16, global: i16, hp: f32) -> Vec<u8> {
    let body = [
        part.to_le_bytes().as_slice(),
        &global.to_le_bytes(),
        &hp.to_le_bytes(),
    ]
    .concat();
    ecs_message(entity, PART_RESTORED_ID, &body)
}

/// Byte width of each `PlayerStat` (var 39) member, in wire order.
pub const PLAYER_STAT_WIDTHS: [usize; 24] = [
    2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 4, 4, 2, 2, 2, 2, 4, 2, 2, 2, 2, 2,
];

pub fn player_stat(values: &[i32; 24]) -> Vec<u8> {
    let mut stat = Vec::new();
    for (&v, &width) in values.iter().zip(&PLAYER_STAT_WIDTHS) {
        stat.extend(&v.to_le_bytes()[..width]);
    }
    stat
}

/// Category-14 player object: account (2), team (9), owned unit (34), round
/// score (38) and statistics (39), either kills and deaths only or every
/// member.
pub struct PlayerVars {
    pub slot: u16,
    pub account: Option<i64>,
    /// Sent with the account.
    pub name: &'static [u8],
    pub team: Option<u8>,
    pub owned: Option<EntityId>,
    pub score: Option<i32>,
    pub kills_deaths: Option<(i16, i16)>,
    pub stat: Option<[i32; 24]>,
}

impl PlayerVars {
    pub fn new(slot: u16) -> Self {
        Self {
            slot,
            account: None,
            name: b"p",
            team: None,
            owned: None,
            score: None,
            kills_deaths: None,
            stat: None,
        }
    }

    pub fn object(&self) -> (Vec<u8>, Bits) {
        let mut values: Vec<(u16, Vec<u8>)> = Vec::new();
        if let Some(account) = self.account {
            let mut uid = account.to_le_bytes().to_vec();
            let mut name = [0u8; 65];
            name[..self.name.len()].copy_from_slice(self.name);
            uid.extend(name);
            uid.extend([0; 16]);
            uid.push(9);
            values.push((2, uid));
        }
        if let Some(team) = self.team {
            values.push((9, vec![team]));
        }
        if let Some(owned) = self.owned {
            values.push((34, wire_entity(owned).to_vec()));
        }
        if let Some(score) = self.score {
            values.push((38, [score.to_le_bytes().as_slice(), &[0]].concat()));
        }
        if let Some((kills, deaths)) = self.kills_deaths {
            let mut stat = [0; 24];
            (stat[0], stat[2]) = (kills.into(), deaths.into());
            values.push((39, player_stat(&stat)));
        }
        if let Some(stat) = &self.stat {
            values.push((39, player_stat(stat)));
        }
        let input: Vec<(u16, &[u8], u32)> = values
            .iter()
            .map(|(id, v)| (*id, v.as_slice(), 8 * v.len() as u32))
            .collect();
        (
            (14 << 11 | self.slot).to_le_bytes().to_vec(),
            fields(&input),
        )
    }
}

pub fn players(objects: &[PlayerVars]) -> Vec<u8> {
    reflect(&objects.iter().map(PlayerVars::object).collect::<Vec<_>>())
}

pub fn intern(names: &mut Vec<Vec<u8>>, name: &[u8]) -> u32 {
    match names.iter().position(|n| n == name) {
        Some(i) => i as u32,
        None => {
            names.push(name.to_vec());
            names.len() as u32 - 1
        }
    }
}

/// Plain binary BLK with one `player` block per row: a `userId` string
/// (stored in the name map) and named int params.
pub fn results_blk(rows: &[(&str, &[(&str, i32)])]) -> Vec<u8> {
    let mut names = vec![b"player".to_vec(), b"userId".to_vec()];
    // (name id, type, value) per param, in block order.
    let mut params = Vec::new();
    for &(user_id, ints) in rows {
        let string = 0x8000_0000 | intern(&mut names, user_id.as_bytes());
        params.push((1, 1, string));
        for &(name, value) in ints {
            params.push((intern(&mut names, name.as_bytes()), 2, value as u32));
        }
    }
    let mut out = vec![1];
    out.extend(leb(names.len() as u32));
    let map: Vec<u8> = names
        .iter()
        .flat_map(|n| [n, b"\0".as_slice()].concat())
        .collect();
    out.extend(leb(map.len() as u32));
    out.extend(map);
    out.extend(leb(rows.len() as u32 + 1)); // blocks
    out.extend(leb(params.len() as u32));
    out.extend(leb(0)); // no param data
    for (name, kind, value) in params {
        out.extend((name | kind << 24).to_le_bytes());
        out.extend(value.to_le_bytes());
    }
    // Root: unnamed, no params, the rows as children.
    out.extend([0, 0]);
    out.extend(leb(rows.len() as u32));
    out.extend(leb(1));
    for (_, ints) in rows {
        out.push(1); // "player"
        out.extend(leb(ints.len() as u32 + 1));
        out.push(0); // no children
    }
    out
}

pub fn with_results(mut part: Vec<u8>, blk: &[u8]) -> Vec<u8> {
    let offset = part.len() as u32;
    part[684..688].copy_from_slice(&offset.to_le_bytes());
    part.extend(blk);
    part
}
