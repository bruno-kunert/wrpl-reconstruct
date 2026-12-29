//! Gameplay timeline: recorded gameplay messages, and changes between
//! recorded snapshots, in application order with session-local identities.
//!
//! Every entry is either a decoded message ([`Provenance::Observed`]) or a
//! difference between two recorded snapshots of the same subject
//! ([`Provenance::Reconstructed`]). Entries are never linked to each other. A
//! kill, a death status and a counter change remain separate entries even when
//! they share a packet.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use wrpl::damage_model::PartHp;
use wrpl::ecs::EntityId;
use wrpl::recording::PacketProvenance;

use crate::budget::{Budget, map_entry};
use crate::combat::JOINED_BYTES;
use crate::stats::{PlayerRecord, Stat, StatObserved};
use crate::weapons::WeaponPosition;
use crate::{EntityGap, Episode, EventKind, Observation, PlayerSlot, Provenance};

/// Why a unit-table reference names no live episode at its packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum TargetGap {
    /// `0xFFFF`: the message names no unit.
    NoUnit,
    /// Selector 9 or 10: no binding source for these tables is decoded.
    AlternateTable,
    /// A selector or index without an established meaning.
    Unsupported,
    /// No live UnitStorage binding of the index at the packet.
    Unbound,
    /// More than one live episode claims the index.
    Ambiguous,
    /// Seek entry only: bindings from before the entry are unknown.
    BeforeEntry,
}

/// A tagged unit-table reference as recorded, and the live episode bound to
/// its index at the packet. `owner_slot` is that vehicle's latest UnitStorage
/// owner claim, not proof of who controlled it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitTarget {
    pub raw: u16,
    pub resolved: std::result::Result<Episode, TargetGap>,
    pub owner_slot: Option<i32>,
}

/// The recipient of a per-unit message: its full ECS ID (the MPI object
/// extension or ECS message recipient) and the episode live at the packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntityTarget {
    pub entity: EntityId,
    pub resolved: std::result::Result<Episode, EntityGap>,
    pub owner_slot: Option<i32>,
}

impl UnitTarget {
    pub fn episode(&self) -> Option<Episode> {
        self.resolved.ok()
    }
}

impl EntityTarget {
    pub fn episode(&self) -> Option<Episode> {
        self.resolved.ok()
    }
}

/// `0xF058` as recorded. `offender_player` is the credited slot, not the
/// offender unit's owner. A negative slot names no player.
/// `victim_player_hint` is usually `-1`. The death reason has no known enum
/// and is kept raw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Kill {
    pub offender_player: Option<i32>,
    pub offender: Option<UnitTarget>,
    pub victim: Option<UnitTarget>,
    pub victim_player_hint: Option<i32>,
    pub projectile_kind: Option<u8>,
    pub death_reason: Option<i32>,
    /// Vehicle name of the offender as sent with the message.
    pub offender_vehicle: Option<Box<[u8]>>,
    /// `killerProjectileName` of the native HUD event.
    pub projectile_name: Option<Box<[u8]>>,
    /// Name key used when the victim is no unit. It then names the destroyed
    /// projectile.
    pub victim_name: Option<Box<[u8]>>,
}

/// One part whose health the records show to have changed. `part` is the local
/// damage-model index, as in [`GameplayKind::PartKilled`]. Each side is exact
/// or a grade, as recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PartChange {
    pub part: u16,
    pub before: PartHp,
    pub after: PartHp,
}

/// `0xF157` severe or `0xF056` critical damage notice as recorded. Notices,
/// not health updates. What qualifies a hit is not established. A negative
/// `offender_player` names no player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageNotice {
    pub victim: Option<UnitTarget>,
    pub offender_player: Option<i32>,
    pub offender: Option<UnitTarget>,
    /// Vehicle name of the offender as sent with the message.
    pub offender_vehicle: Option<Box<[u8]>>,
}

/// `0xF078` as recorded: a HUD award notice, not a complete kill or assist
/// list. `stage`, `wp` and `exp` are HUD labels without established units. A
/// negative `player` names no player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Award {
    pub player: Option<i32>,
    pub award: Option<Box<[u8]>>,
    pub stage: Option<i32>,
    pub wp: Option<i32>,
    pub exp: Option<i32>,
}

