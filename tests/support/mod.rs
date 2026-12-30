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
    update(id, 0, &[leb(fields.len), fields.bytes].concat())
}

/// A replication packet with one changed component.
pub fn update(id: EntityId, component: u8, value: &[u8]) -> Vec<u8> {
    let mut update = Bits::default();
    update.put(1, 1); // one change
    update.bytes(&[component]);
    update.bytes(value);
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
    aircraft_with(format, index, position, &[])
}

/// With the rounds of each weapon, and those of its bullet sets.
pub fn aircraft_with(
    format: u32,
    index: u16,
    position: [f32; 3],
    weapons: &[(i32, &[i32])],
) -> Vec<u8> {
    let zigzag = |v: i32| leb(((v << 1) ^ (v >> 31)) as u32);
    let mut w = Bits::default();
    w.put(1, 1);
    w.bytes(&leb(u32::from(index)));
    w.put(0, 3); // body present, both flags clear
    w.put(0, 1);
    w.bytes(&[0; 4]);
    w.put(0, 2);
    w.bytes(&zigzag(weapons.len() as i32));
    for (rounds, sets) in weapons {
        w.bytes(&zigzag(*rounds));
        w.bytes(&zigzag(sets.len() as i32));
        for rounds in *sets {
            w.bytes(&zigzag(*rounds));
        }
    }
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
    ground_state([0; 3], &[], &[])
}

/// Words of a turret slot: yaw and elevation, commanded and current.
pub type Slot = Option<([i16; 2], [i8; 2])>;

/// A state with a packed heading, attitude and bank.
pub fn ground_state(hull: [i16; 3], slots: &[Slot], targets: &[Bits]) -> Vec<u8> {
    let mut w = Bits::default();
    w.bytes(&[9]);
    w.put(1, 1); // unit version and motion present
    for angle in hull {
        w.bytes(&angle.to_le_bytes());
    }
    w.put(0, 1);
    w.put(1, 1); // packed angles, absolute position
    for p in [4.0_f32, 5.0, 6.0] {
        w.bytes(&p.to_le_bytes());
    }
    w.bytes(&[0; 9]);
    w.put(0, 1);
    w.bytes(&[0]); // velocity, angular and optional drive absent
    w.put(0, 5); // X (and its two absent flags), Y, list
    w.put(u32::from(!slots.is_empty()), 1);
    w.put(0, 1);
    for slot in slots {
        w.put(0, 1 + 8 + 1 + 2);
        w.put(u32::from(slot.is_some()), 1);
        if let Some((commanded, current)) = slot {
            w.bytes(&commanded.map(i16::to_le_bytes).concat());
            w.bytes(&current.map(|c| c as u8));
            w.put(0, 1); // no extra angle
        }
    }
    w.bytes(&[0; 2]); // no sensors or countermeasures
    w.put(targets.len() as u32, 4);
    for target in targets {
        w.append(target);
    }
    w.bytes
}

/// A sensor target with a position 10 m above the origin.
pub fn sensor_target(format: u32, seconds: f32, velocity: [i16; 3], object: Option<u32>) -> Bits {
    let mut w = Bits::of(&[2, 0]);
    w.put(0b01, 2); // no origin, compact
    for p in [0.0_f32, 10.0, 0.0] {
        w.bytes(&p.to_le_bytes());
    }
    w.bytes(&velocity.map(i16::to_le_bytes).concat());
    w.bytes(&seconds.to_le_bytes());
    w.put(0, 6);
    w.put(u32::from(object.is_some()), 1);
    if let Some(object) = object {
        w.bytes(&object.to_le_bytes());
    }
    if format == FORMAT_18C37 {
        w.put(0, 1);
    }
    w
}

/// A delta that repeats `raw`. Each 4-bit RLE code 4 emits one zero byte.
pub fn zero_delta(raw: &[u8]) -> Vec<u8> {
    let mut delta = vec![0x44; raw.len().div_ceil(2)];
    let even = raw.len().is_multiple_of(2);
    delta.push(if even { 0xde } else { 0x6f });
    delta
}

pub fn ground(format: u32, message: u16, seq: u16, dist: u8, data: &[u8]) -> Vec<u8> {
    ground_slots(format, message, seq, dist, 0, data)
}

