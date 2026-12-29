//! The history of one player of a recording ([`Combat::players`]).
//!
//! A [`Player`] is one account at one slot, so a slot that another account takes
//! gives a second player. Its history refers to [`Combat::entries`], in their
//! order. No record is copied, or left out because another one looks alike.
//!
//! | A record belongs to a player because | Example |
//! |---|---|
//! | it names the slot | kill credit, award, statistic, vehicle reference |
//! | it names a vehicle whose owner claim names the slot | firing, hit received, death of a vehicle |
//! | it names a projectile that such a vehicle launched | explosion, hit |
//!
//! The owner claim is that of the vehicle at the record. It says to whom the
//! vehicle belongs, not who operated a weapon. Everything is assigned with what
//! the recording has said up to the record. Later records change no assignment.
//!
//! What each event means and where it is available is in
//! `docs/player-history.md`.

use std::collections::BTreeMap;
use std::fmt;
use std::ops::Range;

use wrpl::ecs::EntityId;
use wrpl::recording::PacketProvenance;

use crate::Report;
use crate::combat::{Combat, CombatEntry, CombatKind};
use crate::projectiles::{Projectile, ProjectileExplosion};
use crate::state::{
    Episode, EventKind, Issue, Moment, Observation, PlayerSlot, RemovalState, UnitState, Untimed,
};
use crate::stats::{FinalResults, PlayerRecord, ResultRow, Stat};
use crate::timeline::{
    Award, ClientHit, DamageChange, DamageNotice, EntityTarget, GameplayKind, Hit, Kill, TargetGap,
    Timeline, TimelineIssue, UnitRespawn, UnitTarget,
};
use crate::weapons::{Firing, View, ViewGap};

/// One account at one slot of the recording. Not a person across recordings. An
/// account that returns to a slot after another one is another player here, with
/// the same [`PlayerRecord::account_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PlayerId {
    pub slot: PlayerSlot,
    /// Number of accounts that the slot had before
    /// ([`PlayerRecord::occupancy`]).
    pub occupancy: u32,
}

/// `SLOT`, or `SLOT#OCCUPANCY` for a later account.
impl fmt::Display for PlayerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.occupancy {
            0 => write!(f, "{}", self.slot.0),
            n => write!(f, "{}#{n}", self.slot.0),
        }
    }
}

/// The players of a recording and their histories.
#[derive(Debug, Clone)]
pub struct Players<'a> {
    report: &'a Report,
    /// Sorted by ID.
    list: Vec<Player<'a>>,
    /// What the histories were made from.
    pub sources: Sources,
    /// Players or vehicles in records that lead to no player, by reason. One record
    /// can name several. An unknown offender does not count if the record credits
    /// or names a player as well.
    pub unassigned: BTreeMap<AssignmentGap, u64>,
}

/// Where the histories can lack records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sources {
    pub timeline: Source,
    pub weapons: Source,
    pub projectiles: Source,
    /// [`Report::reached_end`]. If false, everything after the last packet read is
    /// missing.
    pub reached_end: bool,
    /// A part in the middle is missing ([`Report::part_gaps`]). No vehicle from
    /// before it is assigned to a player after it.
    pub skips_a_part: bool,
    /// [`Report::is_partial`]. If true, no vehicle is known, so histories hold
    /// only what names a slot.
    pub partial: bool,
    /// Packets, messages and fields that could hold a record or lead to its owner
    /// and were not decoded. [`Report::coverage`] and the lists of the report say
    /// which.
    pub undecoded: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    NotRequested,
    Whole,
    /// The list reached its limit at this packet.
    Ended(PacketProvenance),
}

impl Sources {
    /// Whether every source that was requested is whole, and the recording was read
    /// from its start to its end without anything undecoded.
    pub fn are_whole(&self) -> bool {
        let lists = [self.timeline, self.weapons, self.projectiles];
        let any_ended = lists.iter().any(|list| matches!(list, Source::Ended(_)));
        let read = self.reached_end && !self.skips_a_part && !self.partial;
        read && !any_ended && self.undecoded == 0
    }
}

fn undecoded(report: &Report, timeline: &Timeline) -> u64 {
    let packets = [
        Issue::AfterPartBoundary,
        Issue::EcsDecode,
        Issue::EcsConstruction,
        Issue::EcsComponent,
        Issue::MissingMessageClasses,
        Issue::DuplicateEntityCreation,
        Issue::MalformedOwnerSlot,
        Issue::MalformedUnitIndex,
        Issue::MpiEnvelope,
        Issue::MpiDecode,
        Issue::ReflectionDecode,
    ];
    let issues = &report.coverage.issues;
    let packets = packets.iter().filter_map(|issue| issues.get(issue));
    let messages = [
        TimelineIssue::MessageDecode,
        TimelineIssue::HitContextDetail,
        TimelineIssue::EcsMessageDecode,
        TimelineIssue::MessageLimit,
    ];
    let messages = messages
        .iter()
        .filter_map(|issue| timeline.issues.get(issue));
    let lists = [
        report.weapons.as_ref().map(|w| w.decode_errors),
        report.projectiles.as_ref().map(|p| p.decode_errors),
    ];
    let packets: u64 = packets.map(|i| i.count).sum();
    packets + messages.sum::<u64>() + lists.into_iter().flatten().sum::<u64>()
}

/// Why a record belongs to no player.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum AssignmentGap {
    /// The record says that there is no player or vehicle, or lacks the field.
    NotNamed,
    /// The vehicle has no owner, as most mission units.
    NoOwner,
    /// The record names a vehicle that is not live or not identified at its
    /// packet.
    VehicleUnknown,
    /// A reference that the slot's previous account left open.
    PreviousAccount,
    /// Chat holds a display name only.
    NameOnly,
    /// After the end of the timeline, owners and accounts are not known.
    TimelineEnded,
}

/// Why a player has no established vehicle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[non_exhaustive]
pub enum VehicleGap {
    /// No reference of this account was recorded so far.
    NoReference,
    /// The latest reference names no vehicle.
    Cleared,
    /// It names an entity that is not live.
    NotLive,
    /// The vehicle's owner claim is not known or names another slot.
    OwnerNotConfirmed,
    /// The vehicle was removed.
    Removed,
    /// Another account took the slot.
    Replaced,
    /// The reference is from before a missing part.
    MissingPart,
}