/// `0xF15F` HitContext as recorded for its victim (the recipient). It is not
/// a record of every hit, and one context can change several parts.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub victim: EntityTarget,
    /// The offender player's controlled unit, or the spawner.
    pub offender: Option<UnitTarget>,
    /// The firing source.
    pub spawner: Option<UnitTarget>,
    /// `None` when the context stream is absent or not decodable.
    pub detail: Option<HitDetail>,
    /// The parts counted by [`HitDetail::parts_reduced`]. Exact before, a grade
    /// or exact after. Empty beyond [`PART_CHANGES`].
    pub parts: Box<[PartChange]>,
}

/// Part health in a HitContext. Pre-hit HP is exact. Post-hit HP is a
/// 4-bit grade (`hp >> 12`, at least 1 for nonzero HP), so a change inside
/// one grade is not visible.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct HitDetail {
    /// Mission seconds of the hit (within 1.01 ms of the packet clock).
    pub mission_seconds: f32,
    /// The full ECS ID of a projectile entity, or a number of a gun's round,
    /// which is no entity. See [`crate::combat::Combat::hits_of`].
    pub projectile_uid: u32,
    /// Handle of the ammunition, as in [`crate::projectiles::Projectile::props`].
    pub props: u32,
    /// The weapon in the list of [`Hit::spawner`].
    pub weapon: WeaponPosition,
    /// World metres. The place of an explosion. For a direct hit, the last simulated
    /// place of the projectile before it, up to 0.2 s of flight short of the impact. An
    /// unchecked wire value.
    pub position: [f32; 3],
    pub flight: HitFlight,
    pub part_count: u16,
    /// Parts whose post-hit grade is below the grade of their pre-hit HP.
    pub parts_reduced: u16,
    /// Parts with nonzero pre-hit and zero post-hit HP.
    pub parts_zeroed: u16,
}

/// What a hit message says about the flight of its projectile, as recorded. None of
/// the values is calculated here, and none names an intended target. They are
/// unchecked wire values. How they were compared with other records is in
/// `docs/combat.md`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct HitFlight {
    /// Whether only the explosion of the projectile reached the victim. `false` is a
    /// direct hit.
    pub is_explosion: Option<bool>,
    /// Direction of the flight at the hit, a unit vector in world axes. In a direct hit
    /// it can have a part of the victim's motion in it, 6° (median) on aircraft.
    pub direction: [f32; 3],
    /// Speed of the projectile at the hit in m/s. With [`Self::direction`], it is not
    /// established as the exact velocity of the impact.
    pub speed: Option<f32>,
    /// Straight distance in metres from the launch to the explosion or, for a direct hit,
    /// to the hit. Neither the length of the path, which is not recorded, nor the
    /// distance between the vehicles, as both move. The launch of indirect fire is
    /// kilometres away from the vehicle that it names.
    pub distance_from_launch: Option<f32>,
    /// The start of a gun's round. A round is known only by the fact that no entity with
    /// its number was created before the hit. `None` if one was, because the message has
    /// the launch only for some of them
    /// ([`crate::projectiles::Projectile::created`] has it). Also `None` after a missing
    /// part, a seek entry or an entity packet that does not decode.
    pub start: Option<RoundStart>,
}

/// The launch of a gun's round. The recorded [`crate::weapons::Firing::Bullet`] of
/// the same shot has the same values, the horizontal speed within rounding, if there
/// is one. The horizontal direction and place are not in the hit message.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundStart {
    /// Horizontal part of the velocity in m/s.
    pub horizontal_speed: f32,
    /// Vertical part in m/s, positive upwards.
    pub vertical_speed: f32,
    /// World `y` in metres, not the height above the ground.
    pub altitude: f32,
}

/// `0xD0FE` client hit context as recorded, a client's copy of a hit context it
/// applied, with exact pre- and post-hit HP. The offender, victim and object
/// fields are display names, not references, and are not kept. The recipient is
/// the only identity.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientHit {
    pub recipient: EntityTarget,
    /// `None` when the context stream is absent or not decodable.
    pub detail: Option<ClientHitDetail>,
    /// The parts counted by [`ClientHitDetail::parts_reduced`], exact on both
    /// sides. Empty beyond [`PART_CHANGES`].
    pub parts: Box<[PartChange]>,
}