/// A record of unit 7 whose state has this many slots.
pub fn ground_slots(
    format: u32,
    message: u16,
    seq: u16,
    dist: u8,
    slots: u8,
    data: &[u8],
) -> Vec<u8> {
    let mut w = ground_record(seq, dist, slots, data);
    w.put(0, 3);
    ground_message(format, message, w)
}

/// Words of a weapon's load state: the bullet set byte, start of loading, time of the
/// next shot, and rounds by set.
pub type LoadWords<'a> = Option<(u8, [f32; 2], &'a [u16])>;

/// A complete record of unit 7 with the load state of each slot.
pub fn ground_loads(format: u32, seq: u16, loads: &[LoadWords<'_>]) -> Vec<u8> {
    let state = ground_state([0; 3], &vec![None; loads.len()], &[]);
    let mut w = ground_record(seq, 0, loads.len() as u8, &state);
    w.put(0b01, 2);
    for load in loads {
        w.put(u32::from(load.is_some()), 1);
        if let Some((sets, seconds, rounds)) = load {
            w.bytes(&[*sets]);
            w.bytes(&seconds.map(f32::to_le_bytes).concat());
            w.bytes(&[rounds.len() as u8]);
            for rounds in *rounds {
                w.bytes(&rounds.to_le_bytes());
            }
        }
    }
    w.put(0, 1);
    ground_message(format, id::GROUND_SYNC, w)
}

fn ground_record(seq: u16, dist: u8, slots: u8, data: &[u8]) -> Bits {
    let mut w = Bits::default();
    w.bytes(&[7, 0, 8, 0]);
    w.bytes(&400.0_f32.to_le_bytes());
    w.bytes(&[0, 0]);
    w.put(1, 1);
    w.put(0, 6);
    w.bytes(&[slots]); // unit present, flags clear
    w.put(1, 1);
    w.put(u32::from(dist == 0), 1);
    w.put(u32::from(dist), 5);
    w.put(u32::from(seq & 255), 8);
    w.put(u32::from(seq >> 8), 5);
    w.bytes(&leb(data.len() as u32));
    w.align();
    w.bytes(data);
    w
}

fn ground_message(format: u32, message: u16, mut w: Bits) -> Vec<u8> {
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

/// `0xF058` with the name of the weapon.
pub fn kill_with(player: i32, victim: u16, offender: u16, weapon: &[u8]) -> Vec<u8> {
    mpi(
        id::KILL,
        &table(&[
            (1, i32f(player)),
            (3, u16f(victim)),
            (4, u16f(offender)),
            (10, Bits::of(&string(weapon))),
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
    hit_with(victim, offender, spawner, time, (uid, 0), parts)
}

/// A hit at (4, 5, 6) by weapon 3 of the list, with the number and the
/// ammunition of the projectile.
pub fn hit_with(
    victim: EntityId,
    offender: u16,
    spawner: u16,
    time: f32,
    projectile: (u32, u8),
    parts: &[Hp],
) -> Vec<u8> {
    hit_context(victim, [offender, spawner], time, projectile, parts, None)
}

/// The flight in a version-10 context.
#[derive(Clone, Copy)]
pub struct Flown {
    pub explosion: bool,
    pub direction: [f32; 3],
    pub speed: f32,
    pub travel: f32,
    pub shot: f32,
    /// Horizontal and vertical speed, and altitude.
    pub start: [f32; 3],
}

/// Like [`hit_with`] by one unit, with a version-10 stream.
pub fn hit_flown(
    victim: EntityId,
    offender: u16,
    time: f32,
    projectile: (u32, u8),
    parts: &[Hp],
    flown: Flown,
) -> Vec<u8> {
    let units = [offender, offender];
    hit_context(victim, units, time, projectile, parts, Some(flown))
}

fn hit_context(
    victim: EntityId,
    [offender, spawner]: [u16; 2],
    time: f32,
    (uid, props): (u32, u8),
    parts: &[Hp],
    flown: Option<Flown>,
) -> Vec<u8> {
    let mut s = Bits::default();
    let version: u16 = if flown.is_some() { 10 } else { 1 };
    s.bytes(&version.to_le_bytes());
    s.bytes(&time.to_le_bytes());
    s.bytes(&[props]);
    s.bytes(&uid.to_le_bytes());
    s.bytes(&3u32.to_le_bytes()); // weapon
    s.bytes(&[0; 8]); // bullet set, ammo
    for p in [4.0_f32, 5.0, 6.0] {
        s.bytes(&p.to_le_bytes());
    }
    let floats = |s: &mut Bits, values: &[f32]| {
        values.iter().for_each(|v| s.bytes(&v.to_le_bytes()));
    };
    let (direction, speed, travel) =
        flown.map_or(Default::default(), |f| (f.direction, f.speed, f.travel));
    floats(&mut s, &direction);
    s.bytes(&[0; 24]); // the victim's axes
    floats(&mut s, &[speed, travel]);
    s.bytes(&[0; 28]); // piercing, seed, stability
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
    if let Some(flown) = flown {
        s.put(u32::from(flown.explosion), 1);
        s.put(0, 2); // support gun, other parts
        floats(&mut s, &[flown.shot, 0.0, 0.0]); // and penetration, damage
        s.bytes(&[0]); // no penetration table
        s.put(0, 2); // sabot, second
        parts.iter().for_each(|_| s.put(1, 1)); // enabled
        floats(&mut s, &flown.start);
        floats(&mut s, &[0.0]); // from the last hit
    }
    let mut stream = Bits::of(&leb(s.len));
    stream.bytes(&s.bytes);
    mpi_to(
        &unit_object(0, victim),
        id::HIT_CONTEXT,
        &table(&[(1, u16f(offender)), (2, stream), (3, u16f(spawner))]),
    )
}

/// The hit camera of a projectile, with the turret slot that it left. All lists
/// are empty.
/// `props` is a bucketed handle: 8 for ammunition 9.
pub fn hit_camera(
    victim: EntityId,
    offender: u16,
    (projectile, props): (EntityId, u32),
    turret: i32,
) -> Vec<u8> {
    let mut s = Bits::default();
    s.bytes(&[0; 8]); // eight lists
    s.bytes(&[0]);
    s.bytes(&leb((turret + 1) as u32));
    s.bytes(&[0]);
    s.put(0, 1);
    s.bytes(&[0]);
    s.put(0, 1);
    s.bytes(&[0; 24 + 2]); // positions, crew
    s.put(0, 2); // no aggregate and ship health
    s.bytes(&[0; 24]);
    s.put(0, 2);
    s.bytes(&[0; 12]);
    for _ in 0..2 {
        s.put(0b01, 2); // a quantised zero
        s.bytes(&[0]);
    }
    s.bytes(&[0; 1 + 8]); // crew bits, orientations
    s.put(1, 1);
    s.bytes(&props.to_le_bytes());
    let mut stream = Bits::of(&leb(s.len));
    stream.bytes(&s.bytes);
    let uid = Bits::of(&projectile.0.to_le_bytes());
    mpi_to(
        &unit_object(1, victim),
        id::HIT_CAMERA,
        &table(&[(1, u16f(offender)), (2, uid), (3, stream)]),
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

/// The classes with messages in the tests. All sort after the placeholders of
/// [`class_sync`].
const CLASSES: [u32; 7] = [
    ecs::message_class::MSG_5EF9D823,
    ecs::message_class::DAMAGE_PART_KILLED,
    ecs::message_class::DAMAGE_PART_RESTORED,
    ecs::message_class::SPAWN_BULLET,
    ecs::message_class::DAS_NET_EVENT,
    ecs::message_class::UNIT_LAUNCH_SHELL,
    ecs::message_class::REPAIR_SYSTEM_NET_SYNC,
];

/// Type-8 class table: 42 received classes (6-bit IDs).
pub fn class_sync() -> Vec<u8> {
    let hashes: Vec<u32> = (1..=35).chain(CLASSES).collect();
    let mut t8 = (hashes.len() as u16).to_le_bytes().to_vec();
    t8.extend(hashes.iter().flat_map(|h| h.to_le_bytes()));
    t8.extend(0u16.to_le_bytes());
    t8
}

/// A message of a class of [`class_sync`]. Its ID is the place of the class in
/// the sorted table.
pub fn ecs_message(entity: EntityId, class: u32, body: &[u8]) -> Vec<u8> {
    let lower = CLASSES.iter().filter(|&&c| c < class).count();
    let message_id = 35 + lower as u32;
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
    ecs_message(entity, ecs::message_class::DAMAGE_PART_KILLED, &body)
}

pub fn part_restored(entity: EntityId, part: i16, global: i16, hp: f32) -> Vec<u8> {
    let body = [
        part.to_le_bytes().as_slice(),
        &global.to_le_bytes(),
        &hp.to_le_bytes(),
    ]
    .concat();
    ecs_message(entity, ecs::message_class::DAMAGE_PART_RESTORED, &body)
}

/// Seconds of delay and of remaining repair.
pub fn repair_sync(entity: EntityId, delay: f32, remaining: f32) -> Vec<u8> {
    let mut body = Bits::of(&[0; 4]);
    body.bytes(&[delay, remaining].map(f32::to_le_bytes).concat());
    body.put(0, 1);
    let class = ecs::message_class::REPAIR_SYSTEM_NET_SYNC;
    ecs_message(entity, class, &body.bytes)
}

/// A crew layout with the replacement seconds of each member, by its occupant and
/// whether it is lost.
pub fn crew(unit: EntityId, alive: u8, members: &[(u8, bool, f32)]) -> Vec<u8> {
    crew_healed(unit, alive, members, -1.0)
}

/// As [`crew`], with the time from which on the crew can be healed again.
pub fn crew_healed(unit: EntityId, alive: u8, members: &[(u8, bool, f32)], ready: f32) -> Vec<u8> {
    let mut w = Bits::of(&[members.len() as u8, alive]);
    w.put(1, 1);
    for (occupant, is_lost, seconds) in members {
        w.bytes(&[*occupant]);
        w.put(u32::from(*is_lost), 1);
        w.put(0, 1);
        w.bytes(&seconds.to_le_bytes());
    }
    w.bytes(&ready.to_le_bytes());
    let fields = fields(&[(2, &w.bytes, w.len)]);
    reflect(&[(unit_object(1, unit), fields)])
}

/// `timeToRearmNextBullet`.
pub fn rearm(unit: EntityId, seconds: f32) -> Vec<u8> {
    unit_seconds(unit, 78, seconds)
}

/// A variable of a ground vehicle or ship with a time.
pub fn unit_seconds(unit: EntityId, variable: u16, seconds: f32) -> Vec<u8> {
    reflection(&unit_object(1, unit), variable, &seconds.to_le_bytes())
}

/// `isCrewRegenerating` of a tank.
pub fn regenerating(unit: EntityId, is_on: bool) -> Vec<u8> {
    let fields = fields(&[(193, &[u8::from(is_on) << 7], 1)]);
    reflect(&[(unit_object(1, unit), fields)])
}

/// A daScript event by its type and fields.
fn das_event(entity: EntityId, event: u32, fields: &Bits) -> Vec<u8> {
    let mut stream = Bits::of(&event.to_le_bytes());
    stream.append(fields);
    let body = [leb(stream.len), stream.bytes].concat();
    ecs_message(entity, ecs::message_class::DAS_NET_EVENT, &body)
}

/// `EventFireSystemNetSync` with the words of its list.
pub fn fire_sync(entity: EntityId, is_burning: bool, words: &[i32]) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(u32::from(is_burning), 1);
    w.bytes(&leb(words.len() as u32));
    words.iter().for_each(|word| w.bytes(&word.to_le_bytes()));
    das_event(entity, 0x589C_510A, &w)
}

/// `EventExtinguishSystemNetSync`: seconds that the crew is busy, that are left, and when
/// the next one is ready.
pub fn extinguish_sync(entity: EntityId, seconds: [f32; 3], count: i32) -> Vec<u8> {
    let mut w = Bits::of(&seconds.map(f32::to_le_bytes).concat());
    w.bytes(&count.to_le_bytes());
    das_event(entity, 0xCC8B_46CA, &w)
}

/// `EventAmmoStowageNetSync` with less than 64 timers and places. A place is its kind and
/// its rounds, or as many as it holds.
pub fn stowage_sync(
    entity: EntityId,
    timers: &[Option<f32>],
    places: &[Option<(u8, Option<u8>)>],
) -> Vec<u8> {
    let mut w = Bits::of(&[2 * timers.len() as u8]);
    for timer in timers {
        w.put(u32::from(timer.is_some()), 1);
        timer.iter().for_each(|t| w.bytes(&t.to_le_bytes()));
    }
    w.bytes(&[2 * places.len() as u8]);
    for place in places {
        w.put(u32::from(place.is_none()), 1);
        if let Some((kind, rounds)) = place {
            w.bytes(&[*kind]);
            w.put(u32::from(rounds.is_none()), 1);
            rounds.iter().for_each(|n| w.bytes(&[2 * n]));
        }
    }
    let fields = [leb(w.len), w.bytes].concat();
    das_event(entity, 0x68E5_3F5D, &Bits::of(&fields))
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
    /// The public flags (7).
    pub flags: Option<u32>,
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
            flags: None,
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
        if let Some(flags) = self.flags {
            values.push((7, flags.to_le_bytes().to_vec()));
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
    results_with_status(None, rows)
}

/// The same with a `status` string at the root.
pub fn results_with_status(status: Option<&str>, rows: &[(&str, &[(&str, i32)])]) -> Vec<u8> {
    let mut names = vec![b"player".to_vec(), b"userId".to_vec()];
    // (name id, type, value) per param, in block order.
    let mut params = Vec::new();
    if let Some(status) = status {
        let string = 0x8000_0000 | intern(&mut names, status.as_bytes());
        params.push((intern(&mut names, b"status"), 1, string));
    }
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
    // Root: unnamed, the rows as children.
    out.extend([0, u8::from(status.is_some())]);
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

/// A bullet of unit 7 at (1, 2, 3), flying along `+x`.
pub fn spawn_bullet(format: u32, unit: i32, indirect: bool) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(u32::from(indirect), 3);
    w.bytes(&[0; 7]);
    if format == FORMAT_18C37 {
        w.bytes(&[0]);
    }
    w.bytes(&[0; 2]);
    w.bytes(&leb((unit << 1 ^ unit >> 31) as u32));
    for v in [1.0_f32, 2.0, 3.0, 900.0, 0.0, 0.0, 0.0] {
        w.bytes(&v.to_le_bytes());
    }
    w.bytes(&leb(5)); // props
    w.bytes(&[0]);
    w.bytes(&(-1.0_f32).to_le_bytes());
    ecs_message(
        EntityId(1 << 10),
        ecs::message_class::SPAWN_BULLET,
        &w.bytes,
    )
}

pub fn launch_shell(unit: EntityId, trigger: u16, index: u16, seconds: f32) -> Vec<u8> {
    let mut body = vec![0; 8];
    body.extend((u32::from(trigger) << 16 | u32::from(index)).to_le_bytes());
    body.extend([1.0_f32, seconds].map(f32::to_le_bytes).concat());
    ecs_message(unit, ecs::message_class::UNIT_LAUNCH_SHELL, &body)
}

/// The camera looks along world `+z`.
pub fn view(unit: EntityId, aim: [f32; 3]) -> Vec<u8> {
    let floats = |v: &[f32]| Bits::of(&v.iter().flat_map(|f| f.to_le_bytes()).collect::<Vec<_>>());
    let body = table(&[
        (1, floats(&[0.0, 0.0, 0.0, 1.0])),
        (2, floats(&[0.0, 2.0, 0.0])),
        (3, floats(&aim)),
        (4, u16f(42)),
        (5, floats(&[1.5])),
    ]);
    mpi_to(&unit_object(1, unit), id::F0CC, &body)
}

/// A message of byte fields, numbered from 1.
pub fn byte_fields(unit: EntityId, message: u16, values: &[u8]) -> Vec<u8> {
    let input: Vec<_> = (1..).zip(values.iter().map(|&v| Bits::of(&[v]))).collect();
    mpi_to(&unit_object(1, unit), message, &table(&input))
}

/// Creation of a rocket entity with template 1 (a unit's creation defines
/// template 0). At rest at `position`, facing `+x`. The state is from 1.5 s.
pub fn create_rocket(
    id: EntityId,
    define: bool,
    owner: EntityId,
    trigger: u16,
    guided: bool,
    position: [f32; 3],
) -> Vec<u8> {
    create_projectile(id, define, &rocket(owner, trigger, guided, position, 1.5))
}

pub fn create_projectile(id: EntityId, define: bool, descriptor: &[u8]) -> Vec<u8> {
    let mut block = vec![1]; // template id
    if define {
        block.extend([1, b'p', 1, 0, 1]); // name, component count, component index
        block.extend(ecs::fnv1a(b"rocket_component").to_le_bytes());
        block.extend(ecs::type_hash::ROCKET.to_le_bytes());
    }
    block.extend([0, 1, 0]); // no strings, one component, first index delta
    block.extend(descriptor);
    let mut data = vec![ecs::kind::CREATION, 0];
    data.extend(wire_entity(id));
    data.extend(leb(block.len() as u32));
    data.extend(block);
    data
}

/// The descriptor of a rocket with ammunition 9.
pub fn rocket(
    owner: EntityId,
    trigger: u16,
    guided: bool,
    position: [f32; 3],
    seconds: f32,
) -> Vec<u8> {
    let mut block = Vec::new();
    let floats = |block: &mut Vec<u8>, values: &[f32]| {
        block.extend(values.iter().flat_map(|v| v.to_le_bytes()));
    };
    block.push(9); // props
    block.extend(wire_entity(owner));
    block.extend(wire_entity(EntityId(0)));
    block.extend([0; 5]); // owner version, seed
    block.extend((u32::from(trigger) << 16).to_le_bytes());
    floats(&mut block, &position);
    floats(&mut block, &[0.0, 0.0, 0.0, 1.0]); // orientation
    floats(&mut block, &[0.0; 6]); // velocity, angular velocity
    block.extend([0, 1]); // unknown byte, kind
    floats(&mut block, &[seconds, 0.0]); // time, release disturbance
    floats(&mut block, &[0.0; 6]); // launcher velocity, axis
    block.push(0); // bullet
    floats(&mut block, &[1.0]); // cooldown scale
    block.extend([0; 4]); // two empty streams
    if guided {
        // Written, no flag, tag 6 (saclos) and its byte.
        let mut s = Bits::default();
        s.put(0b10, 2);
        s.bytes(&[6, 0]);
        block.extend((s.len as u16).to_le_bytes());
        s.align();
        block.extend(s.bytes);
    } else {
        block.extend([0; 2]);
    }
    block.extend([0; 16]);
    block
}

/// One `0xF11A` rocket record: tick, exact position, velocity code of the x
/// axis, heading, and the position of a laser guidance's target.
pub struct Shot {
    pub entity: EntityId,
    pub tick: i32,
    pub position: [f32; 3],
    pub velocity: i16,
    pub heading: f32,
    pub target: Option<[f32; 3]>,
}

pub fn projectile_sync(shots: &[Shot]) -> Vec<u8> {
    let mut w = Bits::default();
    w.bytes(&[shots.len() as u8]);
    for shot in shots {
        w.put(0, 2); // guided, with a movement state
        w.bytes(&shot.entity.0.to_le_bytes());
        w.put(1, 1); // exact position
        for p in shot.position {
            w.bytes(&p.to_le_bytes());
        }
        w.bytes(&leb((shot.tick << 1 ^ shot.tick >> 31) as u32));
        for angle in [0.0, shot.heading, 0.0] {
            w.bytes(&angle.to_le_bytes()); // bank, heading, attitude
        }
        for v in [shot.velocity, 0, 0, 0, 0, 0] {
            w.bytes(&v.to_le_bytes());
        }
        w.put(0, 1); // no spin phase
        w.bytes(&[0]); // no motor clocks
        let mut g = Bits::default();
        g.bytes(&[2]); // laser
        g.put(0, 1);
        match shot.target {
            Some(target) => {
                g.put(0b11, 2);
                for v in target.into_iter().chain([1.0, 2.0, 3.0, 0.0, 0.0, 0.0]) {
                    g.bytes(&v.to_le_bytes());
                }
                g.put(0, 1);
            }
            None => g.put(0, 1),
        }
        g.put(1, 1); // compact seeker
        g.bytes(&[0; 18]);
        w.bytes(&0.5_f32.to_le_bytes());
        w.put(0, 1);
        w.bytes(&(g.len as u16).to_le_bytes());
        w.append(&g);
    }
    w.bytes(&[0, 0]); // no bombs, no torpedoes
    let body = [leb(w.len), w.bytes].concat();
    mpi(id::PROJECTILE_SYNC, &body)
}

/// The explosion message `0x5EF9D823`.
pub fn explosion(sink: EntityId, projectile: EntityId, position: [f32; 3]) -> Vec<u8> {
    let mut w = Bits::default();
    w.put(1, 1);
    w.bytes(&[0; 8]);
    w.bytes(&wire_entity(projectile));
    for p in position.into_iter().chain([0.0; 2]) {
        w.bytes(&p.to_le_bytes());
    }
    w.bytes(&[0; 3]); // three empty lists
    ecs_message(sink, ecs::message_class::MSG_5EF9D823, &w.bytes)
}

/// One mission replica: its class and its field containers.
pub fn replica(class: u8, containers: &[Bits]) -> Vec<u8> {
    let mut out = vec![class];
    for container in containers {
        // The builder's sizes are not padded; a record is.
        out.extend(&container.bytes);
    }
    out
}

/// An uncompressed `0xD039` list.
pub fn replicas(records: &[Vec<u8>]) -> Vec<u8> {
    let count = records.len() as u16;
    let head = [&[0][..], &count.to_le_bytes()].concat();
    mpi(id::REPLICAS, &[head, records.concat()].concat())
}

/// `CaptureZone` or `BombingZone` with its owner, area and flags, and for the
/// first its progress and capturing team.
pub fn zone(index: u8, owner: u8, area: u16, flags: u16, capture: Option<(i8, u8)>) -> Vec<u8> {
    let base = fields(&[
        (1, &[index], 8),
        (2, &[owner], 8),
        (3, &leb(area.into()), 8 * leb(area.into()).len() as u32),
        (4, &flags.to_le_bytes(), 16),
    ]);
    match capture {
        Some((progress, team)) => {
            let own = fields(&[(2, &[progress as u8], 8), (3, &[team], 8)]);
            replica(2, &[base, own])
        }
        None => replica(1, &[base, fields(&[(1, &[0xFF], 8)])]),
    }
}

/// `MissionArea` with a scaled identity matrix.
pub fn area(index: u16, shape: u8, size: f32, center: [f32; 3], corners: &[[f32; 3]]) -> Vec<u8> {
    let mut matrix = [0.0; 12];
    (matrix[0], matrix[4], matrix[8]) = (size, size, size);
    matrix[9..].copy_from_slice(&center);
    let matrix = matrix.map(f32::to_le_bytes).concat();
    let index = leb(index.into());
    let points = corners.concat().into_iter().flat_map(f32::to_le_bytes);
    let points: Vec<u8> = leb(corners.len() as u32)
        .into_iter()
        .chain(points)
        .collect();
    let mut all: Vec<(u16, &[u8], u32)> = vec![
        (2, &index, 8 * index.len() as u32),
        (3, std::slice::from_ref(&shape), 8),
        (5, &matrix, 384),
    ];
    if !corners.is_empty() {
        all.push((8, &points, 8 * points.len() as u32));
    }
    replica(10, &[fields(&all)])
}

/// `MissionObjective`. The class number differs between the formats.
pub fn task(format: u32, index: u8, status: u8, name: &[u8]) -> Vec<u8> {
    let name = string(name);
    let all = fields(&[
        (1, &[index], 8),
        (3, &[status], 8),
        (4, &name, 8 * name.len() as u32),
        (5, &600u16.to_le_bytes(), 16),
    ]);
    replica(if format == FORMAT_18C37 { 13 } else { 12 }, &[all])
}

/// `Airfield` with a runway.
pub fn runway(index: u16, owner: u8, name: &[u8], ends: [[f32; 3]; 2]) -> Vec<u8> {
    let index = leb(index.into());
    let name = string(name);
    let ends = ends.map(|end| end.map(f32::to_le_bytes).concat());
    let all = fields(&[
        (1, &[1], 8),
        (2, &index, 8 * index.len() as u32),
        (12, &ends[0], 96),
        (13, &ends[1], 96),
        (14, &name, 8 * name.len() as u32),
        (16, &[owner], 8),
    ]);
    replica(0, &[all])
}

/// Reflected variables of one mission object, whole bytes each.
pub fn mission_vars(category: u16, index: u16, vars: &[(u16, &[u8])]) -> Vec<u8> {
    let object = (category << 11 | index).to_le_bytes().to_vec();
    let vars: Vec<_> = vars
        .iter()
        .map(|&(id, v)| (id, v, 8 * v.len() as u32))
        .collect();
    reflect(&[(object, fields(&vars))])
}