/// Why a value at a moment is not known.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HistoryGap {
    /// Nothing was recorded for this account up to the packet.
    NotObserved,
    /// The timeline ended before the moment, or a limit left out the record with the
    /// first values of the account ([`TimelineIssue::PlayerRecordOmitted`]).
    TimelineEnded,
    /// The moment is in a missing part or before a seek entry, or nothing about the
    /// value was recorded since one. Also a time that packets on both sides of a missing
    /// part have.
    MissingPart,
    /// The packet clock does not tell, because it goes back over the time, or because a
    /// packet without one can have changed the value before it. A lookup by packet has no
    /// such gap.
    Untimed,
    /// Another account took the slot before the moment ([`Player::replaced`]). Only of
    /// [`Player::bot_flag_at`].
    Replaced,
}

impl From<Untimed> for HistoryGap {
    fn from(_: Untimed) -> Self {
        Self::Untimed
    }
}

/// An interval in which a player's reference and the vehicle's owner claim agree.
/// This alone is no spawn, and the vehicle need not be alive.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerVehicle {
    pub episode: Episode,
    pub from: PacketProvenance,
    /// The packet of the next reference, the vehicle's removal, a change of its
    /// owner or another account at the slot, or the first one after a missing part.
    pub until: Option<PacketProvenance>,
}

#[derive(Debug, Clone)]
pub struct Player<'a> {
    pub id: PlayerId,
    /// Account, name, team and latest statistics. `None` if the slot had no
    /// player object, or if the record was not kept
    /// ([`crate::timeline::TimelineIssue::PlayerRecordOmitted`]).
    pub record: Option<&'a PlayerRecord>,
    /// The packet in which the account replaced another one at the slot.
    pub since: Option<PacketProvenance>,
    /// The packet in which another account took the slot. Entries about the
    /// player's vehicles can follow. After the end of the timeline, it needs the
    /// record of the next account.
    pub replaced: Option<PacketProvenance>,
    /// In packet order. A vehicle can appear again.
    pub vehicles: Vec<PlayerVehicle>,
    /// Every record about the player, in packet order. A record that concerns the
    /// player twice, such as a hit on an own vehicle, gives two entries.
    pub history: Vec<PlayerEntry<'a>>,
    statistics: BTreeMap<Stat, Vec<Observation<i32>>>,
    bot_flag: Vec<Observation<bool>>,
    report: &'a Report,
    /// The first packet that names the account.
    first: Option<PacketProvenance>,
    /// Missing parts, as places in the gaps of the report, each with the packet
    /// after it that records the account again, if there is one.
    unconfirmed: Vec<(usize, Option<PacketProvenance>)>,
}

/// One record about a player.
#[derive(Debug, Clone, Copy)]
pub struct PlayerEntry<'a> {
    pub event: PlayerEvent<'a>,
    /// The player's vehicle that the record concerns. `None` if it names only the
    /// slot.
    pub vehicle: Option<Episode>,
    /// The vehicle that is established for the player after the record. It can be
    /// another one than `vehicle`, whose wreck or missile still causes records.
    pub current: Result<Episode, VehicleGap>,
    /// The player's account was not recorded again since a missing part. The entry
    /// can belong to another one that took the slot meanwhile.
    pub unconfirmed: bool,
    /// The record with its packet, projectile and missing context.
    pub source: &'a CombatEntry<'a>,
}