/// Native `damageRole` labels, `0` `OFFENDER` and `1` `VICTIM`. The reader
/// clamps larger values to unset. The emitter writes the recording client's
/// side of the hit. The label alone names no unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ClientDamageRole {
    Offender,
    Victim,
    Unset(u8),
}

impl ClientDamageRole {
    pub fn from_wire(raw: u8) -> Self {
        match raw {
            0 => Self::Offender,
            1 => Self::Victim,
            other => Self::Unset(other),
        }
    }
}

/// Part health in a client hit context: exact pre- and post-hit HP.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct ClientHitDetail {
    pub role: ClientDamageRole,
    pub mission_seconds: f32,
    pub projectile_uid: u32,
    /// World metres. The place of an explosion. For a direct hit, the last simulated
    /// place of the projectile before it, up to 0.2 s of flight short of the impact. An
    /// unchecked wire value.
    pub position: [f32; 3],
    pub flight: HitFlight,
    pub part_count: u16,
    /// Parts whose post-hit HP is below their pre-hit HP.
    pub parts_reduced: u16,
    /// Parts with nonzero pre-hit and zero post-hit HP.
    pub parts_zeroed: u16,
}

/// Difference between two consecutive `0xF0CB` compact health snapshots of
/// one episode with the same unit version and part count. Each recorded
/// level stands for an HP range: the default for exactly full HP, grade 0
/// for zero, grade 1 for `1..=0x1FFF` and grade `g` for
/// `g << 12 ..= g << 12 | 0xFFF`. A part is lowered or raised only when the
/// two ranges are disjoint, so the default against grade 15 is not
/// established as an HP change: a nonzero state alone turns full HP into
/// explicit grade 15, while a small real loss looks the same.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DamageChange {
    pub target: EntityTarget,
    pub unit_version: u8,
    pub part_count: u16,
    pub lowered: u16,
    pub raised: u16,
    /// Parts that reached zero HP (lowered parts included).
    pub zeroed: u16,
    /// Parts that left zero HP (raised parts included).
    pub left_zero: u16,
    /// Parts whose two-bit state code changed. The code is the low two bits
    /// of the native state, so aliased states look unchanged.
    pub state_changed: u16,
    /// The lowered and raised parts, as grades or exactly full. Empty beyond
    /// [`PART_CHANGES`].
    pub parts: Box<[PartChange]>,
}

/// `0xF030`: the native respawn of the recipient, with its recorded pose.
/// Unlike an ECS creation or a player reference, this message reports a spawn.
/// It is not sent for every vehicle a player gets. It can precede the ECS
/// creation of its recipient, which then does not resolve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnitRespawn {
    pub target: EntityTarget,
    /// Metres, `y` up.
    pub position: Option<[f32; 3]>,
    pub in_air: Option<bool>,
    pub spawn_base: Option<i32>,
    pub spawn_area: Option<i32>,
}

/// A chat packet as recorded. The sender is a display name, not a player
/// reference. `code` has no established meaning. Private user content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chat {
    pub sender: Box<[u8]>,
    pub text: Box<[u8]>,
    pub code: u8,
}