/// What a record says about the player.
#[derive(Debug, Clone, Copy)]
#[non_exhaustive]
pub enum PlayerEvent<'a> {
    /// The recorded name or account of the slot.
    Identified {
        name: &'a [u8],
    },
    /// The first or a changed bot flag ([`Player::bot_flag_at`]).
    BotFlag {
        is_bot: bool,
    },
    /// The player's reference and the owner claim of [`PlayerEntry::vehicle`] agree
    /// from here on. `previous` is the vehicle established before, if any. This is
    /// not a spawn. The vehicle can be a placeholder.
    VehicleEstablished {
        previous: Option<Episode>,
    },
    /// The player's reference names no vehicle.
    VehicleCleared,
    /// The player's reference names an entity that is not established as the
    /// player's vehicle.
    VehicleUnresolved {
        entity: EntityId,
        gap: VehicleGap,
    },
    /// The entity that the player's reference already named was created. Its
    /// owner claim follows.
    ReferenceBound {
        entity: EntityId,
    },
    /// A respawn message for a vehicle of the player.
    /// [`PlayerEntry::current`] can name it only after the next reference.
    Respawned(&'a UnitRespawn),
    /// A vehicle of the player was created, without being established.
    VehicleCreated,
    /// The first or a changed state of the vehicle.
    VehicleState(UnitState),
    /// The state changed from alive to dead. Not a player's death, which
    /// [`Stat::Deaths`] counts.
    VehicleDied(UnitState),
    /// The state changed from dead to alive.
    VehicleRevived(UnitState),
    /// The vehicle left the recording. Not a death.
    VehicleRemoved(RemovalState),
    /// The vehicle's owner claim changed to this player, without establishing it.
    OwnerGained,
    /// The vehicle's owner claim changed from this player to another one, to none
    /// or to one that does not decode.
    OwnerLost,
    /// A death notice. Aircraft can get several for one death.
    DeathNotice,
    /// A sign of firing that names the vehicle. Bullets of one shot are together.
    /// Indirect ones begin far away from it, as those of artillery do.
    Fired(&'a [Observation<Firing>]),
    /// The vehicle's projectile was created. Its launch message is an entry of its
    /// own ([`Combat::launch_of`]).
    ProjectileLaunched(&'a Projectile),
    ProjectileExploded(&'a Projectile, &'a ProjectileExplosion),
    /// The projectile left the recording. Alone, this does not say why.
    ProjectileRemoved(&'a Projectile),
    /// A hit context names a vehicle of the player as offender or firing source,
    /// or a projectile that one launched.
    HitDealt(&'a Hit, HitProjectile<'a>),
    HitReceived(&'a Hit),
    /// The recording client's copy of a hit context, no further hit.
    HitCopyReceived(&'a ClientHit),
    /// A severe or critical damage notice that credits the player.
    DamageCredited(&'a DamageNotice),
    /// A severe or critical damage notice for a vehicle of the player.
    DamageNoticed(&'a DamageNotice),
    /// Two health records of the vehicle differ. Not a number of hits.
    HealthChanged(&'a DamageChange),
    PartKilled {
        part_id: i16,
    },
    /// A part got a new target health. Not proof of a repair by the player.
    PartRestored {
        part_id: i16,
    },
    /// A kill message credits the player. It names no projectile or hit as the
    /// cause.
    KillCredited(&'a Kill),
    /// A kill message names a vehicle of the player as offender but credits
    /// another slot or none.
    KillWithoutCredit(&'a Kill),
    /// A kill message names a vehicle of the player as victim.
    VehicleKilled(&'a Kill),
    Awarded(&'a Award),
    /// A counter of the player differs from the snapshot before. Nothing says
    /// why.
    Statistic {
        stat: Stat,
        before: i32,
        after: i32,
    },
}

/// The projectile that a hit context names.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HitProjectile<'a> {
    /// A vehicle of the player launched it.
    Own(&'a Projectile),
    /// Its launcher had another owner at the launch, none, or is not known.
    /// Aircraft in arcade tank battles have none, and the hit names a player's
    /// tank as offender.
    Other(&'a Projectile),
    /// None is known. That is normal for rounds of guns, which are no entities.
    /// [`CombatEntry::incomplete`] tells whether one can be missing.
    None,
}

/// What kind of evidence an event is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Basis {
    /// A message that the player's vehicle did something. It does not prove an
    /// input by the player.
    Action,
    /// A message about something that happened to the player or the vehicle, or was
    /// credited.
    Report,
    /// A recorded state.
    State,
    /// Reconstructed from two recorded states, or from a reference and a claim.
    Transition,
    /// A change of a counter.
    Statistic,
}

impl PlayerEvent<'_> {
    pub fn basis(&self) -> Basis {
        match self {
            Self::Fired(shot) => match shot[0].value {
                Firing::Bullet { indirect: true, .. } => Basis::Report,
                _ => Basis::Action,
            },
            Self::Respawned(_) | Self::ProjectileLaunched(_) => Basis::Action,
            Self::VehicleEstablished { .. }
            | Self::ReferenceBound { .. }
            | Self::VehicleDied(_)
            | Self::VehicleRevived(_)
            | Self::OwnerGained
            | Self::OwnerLost
            | Self::HealthChanged(_) => Basis::Transition,
            Self::Identified { .. }
            | Self::BotFlag { .. }
            | Self::VehicleCleared
            | Self::VehicleUnresolved { .. }
            | Self::VehicleState(_) => Basis::State,
            Self::Statistic { .. } => Basis::Statistic,
            Self::VehicleCreated
            | Self::VehicleRemoved(_)
            | Self::DeathNotice
            | Self::ProjectileExploded(..)
            | Self::ProjectileRemoved(_)
            | Self::HitDealt(..)
            | Self::HitReceived(_)
            | Self::HitCopyReceived(_)
            | Self::DamageCredited(_)
            | Self::DamageNoticed(_)
            | Self::PartKilled { .. }
            | Self::PartRestored { .. }
            | Self::KillCredited(_)
            | Self::KillWithoutCredit(_)
            | Self::VehicleKilled(_)
            | Self::Awarded(_) => Basis::Report,
        }
    }
}

impl PlayerEntry<'_> {
    /// Packet clock of the record, if it has one.
    pub fn time_ms(&self) -> Option<u32> {
        self.source.time_ms()
    }

    /// The packet of an identical earlier message at the same clock. See
    /// [`crate::timeline::GameplayEvent::repeat_of`].
    pub fn repeat_of(&self) -> Option<u64> {
        match self.source.kind {
            CombatKind::Gameplay(e) => e.repeat_of,
            _ => None,
        }
    }
}

impl Combat<'_> {
    /// Assigns the entries to players in one pass. `None` without a timeline
    /// ([`crate::Options::max_timeline_events`]), which holds the owners and
    /// accounts.
    pub fn players(&self) -> Option<Players<'_>> {
        let report = self.report();
        let timeline = report.timeline.as_ref()?;
        let source = |list: Option<Option<PacketProvenance>>| match list {
            None => Source::NotRequested,
            Some(None) => Source::Whole,
            Some(Some(at)) => Source::Ended(at),
        };
        let firings = report.weapons.as_ref().filter(|w| w.records.firings);
        let sources = Sources {
            timeline: source(Some(timeline.ended)),
            weapons: source(firings.map(|w| w.ended)),
            projectiles: source(report.projectiles.as_ref().map(|p| p.ended)),
            reached_end: report.reached_end(),
            skips_a_part: !report.part_gaps.is_empty(),
            partial: report.is_partial(),
            undecoded: undecoded(report, timeline),
        };
        let mut walk = Walk {
            report,
            list: Vec::new(),
            ids: BTreeMap::new(),
            slots: BTreeMap::new(),
            crossed: None,
            claims: BTreeMap::new(),
            launched: BTreeMap::new(),
            late: BTreeMap::new(),
            unassigned: BTreeMap::new(),
            timeline_ended: timeline.ended.map(|at| at.stream_packet_index),
        };
        for record in &timeline.players {
            let (slot, occupancy) = (record.slot, record.occupancy);
            let place = walk.add(PlayerId { slot, occupancy });
            let player = &mut walk.list[place].player;
            (player.record, player.since) = (Some(record), record.since);
            let first = record.observed.iter().map(|(&s, o)| (s, vec![o.first]));
            player.statistics.extend(first);
            if occupancy == 0 {
                walk.holder(slot);
            }
        }
        let gaps = report.part_gaps.iter().enumerate();
        let mut gaps = gaps.filter_map(|(i, gap)| Some((i, gap.next?)));
        let mut gap = gaps.next();
        for entry in self.entries() {
            while let Some((i, at)) = gap
                && at.stream_packet_index <= entry.at.stream_packet_index
            {
                walk.cross(i, at);
                gap = gaps.next();
            }
            walk.entry(entry);
        }
        for (i, at) in gap.into_iter().chain(gaps) {
            walk.cross(i, at);
        }
        let mut list: Vec<_> = walk.list.into_iter().map(|h| h.player).collect();
        for player in &mut list {
            // A first value of a statistic is no entry.
            let entry = player.history.first().map(|e| e.source.at);
            let values = player
                .statistics
                .values()
                .filter_map(|values| values.first());
            let all = entry.into_iter().chain(values.map(|value| value.at));
            let first = all.min_by_key(|at| at.stream_packet_index);
            player.first = player.since.or(first);
        }
        list.sort_by_key(|p| p.id);
        for i in 1..list.len() {
            let (id, since) = (list[i].id, list[i].since);
            let before = &mut list[i - 1];
            if (before.id.slot, before.id.occupancy + 1) == (id.slot, id.occupancy) {
                before.replaced = since;
            }
        }
        Some(Players {
            report,
            list,
            sources,
            unassigned: walk.unassigned,
        })
    }
}

impl<'a> Players<'a> {
    pub(crate) fn report(&self) -> &'a Report {
        self.report
    }

    /// The packets, in order and apart, at which the account of any slot was not
    /// recorded again since a missing part.
    pub(crate) fn unconfirmed(&self) -> Vec<Range<u64>> {
        let all = self.list.iter().flat_map(|player| {
            player.unconfirmed.iter().filter_map(|&(gap, until)| {
                let until = until.or(player.replaced);
                let until = until.map_or(u64::MAX, |at| at.stream_packet_index);
                Some(self.report.part_gaps[gap].next?.stream_packet_index..until)
            })
        });
        let mut all: Vec<_> = all.collect();
        all.sort_unstable_by_key(|packets| packets.start);
        all.dedup_by(|next, last| {
            let joined = next.start <= last.end;
            if joined {
                last.end = last.end.max(next.end);
            }
            joined
        });
        all
    }

    /// Every player with a record or an entry, sorted by ID.
    pub fn list(&self) -> &[Player<'a>] {
        &self.list
    }

    pub fn get(&self, id: PlayerId) -> Option<&Player<'a>> {
        let found = self.list.binary_search_by_key(&id, |p| p.id);
        found.ok().map(|i| &self.list[i])
    }

    /// The accounts that held a slot, in their order.
    pub fn of_slot(&self, slot: PlayerSlot) -> &[Player<'a>] {
        let first = self.list.partition_point(|p| p.id.slot < slot);
        let end = self.list.partition_point(|p| p.id.slot <= slot);
        &self.list[first..end]
    }

    /// The holder of a slot at a moment. An account counts from the first packet
    /// that names it, which can follow the actual change. After a missing part, the
    /// holder is not known until its account is recorded again.
    pub fn at(&self, slot: PlayerSlot, at: Moment) -> Result<&Player<'a>, HistoryGap> {
        known_at(self.report, at)?;
        let holders = self.of_slot(slot);
        let last = at.latest(holders, |player| player.first)?;
        let Some(holder) = last.filter(|player| player.first.is_some()) else {
            return Err(match holders.first() {
                // Nothing is known of the accounts before.
                Some(first) if first.id.occupancy > 0 => HistoryGap::TimelineEnded,
                Some(first) if first.is_record_omitted() => HistoryGap::TimelineEnded,
                _ => not_observed(self.report, at),
            });
        };
        match holder.confirmed_at(at)? {
            true => Ok(holder),
            false => Err(HistoryGap::MissingPart),
        }
    }

    /// The results row of each player in [`Self::list`], by account. `None` if no
    /// row, several rows or several players have the account.
    pub fn results<'r>(&self, results: &'r FinalResults) -> Vec<Option<&'r ResultRow>> {
        let mut rows = vec![Vec::new(); self.list.len()];
        if let Some(timeline) = &self.report.timeline {
            for (row, record) in results.rows.iter().zip(results.join(timeline)) {
                let id = record.map(|i| PlayerId {
                    slot: timeline.players[i].slot,
                    occupancy: timeline.players[i].occupancy,
                });
                let place = id.and_then(|id| self.list.binary_search_by_key(&id, |p| p.id).ok());
                if let Some(i) = place {
                    rows[i].push(row);
                }
            }
        }
        let single = rows.into_iter().map(|rows| match rows[..] {
            [row] => Some(row),
            _ => None,
        });
        single.collect()
    }
}

impl<'a> Player<'a> {
    fn new(id: PlayerId, report: &'a Report) -> Self {
        Self {
            id,
            record: None,
            since: None,
            replaced: None,
            vehicles: Vec::new(),
            history: Vec::new(),
            statistics: BTreeMap::new(),
            bot_flag: Vec::new(),
            report,
            first: None,
            unconfirmed: Vec::new(),
        }
    }

    /// Whether the account was recorded since the last missing part before a
    /// packet. Otherwise, another one can have the slot. Always true before the
    /// first missing part.
    pub fn is_confirmed_at(&self, packet: u64) -> bool {
        self.confirmed_at(Moment::Packet(packet)).unwrap_or(false)
    }

    fn confirmed_at(&self, at: Moment) -> Result<bool, Untimed> {
        let is_past = |&(gap, _): &(usize, _)| !at.is_before(&self.report.part_gaps[gap]);
        let next = match at {
            Moment::Packet(_) => self.unconfirmed.partition_point(is_past),
            Moment::Time(_) => {
                let last = self.unconfirmed.iter().rposition(is_past);
                last.map_or(0, |last| last + 1)
            }
        };
        match next.checked_sub(1).map(|last| self.unconfirmed[last].1) {
            None => Ok(true),
            Some(None) => Ok(false),
            Some(Some(until)) => at.includes(until),
        }
    }

    /// Whether a limit left out the record, and the first values with it.
    fn is_record_omitted(&self) -> bool {
        let timeline = self.report.timeline.as_ref();
        let omitted = TimelineIssue::PlayerRecordOmitted;
        self.record.is_none() && timeline.is_some_and(|t| t.issues.contains_key(&omitted))
    }

    fn is_unconfirmed(&self) -> bool {
        self.unconfirmed.last().is_some_and(|u| u.1.is_none())
    }

    /// The entries about one of the player's vehicles.
    pub fn vehicle_history(&self, vehicle: Episode) -> impl Iterator<Item = &PlayerEntry<'a>> {
        let history = self.history.iter();
        history.filter(move |e| e.vehicle == Some(vehicle))
    }

    /// The vehicle that is established for the player at a moment. `None` if the
    /// player has none then.
    pub fn vehicle_at(&self, at: Moment) -> Result<Option<&PlayerVehicle>, HistoryGap> {
        known_at(self.report, at)?;
        let last = at.latest(&self.vehicles, |vehicle| Some(vehicle.from))?;
        let last = last.filter(|vehicle| !self.crosses_gap(vehicle.from, at));
        let Some((vehicle, until)) = last.and_then(|v| Some((v, v.until?))) else {
            return Ok(last);
        };
        // The first packet after a missing part can be without a clock.
        let mut gaps = self.report.part_gaps.iter();
        if gaps.any(|gap| gap.next == Some(until)) {
            return Ok(last);
        }
        Ok((!at.includes(until)?).then_some(vehicle))
    }

    /// The latest camera and aim of the player's vehicle at a moment, however old they
    /// are ([`Observation::freshness`]). Only those recorded since the vehicle is
    /// established for the player ([`Self::vehicle_at`]), as earlier ones can be
    /// another player's. For any vehicle, see [`Report::view_at`].
    pub fn view_at(&self, at: Moment) -> Result<&'a Observation<View>, ViewGap> {
        let own = self.vehicle_at(at).map_err(|gap| match gap {
            HistoryGap::NotObserved => ViewGap::NotObserved,
            HistoryGap::TimelineEnded => ViewGap::Ended,
            HistoryGap::MissingPart => ViewGap::MissingPart,
            HistoryGap::Untimed => ViewGap::Untimed,
            HistoryGap::Replaced => ViewGap::NoVehicle,
        })?;
        let own = own.ok_or(ViewGap::NoVehicle)?;
        let view = self.report.view_at(own.episode, at)?;
        match view.at.stream_packet_index < own.from.stream_packet_index {
            true => Err(ViewGap::NotObserved),
            false => Ok(view),
        }
    }

    /// The first recorded value of a statistic and each changed one, with the
    /// packets that carried them. Snapshots are sent from time to time, so a
    /// change can be older than its packet, and one step can hold several. After
    /// the end of the timeline, changes are missing. Without [`Self::record`], the
    /// first value is missing and the first change begins the list. Values from
    /// times when the account was not confirmed ([`Self::is_confirmed_at`]) are
    /// entries of [`Self::history`] only.
    pub fn statistic(&self, stat: Stat) -> &[Observation<i32>] {
        self.statistics.get(&stat).map_or(&[], |values| values)
    }

    /// The latest value of a statistic that was recorded up to a moment. One from
    /// before a missing part is not known to be valid after it.
    pub fn statistic_at(&self, stat: Stat, at: Moment) -> Result<Observation<i32>, HistoryGap> {
        let last = self.latest_at(self.statistic(stat), at)?;
        last.ok_or_else(|| match self.is_record_omitted() {
            true => HistoryGap::TimelineEnded,
            false => not_observed(self.report, at),
        })
    }

    /// The first recorded bot flag of the account and each changed one, with the packets
    /// that carried them. A flag that is recorded again after a missing part is here
    /// too. Flags from times when the account was not confirmed
    /// ([`Self::is_confirmed_at`]) are entries of [`Self::history`] only.
    pub fn bot_flag(&self) -> &[Observation<bool>] {
        &self.bot_flag
    }

    /// Whether the game marked the player as a bot at a moment. An error says that this
    /// is not known, not that the player is a person.
    ///
    /// The flag is the game's own. Besides the game's bots, an account of a person can have
    /// it at first and lose it in the packet that marks the player as joined, so ask for
    /// the moment of interest. A flag that is not set does not say that a client is
    /// connected.
    pub fn bot_flag_at(&self, at: Moment) -> Result<Observation<bool>, HistoryGap> {
        let last = self.latest_at(&self.bot_flag, at)?;
        if let Some(replaced) = self.replaced
            && at.includes(replaced)?
        {
            return Err(HistoryGap::Replaced);
        }
        last.ok_or_else(|| not_observed(self.report, at))
    }

    /// The last of some values up to a moment. One from before a missing part is an
    /// error after it.
    fn latest_at<T: Copy>(
        &self,
        values: &[Observation<T>],
        at: Moment,
    ) -> Result<Option<Observation<T>>, HistoryGap> {
        known_at(self.report, at)?;
        let last = at.latest(values, |value| Some(value.at))?.copied();
        match last.is_some_and(|value| self.crosses_gap(value.at, at)) {
            true => Err(HistoryGap::MissingPart),
            false => Ok(last),
        }
    }

    /// Whether a part is missing between a record and a moment.
    fn crosses_gap(&self, recorded: PacketProvenance, at: Moment) -> bool {
        let recorded = Moment::Packet(recorded.stream_packet_index);
        let mut gaps = self.report.part_gaps.iter();
        gaps.any(|gap| recorded.is_before(gap) && !at.is_before(gap))
    }
}

/// Why nothing is known at a moment before the first record.
fn not_observed(report: &Report, at: Moment) -> HistoryGap {
    let is_whole = report.part_gaps.iter().all(|gap| at.is_before(gap));
    match is_whole && !report.is_partial() {
        true => HistoryGap::NotObserved,
        false => HistoryGap::MissingPart,
    }
}

/// Whether the timeline covers a moment.
fn known_at(report: &Report, at: Moment) -> Result<(), HistoryGap> {
    if let Moment::Time(time) = at
        && (report.is_before_entry(time) || report.part_gaps.iter().any(|gap| at.is_in_gap(gap)))
    {
        return Err(HistoryGap::MissingPart);
    }
    if at.is_ambiguous(report.regressed.as_ref()) {
        return Err(HistoryGap::Untimed);
    }
    let ended = report.timeline.as_ref().and_then(|t| t.ended);
    // An end without a clock can be before any time.
    match ended.is_some_and(|ended| at.includes(ended).unwrap_or(true)) {
        true => Err(HistoryGap::TimelineEnded),
        false => Ok(()),
    }
}

/// The assignment while the entries are walked. Players are places in `list`.
struct Walk<'a> {
    report: &'a Report,
    list: Vec<Holder<'a>>,
    ids: BTreeMap<PlayerId, usize>,
    slots: BTreeMap<PlayerSlot, Slot>,
    /// The last missing part before, as a place in the gaps of the report.
    crossed: Option<usize>,
    /// Every identified vehicle.
    claims: BTreeMap<Episode, Claim>,
    /// The launcher of each projectile with its owner, both at the creation.
    launched: BTreeMap<Episode, Owned>,
    /// Created entities that an open reference of a previous account of the slot
    /// names, with that player.
    late: BTreeMap<(Episode, PlayerSlot), usize>,
    unassigned: BTreeMap<AssignmentGap, u64>,
    timeline_ended: Option<u64>,
}