/// What a timeline entry records.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum GameplayKind {
    Kill(Kill),
    Award(Award),
    SevereDamage(DamageNotice),
    CriticalDamage(DamageNotice),
    Hit(Hit),
    /// Client recordings only.
    ClientHit(ClientHit),
    /// ECS `DamagePartKilled` for the recipient: a part, not the unit.
    PartKilled {
        target: EntityTarget,
        part_id: i16,
        global_part_id: i16,
    },
    /// ECS `DamagePartRestored`: target relative HP, not a delta.
    PartRestored {
        target: EntityTarget,
        part_id: i16,
        global_part_id: i16,
        target_relative_hp: f32,
    },
    UnitRespawned(UnitRespawn),
    Chat(Chat),
    /// The recorded name of a slot was first observed or changed, or is recorded
    /// again after a missing part. It holds for the slot's later entries until the
    /// next one. Names are display data and need not be UTF-8. An empty name was
    /// recorded as empty. After a replacement, the slot's next vehicle reference is
    /// an entry even when it repeats the previous account's.
    PlayerIdentified {
        slot: PlayerSlot,
        name: Box<[u8]>,
        /// Another account than before holds the slot, or the one before a missing
        /// part is not known.
        replaced: bool,
    },
    /// The game's bot flag of a slot was first recorded or changed, or is recorded
    /// again after a missing part or for a new account. A set flag does not tell that
    /// the account is no person's: some have it until the packet that marks them as
    /// joined.
    /// See [`crate::players::Player::bot_flag_at`].
    BotFlag {
        slot: PlayerSlot,
        is_bot: bool,
    },
    /// `0xF04B`: an empty death notification for the recipient. An aircraft
    /// can receive more of them after the first, so do not count deaths by it.
    UnitDead {
        target: EntityTarget,
    },
    /// Reconstructed from two compact health snapshots.
    DamageChanged(DamageChange),
    /// Reconstructed from two statistic snapshots of the same account at the same
    /// slot. After a missing part, until the account is recorded again, only the
    /// slot is known to be the same.
    StatChanged {
        slot: PlayerSlot,
        stat: Stat,
        before: i32,
        after: i32,
    },
    /// A vehicle lifecycle or player-reference event of the reconstruction
    /// ledger, in the same application order. A vehicle first observed dead
    /// has only [`EventKind::UnitStatusObserved`], never
    /// [`EventKind::VehicleDied`]. [`EventKind::OwnerClaimChanged`] is listed
    /// only after the vehicle's identification. `owner_slot` is the vehicle's
    /// UnitStorage owner claim when the event was applied (for a removal,
    /// the claim it ended with).
    Lifecycle {
        event: EventKind,
        owner_slot: Option<i32>,
    },
}

impl GameplayKind {
    /// Bytes of the names and text the entry holds, for [`TEXT_BYTES`].
    fn text_bytes(&self) -> usize {
        let len = |t: &Option<Box<[u8]>>| t.as_ref().map_or(0, |t| t.len());
        match self {
            Self::Kill(k) => {
                len(&k.offender_vehicle) + len(&k.projectile_name) + len(&k.victim_name)
            }
            Self::SevereDamage(d) | Self::CriticalDamage(d) => len(&d.offender_vehicle),
            Self::Award(a) => len(&a.award),
            Self::Chat(c) => c.sender.len() + c.text.len(),
            Self::PlayerIdentified { name, .. } => name.len(),
            _ => 0,
        }
    }

    /// The distinct live episodes this entry names: target or victim, then
    /// offender, then the firing source of a [`Hit`]. References without a
    /// live episode are left out.
    pub fn episodes(&self) -> impl Iterator<Item = Episode> + use<> {
        let unit = |t: &Option<UnitTarget>| t.and_then(|t| t.episode());
        distinct(match self {
            Self::Kill(k) => [unit(&k.victim), unit(&k.offender), None],
            Self::SevereDamage(d) | Self::CriticalDamage(d) => {
                [unit(&d.victim), unit(&d.offender), None]
            }
            Self::Hit(h) => [h.victim.episode(), unit(&h.offender), unit(&h.spawner)],
            Self::ClientHit(c) => [c.recipient.episode(), None, None],
            Self::PartKilled { target, .. }
            | Self::PartRestored { target, .. }
            | Self::UnitDead { target } => [target.episode(), None, None],
            Self::DamageChanged(d) => [d.target.episode(), None, None],
            Self::UnitRespawned(r) => [r.target.episode(), None, None],
            Self::Lifecycle { event, .. } => [event.episode(), None, None],
            Self::Award(_)
            | Self::StatChanged { .. }
            | Self::Chat(_)
            | Self::PlayerIdentified { .. }
            | Self::BotFlag { .. } => [None; 3],
        })
    }

    /// The distinct session-local slots this entry concerns: a credited or
    /// hinted player, the slot of a statistic or reference, and the owner
    /// claims of the vehicles it names. An owner claim is not proof of control.
    /// Chat names no slot.
    pub fn player_slots(&self) -> impl Iterator<Item = PlayerSlot> + use<> {
        let owner = |t: &Option<UnitTarget>| t.and_then(|t| t.owner_slot);
        let raw = match self {
            Self::Kill(k) => [
                k.offender_player,
                k.victim_player_hint,
                owner(&k.victim),
                owner(&k.offender),
            ],
            Self::SevereDamage(d) | Self::CriticalDamage(d) => [
                d.offender_player,
                owner(&d.victim),
                owner(&d.offender),
                None,
            ],
            Self::Award(a) => [a.player, None, None, None],
            Self::Hit(h) => [
                h.victim.owner_slot,
                owner(&h.offender),
                owner(&h.spawner),
                None,
            ],
            Self::ClientHit(c) => [c.recipient.owner_slot, None, None, None],
            Self::PartKilled { target, .. }
            | Self::PartRestored { target, .. }
            | Self::UnitDead { target } => [target.owner_slot, None, None, None],
            Self::DamageChanged(d) => [d.target.owner_slot, None, None, None],
            Self::UnitRespawned(r) => [r.target.owner_slot, None, None, None],
            Self::StatChanged { slot, .. }
            | Self::PlayerIdentified { slot, .. }
            | Self::BotFlag { slot, .. } => [Some(slot.0.into()), None, None, None],
            Self::Chat(_) => [None; 4],
            Self::Lifecycle { event, owner_slot } => [
                event.player_slot().map(|s| s.0.into()),
                *owner_slot,
                None,
                None,
            ],
        };
        // Negative values are explicit "none" markers, not slots.
        distinct(raw.map(|r| r.and_then(|r| u16::try_from(r).ok()).map(PlayerSlot)))
    }
}

/// The present values in order, each once.
pub(crate) fn distinct<T: Copy + PartialEq, const N: usize>(
    values: [Option<T>; N],
) -> impl Iterator<Item = T> {
    (0..N).filter_map(move |i| values[i].filter(|_| !values[..i].contains(&values[i])))
}

/// One timeline entry with its source packet.
#[derive(Debug, Clone, PartialEq)]
pub struct GameplayEvent {
    pub at: PacketProvenance,
    pub provenance: Provenance,
    pub kind: GameplayKind,
    /// Observed entries only: the stream packet ordinal of an earlier entry
    /// at the same packet clock whose message was identical (the whole
    /// MPI payload, or every decoded ECS field). The recording does not say whether
    /// a repeat is a second send of one occurrence or a second occurrence.
    pub repeat_of: Option<u64>,
}

impl GameplayEvent {
    /// Packet clock of the entry, if it has one.
    pub fn time_ms(&self) -> Option<u32> {
        crate::replay_time(self.at)
    }
}

/// Distinct observed messages kept per packet clock for
/// [`GameplayEvent::repeat_of`]. Later ones count
/// [`TimelineIssue::RepeatWindowFull`] and cannot be repeat targets.
pub const REPEAT_WINDOW_MESSAGES: usize = 4096;
/// Bytes of observed messages kept per packet clock.
pub const REPEAT_WINDOW_BYTES: usize = 1 << 20;
/// Compact health levels kept across all live episodes. Further baselines
/// count [`TimelineIssue::DamageBaselineBudget`] and are not compared.
pub const DAMAGE_BASELINE_PARTS: usize = 1 << 22;
/// [`PartChange`]s kept across all entries. An entry that does not fit keeps
/// none and counts [`TimelineIssue::PartChangesOmitted`].
pub const PART_CHANGES: usize = 1 << 22;
/// Bytes of names, keys and chat kept across all entries. The timeline ends
/// before the first entry that does not fit ([`TimelineIssue::TextBudget`]).
/// Like the entries beyond the requested maximum, that entry and all later
/// ones count as [`Timeline::omitted_events`].
pub const TEXT_BYTES: usize = 1 << 24;

/// What makes two observed messages identical for [`GameplayEvent::repeat_of`]:
/// the whole MPI payload, or an encoding of every decoded ECS field.
pub(crate) type RepeatKey = Box<[u8]>;

/// Counted timeline gaps. They never fail the reconstruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum TimelineIssue {
    /// A gameplay MPI message or player variable did not decode.
    MessageDecode,
    /// A HitContext or ClientHit without a decodable context stream, or a
    /// HitContext with a post-hit grade above 15 (that part is not counted).
    HitContextDetail,
    /// A damage-part ECS message did not decode.
    EcsMessageDecode,
    /// A compact health snapshot not comparable with the previous one of
    /// its subject (other episode, unit version or part count).
    DamageBaselineReset,
    /// A slot's account changed. Its statistics start a new baseline.
    AccountChanged,
    /// A compact health snapshot for an ID without a live episode. It is
    /// neither compared nor kept.
    DamageWithoutEpisode,
    /// A displaced player record beyond the timeline event budget was not
    /// kept. Its account is unknown, so no results row joins a record.
    PlayerRecordOmitted,
    /// A gameplay message exceeded a parser limit and was skipped. The
    /// timeline never fails a reconstruction that succeeds without it.
    MessageLimit,
    /// The repeat window of a packet clock was full. The message was kept
    /// but cannot be the target of a later repeat.
    RepeatWindowFull,
    /// The compact health baseline budget was full. The snapshot was not
    /// kept and the episode's next snapshot is not compared.
    DamageBaselineBudget,
    /// The part changes of an entry exceeded [`PART_CHANGES`] or
    /// [`crate::Options::max_retained_bytes`]. Its counts remain.
    PartChangesOmitted,
    /// A chat packet did not decode.
    ChatDecode,
    /// The timeline ended at [`TEXT_BYTES`].
    TextBudget,
}