struct Holder<'a> {
    player: Player<'a>,
    reference: Result<Episode, VehicleGap>,
    current: Result<Episode, VehicleGap>,
}

struct Slot {
    holder: usize,
    /// An earlier holder whose reference is still the slot's last one, and can
    /// still be bound.
    open: Option<usize>,
}

#[derive(Clone, Copy)]
struct Claim {
    slot: Option<PlayerSlot>,
    /// The holder of `slot` at the claim, or a later one whose reference names the
    /// vehicle.
    owner: Option<usize>,
    removed: bool,
}

/// A player with the vehicle that led to it.
type Owned = Result<(usize, Episode), AssignmentGap>;

fn slot_of(raw: Option<i32>) -> Option<PlayerSlot> {
    raw.and_then(|raw| u16::try_from(raw).ok()).map(PlayerSlot)
}

impl<'a> Walk<'a> {
    fn add(&mut self, id: PlayerId) -> usize {
        *self.ids.entry(id).or_insert_with(|| {
            self.list.push(Holder {
                player: Player::new(id, self.report),
                reference: Err(VehicleGap::NoReference),
                current: Err(VehicleGap::NoReference),
            });
            self.list.len() - 1
        })
    }

    fn holder(&mut self, slot: PlayerSlot) -> usize {
        if let Some(known) = self.slots.get(&slot) {
            return known.holder;
        }
        let holder = self.add(PlayerId { slot, occupancy: 0 });
        let unconfirmed = self.crossed.map(|gap| (gap, None));
        self.list[holder].player.unconfirmed.extend(unconfirmed);
        self.slots.insert(slot, Slot { holder, open: None });
        holder
    }