/// The entries of one pass and the players' latest statistics.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Timeline {
    /// In application order. An entry's clock may be absent or regress.
    pub events: Vec<GameplayEvent>,
    pub omitted_events: u64,
    /// The packet of the first omitted entry. All later ones are omitted too.
    pub ended: Option<PacketProvenance>,
    pub issues: BTreeMap<TimelineIssue, u64>,
    /// Current and displaced records, ordered by slot then observation.
    pub players: Vec<PlayerRecord>,
}

impl Timeline {
    /// Entries naming this episode ([`GameplayKind::episodes`]).
    pub fn episode_history(&self, episode: Episode) -> impl Iterator<Item = &GameplayEvent> {
        self.events
            .iter()
            .filter(move |e| e.kind.episodes().any(|named| named == episode))
    }

    /// Entries about one session-local slot: credited kills and awards, its
    /// statistic changes and references, and events about vehicles whose
    /// owner claim at the packet named the slot.
    pub fn player_history(&self, slot: PlayerSlot) -> impl Iterator<Item = &GameplayEvent> {
        self.events
            .iter()
            .filter(move |e| e.kind.player_slots().any(|named| named == slot))
    }
}

#[derive(Debug)]
pub(crate) struct DamageBaseline {
    pub(crate) unit_version: u8,
    pub(crate) levels: Vec<wrpl::damage_model::CompactPart>,
}

/// Most players that one entry gives an entry in their histories: a hit that names
/// three units and the victim. A new account takes less than these.
const PLAYERS_PER_EVENT: usize = 4;
/// A displaced record in the returned list, with its name.
const RECORD_BYTES: usize = size_of::<PlayerRecord>() + 256;
/// One of its statistics. A map with few has one node for eleven.
const STAT_BYTES: usize = 5 * map_entry::<Stat, StatObserved>();

/// Collector state, kept by the world while a timeline is requested.
#[derive(Debug, Default)]
pub(crate) struct TimelineState {
    pub(crate) max_events: usize,
    pub(crate) budget: Budget,
    pub(crate) timeline: Timeline,
    pub(crate) damage: BTreeMap<EntityId, DamageBaseline>,
    /// A part was missing.
    pub(crate) after_gap: bool,
    /// Slots whose account was recorded since the last missing part.
    pub(crate) confirmed: BTreeSet<PlayerSlot>,
    /// Statistics of the other slots since then. They can belong to another account
    /// than their record.
    pub(crate) since_gap: BTreeMap<PlayerSlot, BTreeMap<Stat, i32>>,
    /// Levels held by `damage`, bounded by [`DAMAGE_BASELINE_PARTS`].
    pub(crate) damage_parts: usize,
    /// Part changes held by the entries, bounded by [`PART_CHANGES`].
    pub(crate) part_changes: usize,
    /// Text held by the entries, bounded by [`TEXT_BYTES`].
    pub(crate) text_bytes: usize,
    /// The last bot flag of each slot since its account changed or a part was missing.
    pub(crate) bot_flags: BTreeMap<PlayerSlot, bool>,
    /// Slots whose record of an account got a bot flag while it was not unconfirmed.
    pub(crate) flagged: BTreeSet<PlayerSlot>,
    /// Slots without a reference since another account took them.
    pub(crate) replaced: BTreeSet<PlayerSlot>,
    /// Observed messages at the current packet clock, for repeats.
    pub(crate) window_clock: Option<u32>,
    pub(crate) window: HashMap<RepeatKey, u64>,
    pub(crate) window_bytes: usize,
    pub(crate) players: BTreeMap<PlayerSlot, PlayerRecord>,
    pub(crate) displaced: Vec<PlayerRecord>,
    /// One for each displaced record and each of its statistics.
    pub(crate) displaced_cost: usize,
}

impl TimelineState {
    pub(crate) fn push(
        &mut self,
        at: PacketProvenance,
        provenance: Provenance,
        kind: GameplayKind,
    ) {
        self.push_entry(at, provenance, kind, None);
    }

    fn push_entry(
        &mut self,
        at: PacketProvenance,
        provenance: Provenance,
        kind: GameplayKind,
        repeat_of: Option<u64>,
    ) {
        let own_bytes = kind.text_bytes();
        let text_bytes = self.text_bytes + own_bytes;
        if self.timeline.ended.is_none() && self.timeline.events.len() < self.max_events {
            if text_bytes <= TEXT_BYTES {
                let event = GameplayEvent {
                    at,
                    provenance,
                    kind,
                    repeat_of,
                };
                let more = own_bytes + PLAYERS_PER_EVENT * JOINED_BYTES;
                if self.budget.push(&mut self.timeline.events, event, more) {
                    self.text_bytes = text_bytes;
                    return;
                }
            } else {
                self.issue(TimelineIssue::TextBudget);
            }
        }
        self.timeline.ended.get_or_insert(at);
        self.timeline.omitted_events = self.timeline.omitted_events.saturating_add(1);
    }

    /// Records an observed message, marking an identical earlier message at
    /// the same packet clock. Untimed packets are never marked.
    pub(crate) fn observe(&mut self, at: PacketProvenance, kind: GameplayKind, key: &[u8]) {
        let clock = crate::replay_time(at);
        if clock != self.window_clock {
            self.window.clear();
            self.window_bytes = 0;
            self.window_clock = clock;
        }
        let mut repeat_of = None;
        if clock.is_some() {
            repeat_of = self.window.get(key).copied();
            if repeat_of.is_none() {
                if self.window.len() < REPEAT_WINDOW_MESSAGES
                    && self.window_bytes + key.len() <= REPEAT_WINDOW_BYTES
                {
                    self.window_bytes += key.len();
                    self.window.insert(key.into(), at.stream_packet_index);
                } else {
                    self.issue(TimelineIssue::RepeatWindowFull);
                }
            }
        }
        self.push_entry(at, Provenance::Observed, kind, repeat_of);
    }

    pub(crate) fn issue(&mut self, issue: TimelineIssue) {
        let n = self.timeline.issues.entry(issue).or_default();
        *n = n.saturating_add(1);
    }

    /// Charges the part changes of one entry.
    pub(crate) fn keep_parts(&mut self, parts: Vec<PartChange>) -> Box<[PartChange]> {
        if self.timeline.ended.is_some() || self.timeline.events.len() >= self.max_events {
            return Box::default();
        }
        if self.part_changes + parts.len() > PART_CHANGES
            || !self.budget.take(size_of_val(&parts[..]))
        {
            self.issue(TimelineIssue::PartChangesOmitted);
            return Box::default();
        }
        self.part_changes += parts.len();
        parts.into()
    }

    pub(crate) fn finish(mut self) -> Timeline {
        let mut players = std::mem::take(&mut self.displaced);
        players.extend(self.players.into_values());
        players.sort_by_key(|p| (p.slot, !p.displaced));
        self.timeline.players = players;
        self.timeline
    }

    /// Records a slot's statistics and an entry for each value that changed.
    pub(crate) fn stats(
        &mut self,
        slot: PlayerSlot,
        values: impl IntoIterator<Item = (Stat, i32)>,
        at: PacketProvenance,
    ) {
        let mut changes = Vec::new();
        if self.is_unconfirmed(slot) {
            self.record(slot);
            let known = self.since_gap.entry(slot).or_default();
            for (stat, after) in values {
                changes.extend(
                    known
                        .insert(stat, after)
                        .map(|before| (stat, before, after)),
                );
            }
        } else {
            let record = self.record(slot);
            for (stat, after) in values {
                let first = Observation::observed(after, at);
                let seen = record.observed.entry(stat);
                seen.or_insert(StatObserved { first, latest: at }).latest = at;
                let before = record.stats.insert(stat, after);
                changes.extend(before.map(|before| (stat, before, after)));
            }
        }
        changes.retain(|&(_, before, after)| before != after);
        for (stat, before, after) in changes {
            self.push(
                at,
                Provenance::Reconstructed,
                GameplayKind::StatChanged {
                    slot,
                    stat,
                    before,
                    after,
                },
            );
        }
    }