    fn named(&mut self, raw: Option<i32>) -> Result<usize, AssignmentGap> {
        let slot = slot_of(raw).ok_or(AssignmentGap::NotNamed)?;
        Ok(self.holder(slot))
    }

    fn owner(&self, vehicle: Episode) -> Owned {
        match self.claims.get(&vehicle) {
            None => Err(AssignmentGap::VehicleUnknown),
            Some(claim) => {
                let owner = claim.owner.ok_or(AssignmentGap::NoOwner)?;
                Ok((owner, vehicle))
            }
        }
    }

    fn unit(&self, target: Option<UnitTarget>) -> Owned {
        match target.map(|t| t.resolved) {
            None | Some(Err(TargetGap::NoUnit)) => Err(AssignmentGap::NotNamed),
            Some(Err(_)) => Err(AssignmentGap::VehicleUnknown),
            Some(Ok(vehicle)) => self.owner(vehicle),
        }
    }

    fn entity(&self, target: EntityTarget) -> Owned {
        let vehicle = target.episode().ok_or(AssignmentGap::VehicleUnknown)?;
        self.owner(vehicle)
    }

    fn push(
        &mut self,
        player: Result<usize, AssignmentGap>,
        vehicle: Option<Episode>,
        event: PlayerEvent<'a>,
        source: &'a CombatEntry<'a>,
    ) {
        match player {
            Ok(place) => {
                let holder = &mut self.list[place];
                holder.player.history.push(PlayerEntry {
                    event,
                    vehicle,
                    current: holder.current,
                    unconfirmed: holder.player.is_unconfirmed(),
                    source,
                });
            }
            Err(gap) => self.miss(gap),
        }
    }

    fn miss(&mut self, gap: AssignmentGap) {
        *self.unassigned.entry(gap).or_default() += 1;
    }

    /// An event of a vehicle, for its owner.
    fn of(&mut self, owned: Owned, event: PlayerEvent<'a>, source: &'a CombatEntry<'a>) {
        let player = owned.map(|(player, _)| player);
        self.push(player, owned.ok().map(|(_, v)| v), event, source);
    }

    /// Compares the reference of a player with the claims after a change. Returns
    /// whether it establishes a vehicle.
    fn settle(&mut self, player: usize, at: PacketProvenance) -> bool {
        let holder = &mut self.list[player];
        let now = holder.reference.and_then(|v| match self.claims.get(&v) {
            Some(claim) if claim.removed => Err(VehicleGap::Removed),
            Some(claim) if claim.owner == Some(player) => Ok(v),
            _ => Err(VehicleGap::OwnerNotConfirmed),
        });
        let before = std::mem::replace(&mut holder.current, now);
        if before == now {
            return false;
        }
        let vehicles = &mut holder.player.vehicles;
        if before.is_ok()
            && let Some(last) = vehicles.last_mut()
        {
            last.until = Some(at);
        }
        if let Ok(episode) = now {
            vehicles.push(PlayerVehicle {
                episode,
                from: at,
                until: None,
            });
        }
        now.is_ok()
    }

    /// Records that a vehicle was just established.
    fn established(&mut self, player: usize, source: &'a CombatEntry<'a>) {
        let holder = &self.list[player];
        let before = holder.player.vehicles.iter().rev().nth(1);
        let previous = before.map(|v| v.episode);
        let event = PlayerEvent::VehicleEstablished { previous };
        self.push(Ok(player), holder.current.ok(), event, source);
    }