    /// After a missing part, damage has no baseline and each slot can have another
    /// account.
    pub(crate) fn lose(&mut self) {
        self.damage.clear();
        self.damage_parts = 0;
        self.window.clear();
        self.window_bytes = 0;
        self.after_gap = true;
        self.confirmed.clear();
        self.since_gap.clear();
        self.bot_flags.clear();
    }

    /// Whether the account of a slot was not recorded since the last missing part.
    fn is_unconfirmed(&self, slot: PlayerSlot) -> bool {
        self.after_gap && !self.confirmed.contains(&slot)
    }

    /// The record of a slot. While the account is not confirmed, a new one stays
    /// empty.
    fn record(&mut self, slot: PlayerSlot) -> &mut PlayerRecord {
        self.players
            .entry(slot)
            .or_insert_with(|| PlayerRecord::new(slot))
    }

    /// Records a slot's account and an entry when its name or holder changes.
    pub(crate) fn identity(
        &mut self,
        slot: PlayerSlot,
        account: i64,
        name: &[u8],
        at: PacketProvenance,
    ) {
        let unconfirmed = self.is_unconfirmed(slot);
        self.since_gap.remove(&slot);
        if self.after_gap {
            self.confirmed.insert(slot);
        }
        let replaced = self.account(slot, account, unconfirmed, at);
        if replaced || unconfirmed {
            self.bot_flags.remove(&slot);
        }
        let record = self.record(slot);
        if !replaced && !unconfirmed && record.name.as_deref() == Some(name) {
            return;
        }
        record.name = Some(name.into());
        self.push(
            at,
            Provenance::Observed,
            GameplayKind::PlayerIdentified {
                slot,
                name: name.into(),
                replaced,
            },
        );
    }

    /// A new account at a slot displaces the previous record and its
    /// statistic baseline. Displaced records share the event budget. Returns
    /// whether another account held the slot before. Values recorded without an
    /// account are those of another one if a part was missing since
    /// (`unconfirmed`).
    fn account(
        &mut self,
        slot: PlayerSlot,
        account: i64,
        unconfirmed: bool,
        at: PacketProvenance,
    ) -> bool {
        let record = self
            .players
            .entry(slot)
            .or_insert_with(|| PlayerRecord::new(slot));
        let is_empty = record.team.is_none()
            && !self.flagged.contains(&slot)
            && record.name.is_none()
            && record.stats.is_empty();
        match record.account_id {
            Some(a) if a == account => false,
            None if is_empty || !unconfirmed => {
                record.account_id = Some(account);
                false
            }
            _ => {
                let occupancy = record.occupancy + 1;
                let mut old = std::mem::replace(
                    record,
                    PlayerRecord {
                        account_id: Some(account),
                        since: Some(at),
                        occupancy,
                        ..PlayerRecord::new(slot)
                    },
                );
                self.issue(TimelineIssue::AccountChanged);
                self.replaced.insert(slot);
                self.flagged.remove(&slot);
                let cost = 1 + old.stats.len();
                old.displaced = true;
                if self.displaced_cost + cost <= self.max_events
                    && self
                        .budget
                        .push(&mut self.displaced, old, RECORD_BYTES + cost * STAT_BYTES)
                {
                    self.displaced_cost += cost;
                } else {
                    self.issue(TimelineIssue::PlayerRecordOmitted);
                }
                true
            }
        }
    }

    pub(crate) fn team(&mut self, slot: PlayerSlot, team: u8) {
        let unconfirmed = self.is_unconfirmed(slot);
        let record = self.record(slot);
        if !unconfirmed {
            record.team = Some(team);
        }
    }

    pub(crate) fn bot_flag(&mut self, slot: PlayerSlot, is_bot: bool, at: PacketProvenance) {
        self.record(slot);
        if !self.is_unconfirmed(slot) {
            self.flagged.insert(slot);
        }
        if self.bot_flags.insert(slot, is_bot) != Some(is_bot) {
            let kind = GameplayKind::BotFlag { slot, is_bot };
            self.push(at, Provenance::Observed, kind);
        }
    }
}