    /// After a missing part, every known reference can be out of date.
    fn cross(&mut self, gap: usize, at: PacketProvenance) {
        self.crossed = Some(gap);
        let holders = self.slots.values_mut().map(|slot| {
            slot.open = None;
            slot.holder
        });
        for player in holders.collect::<Vec<_>>() {
            let known = &mut self.list[player];
            if !known.player.is_unconfirmed() {
                known.player.unconfirmed.push((gap, None));
            }
            if known.reference != Err(VehicleGap::NoReference) {
                known.reference = Err(VehicleGap::MissingPart);
            }
            self.settle(player, at);
        }
    }

    fn entry(&mut self, source: &'a CombatEntry<'a>) {
        let event = match source.kind {
            CombatKind::Gameplay(event) => event,
            // About teams and objectives. See `Players::captures`.
            CombatKind::Mission(_) => return,
            // Its owner can have changed in an omitted entry.
            _ if self
                .timeline_ended
                .is_some_and(|ended| ended <= source.at.stream_packet_index) =>
            {
                return self.miss(AssignmentGap::TimelineEnded);
            }
            CombatKind::Firing { vehicle, shot } => {
                return self.of(self.owner(vehicle), PlayerEvent::Fired(shot), source);
            }
            CombatKind::Launched | CombatKind::Exploded(_) | CombatKind::Removed => {
                return self.projectile(source);
            }
        };
        let at = event.at;
        match &event.kind {
            GameplayKind::Kill(k) => {
                let credited = self.named(k.offender_player);
                let offender = self.unit(k.offender);
                let own = offender.ok().filter(|&(player, _)| Ok(player) == credited);
                let vehicle = own.map(|(_, vehicle)| vehicle);
                self.push(credited, vehicle, PlayerEvent::KillCredited(k), source);
                if offender.is_ok() && own.is_none() {
                    self.of(offender, PlayerEvent::KillWithoutCredit(k), source);
                }
                self.of(self.unit(k.victim), PlayerEvent::VehicleKilled(k), source);
            }
            GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => {
                let credited = self.named(d.offender_player);
                let offender = self.unit(d.offender).ok();
                let own = offender.filter(|&(player, _)| Ok(player) == credited);
                let vehicle = own.map(|(_, vehicle)| vehicle);
                self.push(credited, vehicle, PlayerEvent::DamageCredited(d), source);
                self.of(self.unit(d.victim), PlayerEvent::DamageNoticed(d), source);
            }
            GameplayKind::Hit(h) => {
                let launcher = source.projectile;
                let launcher = launcher.and_then(|p| self.launched.get(&p.episode)?.ok());
                let projectile = |player| match source.projectile {
                    None => HitProjectile::None,
                    Some(p) if launcher.is_some_and(|l| l.0 == player) => HitProjectile::Own(p),
                    Some(p) => HitProjectile::Other(p),
                };
                // The offender can be a later vehicle of the player who launched.
                let units = [h.spawner, h.offender].map(|unit| self.unit(unit));
                let named = [launcher, units[0].ok(), units[1].ok()];
                for i in 0..named.len() {
                    let Some((player, vehicle)) = named[i] else {
                        continue;
                    };
                    if !named[..i].iter().flatten().any(|n| n.0 == player) {
                        let event = PlayerEvent::HitDealt(h, projectile(player));
                        self.of(Ok((player, vehicle)), event, source);
                    }
                }
                if let ([None, None, None], Err(gap)) = (named, units[1]) {
                    self.miss(gap);
                }
                self.of(self.entity(h.victim), PlayerEvent::HitReceived(h), source);
            }
            GameplayKind::ClientHit(c) => {
                let owned = self.entity(c.recipient);
                self.of(owned, PlayerEvent::HitCopyReceived(c), source);
            }
            &GameplayKind::PartKilled {
                target, part_id, ..
            } => {
                let event = PlayerEvent::PartKilled { part_id };
                self.of(self.entity(target), event, source);
            }
            &GameplayKind::PartRestored {
                target, part_id, ..
            } => {
                let event = PlayerEvent::PartRestored { part_id };
                self.of(self.entity(target), event, source);
            }
            GameplayKind::UnitRespawned(r) => {
                self.of(self.entity(r.target), PlayerEvent::Respawned(r), source);
            }
            GameplayKind::UnitDead { target } => {
                self.of(self.entity(*target), PlayerEvent::DeathNotice, source);
            }
            GameplayKind::DamageChanged(d) => {
                self.of(self.entity(d.target), PlayerEvent::HealthChanged(d), source);
            }
            GameplayKind::Award(a) => {
                let player = self.named(a.player);
                self.push(player, None, PlayerEvent::Awarded(a), source);
            }
            GameplayKind::Chat(_) => {
                self.miss(AssignmentGap::NameOnly);
            }
            GameplayKind::PlayerIdentified {
                slot,
                name,
                replaced,
            } => {
                if *replaced {
                    self.replace(*slot, at);
                }
                let player = self.holder(*slot);
                if let Some((_, until @ None)) = self.list[player].player.unconfirmed.last_mut() {
                    *until = Some(at);
                }
                let event = PlayerEvent::Identified { name };
                self.push(Ok(player), None, event, source);
            }
            &GameplayKind::BotFlag { slot, is_bot } => {
                let player = self.holder(slot);
                let known = &mut self.list[player].player;
                if !known.is_unconfirmed() {
                    known.bot_flag.push(Observation::observed(is_bot, at));
                }
                self.push(Ok(player), None, PlayerEvent::BotFlag { is_bot }, source);
            }
            &GameplayKind::StatChanged {
                slot,
                stat,
                before,
                after,
            } => {
                let player = self.holder(slot);
                let known = &mut self.list[player].player;
                if !known.is_unconfirmed() {
                    let values = known.statistics.entry(stat).or_default();
                    values.push(Observation::observed(after, at));
                }
                let event = PlayerEvent::Statistic {
                    stat,
                    before,
                    after,
                };
                self.push(Ok(player), None, event, source);
            }
            GameplayKind::Lifecycle { event, owner_slot } => {
                self.lifecycle(*event, slot_of(*owner_slot), source);
            }
        }
    }

    /// Projectiles belong to the owner of the launcher at the creation.
    fn projectile(&mut self, source: &'a CombatEntry<'a>) {
        let Some(p) = source.projectile else {
            return;
        };
        let event = match source.kind {
            CombatKind::Exploded(e) => PlayerEvent::ProjectileExploded(p, e),
            CombatKind::Removed => PlayerEvent::ProjectileRemoved(p),
            _ => PlayerEvent::ProjectileLaunched(p),
        };
        let owned = match self.launched.get(&p.episode) {
            Some(&owned) => owned,
            None => {
                let launcher = p
                    .launcher_episode
                    .map_err(|_| AssignmentGap::VehicleUnknown);
                let owned = launcher.and_then(|launcher| self.owner(launcher));
                self.launched.insert(p.episode, owned);
                owned
            }
        };
        self.of(owned, event, source);
    }

    /// Another account takes a slot. Vehicles stay with the previous one, unless a
    /// reference of the new one names them.
    fn replace(&mut self, slot: PlayerSlot, at: PacketProvenance) {
        let previous = self.holder(slot);
        let open = match self.list[previous].reference {
            Err(VehicleGap::NotLive) => Some(previous),
            _ => self.slots.get(&slot).and_then(|s| s.open),
        };
        self.list[previous].player.replaced = Some(at);
        self.list[previous].reference = Err(VehicleGap::Replaced);
        self.settle(previous, at);
        let occupancy = self.list[previous].player.id.occupancy + 1;
        let holder = self.add(PlayerId { slot, occupancy });
        self.list[holder].player.since = Some(at);
        self.slots.insert(slot, Slot { holder, open });
    }

    fn lifecycle(
        &mut self,
        event: EventKind,
        slot: Option<PlayerSlot>,
        source: &'a CombatEntry<'a>,
    ) {
        let at = source.at;
        match event {
            EventKind::OwnedUnitObserved {
                slot,
                entity,
                episode,
            } => {
                let player = self.holder(slot);
                self.slots.insert(
                    slot,
                    Slot {
                        holder: player,
                        open: None,
                    },
                );
                let missing = match entity.0 {
                    0 => VehicleGap::Cleared,
                    _ => VehicleGap::NotLive,
                };
                self.refer(player, slot, episode.ok_or(missing));
                self.settle(player, at);
                let event = match self.list[player].current {
                    Ok(_) => return self.established(player, source),
                    Err(VehicleGap::Cleared) => PlayerEvent::VehicleCleared,
                    Err(gap) => PlayerEvent::VehicleUnresolved { entity, gap },
                };
                self.push(Ok(player), None, event, source);
            }
            EventKind::OwnedUnitBound { slot, episode } => {
                let player = self.holder(slot);
                let open = self.slots.get_mut(&slot).and_then(|s| s.open.take());
                if let Some(previous) = open {
                    self.late.insert((episode, slot), previous);
                    return self.miss(AssignmentGap::PreviousAccount);
                }
                self.refer(player, slot, Ok(episode));
                if self.settle(player, at) {
                    return self.established(player, source);
                }
                let entity = episode.entity;
                let event = PlayerEvent::ReferenceBound { entity };
                self.push(Ok(player), None, event, source);
            }
            EventKind::VehicleIdentified(vehicle) => {
                let owner = slot.map(|slot| {
                    let late = self.late.remove(&(vehicle, slot));
                    late.unwrap_or_else(|| self.holder(slot))
                });
                self.claim(vehicle, slot, owner);
                self.owned(vehicle, PlayerEvent::VehicleCreated, source);
            }
            EventKind::OwnerClaimChanged { episode, .. } => {
                let before = self.claims.get(&episode).copied();
                if before.is_some_and(|b| b.slot == slot) {
                    // Only whether it is the owner's current vehicle changed.
                    return;
                }
                let owner = slot.map(|slot| self.holder(slot));
                self.claim(episode, slot, owner);
                if let Some(loser) = before.and_then(|b| b.owner) {
                    self.settle(loser, at);
                    let lost = Ok((loser, episode));
                    self.of(lost, PlayerEvent::OwnerLost, source);
                }
                self.owned(episode, PlayerEvent::OwnerGained, source);
            }
            EventKind::VehicleRemoved { episode, state } => {
                let owned = self.owner(episode);
                if let Some(claim) = self.claims.get_mut(&episode) {
                    claim.removed = true;
                }
                if let Ok((player, _)) = owned {
                    self.settle(player, at);
                }
                self.of(owned, PlayerEvent::VehicleRemoved(state), source);
            }
            EventKind::UnitStatusObserved { episode, state } => {
                let event = PlayerEvent::VehicleState(state);
                self.of(self.owner(episode), event, source);
            }
            EventKind::VehicleDied { episode, state } => {
                let event = PlayerEvent::VehicleDied(state);
                self.of(self.owner(episode), event, source);
            }
            EventKind::VehicleRevived { episode, state } => {
                let event = PlayerEvent::VehicleRevived(state);
                self.of(self.owner(episode), event, source);
            }
            // The timeline lists no other events.
            EventKind::EntityCreated(_)
            | EventKind::EntityRemoved(_)
            | EventKind::UnitIndexChanged { .. } => {}
        }
    }

    /// Sets the reference of a player. A vehicle from before a change of the
    /// account belongs to the account that refers to it.
    fn refer(&mut self, player: usize, slot: PlayerSlot, reference: Result<Episode, VehicleGap>) {
        self.list[player].reference = reference;
        if let Ok(vehicle) = reference
            && let Some(claim) = self.claims.get_mut(&vehicle)
            && claim.slot == Some(slot)
        {
            claim.owner = Some(player);
        }
    }

    fn claim(&mut self, vehicle: Episode, slot: Option<PlayerSlot>, owner: Option<usize>) {
        let claim = Claim {
            slot,
            owner,
            removed: false,
        };
        self.claims.insert(vehicle, claim);
    }

    /// A new owner claim, which can establish the vehicle.
    fn owned(&mut self, vehicle: Episode, event: PlayerEvent<'a>, source: &'a CombatEntry<'a>) {
        let owned = self.owner(vehicle);
        if let Ok((player, _)) = owned
            && self.settle(player, source.at)
        {
            return self.established(player, source);
        }
        self.of(owned, event, source);
    }
}
