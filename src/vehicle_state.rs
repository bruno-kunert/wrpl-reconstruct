//! Rounds, loading, repairs, replenishment, crew, fires, extinguishers and stowages of
//! vehicles over time ([`crate::Options::max_vehicle_states`]).
//!
//! Every value is as recorded, and belongs to the vehicle that was live at its
//! packet. A value that repeats is kept once, with its first and its last packet.
//! Nothing is assumed before the first record or carried over a missing part.
//! See `docs/vehicle-state.md` for the evidence and what is not recorded.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ops::Range;

use wrpl::aircraft;
use wrpl::ecs::{AmmoStowageSlot, AmmoStowageSync, DasNetSimpleEvent, EcsList, ListItem};
use wrpl::ground_sync::WeaponLoad;
use wrpl::recording::PacketProvenance;
use wrpl::reflection::{CrewLayout, CrewMember};

use crate::PartGap;
use crate::budget::{Budget, map_entry};
use crate::state::{Episode, Extent, ExtentGap, Issue, Moment, Observation, Untimed, replay_time};
use crate::weapons::{TurretSlot, WeaponPosition};

/// Recorded states of the vehicles of a recording.
#[derive(Debug, Clone, Default, PartialEq)]
#[non_exhaustive]
pub struct VehicleStates {
    /// Vehicles with at least one record, sorted by episode.
    pub vehicles: Vec<VehicleHistory>,
    /// Records that name no live vehicle at their packet, by reason. They are not
    /// kept and never attached to an earlier or later vehicle.
    pub unresolved: BTreeMap<Issue, u64>,
    /// Records beyond the limit, also those that repeat a value.
    pub omitted: u64,
    /// The packet of the first of them. All lists end there.
    pub ended: Option<PacketProvenance>,
    /// Records that did not decode, or hold a number that means nothing.
    pub decode_errors: u64,
}

impl VehicleStates {
    /// `None` if nothing was recorded for the vehicle, or nothing before
    /// [`Self::ended`].
    pub fn vehicle(&self, episode: Episode) -> Option<&VehicleHistory> {
        let found = self.vehicles.binary_search_by_key(&episode, |v| v.episode);
        found.ok().map(|i| &self.vehicles[i])
    }
}

/// A value that was recorded in `first` and, without another one between them, up to
/// `last`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Span<T> {
    pub value: T,
    pub first: PacketProvenance,
    pub last: PacketProvenance,
}

impl<T> Span<T> {
    /// Milliseconds from the last record of the value to a time. Zero up to that
    /// record, which then confirms the value. `None` if it has no clock.
    pub fn age_ms(&self, time_ms: u32) -> Option<u32> {
        Some(time_ms.saturating_sub(replay_time(self.last)?))
    }
}

/// Why a value is not known at a moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum StateGap {
    /// None was recorded for the vehicle up to the moment. It is neither zero nor full.
    /// Also before the vehicle was created, except inside a missing part.
    NotObserved,
    /// The vehicle was removed.
    Removed,
    /// A limit ended the lists before the moment ([`VehicleStates::ended`]).
    Ended,
    /// A part is missing between the vehicle and the moment, or around it.
    MissingPart,
    /// The time is after the last clock that was read, which can be long before the end
    /// of the match ([`crate::Report::reached_end`]). A [`Moment::Packet`] beyond the
    /// last packet gives the last state instead.
    AfterEnd,
    /// The packet clock does not tell. See [`Moment::Time`].
    Untimed,
}

impl From<Untimed> for StateGap {
    fn from(_: Untimed) -> Self {
        Self::Untimed
    }
}

impl From<ExtentGap> for StateGap {
    fn from(gap: ExtentGap) -> Self {
        match gap {
            ExtentGap::MissingPart => Self::MissingPart,
            ExtentGap::Untimed => Self::Untimed,
            ExtentGap::Removed => Self::Removed,
            ExtentGap::Ended => Self::Ended,
        }
    }
}

/// Recorded states of one vehicle episode. Every list is in packet order.
///
/// The death of the vehicle ends no list, and neither does a respawn in the same
/// entity. A lookup then gives the last record until the next one, with its age.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct VehicleHistory {
    pub episode: Episode,
    /// When the entity left the recording.
    pub removed: Option<PacketProvenance>,
    extent: Extent,
    end_ms: Option<u32>,
    /// Weapons with at least one record, sorted by place.
    pub weapons: Vec<WeaponHistory>,
    /// Remaining time of the repair in progress. See [`Self::repairs`].
    pub repair: Vec<Span<Countdown>>,
    /// Countdowns until the next rounds, by kind. Ground vehicles and ships only.
    pub replenishment: Vec<Replenishment>,
    /// Ground vehicles and ships only, as all that follows.
    pub crew: Vec<Span<Crew>>,
    /// Remaining time until a crew part is healed. [`Crew::healing_ready_seconds`] shows
    /// that it was.
    pub healing: Vec<Span<Countdown>>,
    /// The part that is healed, as its place in the list of all parts of the game
    /// version. A vehicle that is destroyed with a lost crew part names one too.
    pub healing_part: Vec<Span<Option<i16>>>,
    /// Whether the health of any crew part of a tank rises on its own, up to half.
    pub regenerating: Vec<Span<bool>>,
    pub fire: Vec<Span<Fire>>,
    /// See [`Self::extinguishings`].
    pub extinguisher: Vec<Span<Extinguisher>>,
    pub stowage: Vec<Span<Stowage>>,
    /// Parts that were restored, by whatever cause.
    pub restored: Vec<Observation<RestoredPart>>,
}

/// Which weapon of a vehicle a [`Load`] is of. The two are different lists, and
/// neither names a weapon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum WeaponPlace {
    /// Ground vehicles and ships: the weapon of a turret slot.
    Turret(TurretSlot),
    /// Aircraft: place in the vehicle's list of weapons.
    List(WeaponPosition),
}

#[derive(Debug, Clone, PartialEq)]
pub struct WeaponHistory {
    pub weapon: WeaponPlace,
    pub loads: Vec<Span<Load>>,
}

/// Rounds and loading of one weapon.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Load {
    /// Remaining rounds, with the loaded one. `None` for a weapon without a limit.
    /// An absolute count, no sum of recorded shots. The capacity is not recorded.
    pub rounds: Option<u32>,
    /// The same by bullet set. Empty for an aircraft weapon without sets, and for
    /// all aircraft in client recordings, whose counts by set are out of date.
    pub by_set: Box<[Option<u32>]>,
    /// Ground vehicles and ships only.
    pub loading: Option<Loading>,
}

/// Loading of the weapon of a turret slot. The times are mission seconds, which
/// agree with the packet clock within about a millisecond.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Loading {
    /// Place in [`Load::by_set`] that the next shot takes a round from.
    pub bullet_set: u8,
    /// The place that is selected for loading next. Not checked against the list.
    pub next_bullet_set: u8,
    /// When loading began, usually at the last shot. It moves on with the clock while
    /// loading is held up, and can also jump, even back, so a change alone is no shot.
    /// `None` before the first shot.
    pub start_seconds: Option<f32>,
    /// When the weapon can fire again. It moves too if loading is held up or takes
    /// another time. `None` if no time is set, which does not say that the weapon is
    /// ready.
    pub ready_seconds: Option<f32>,
}

impl Loading {
    /// Seconds from a time of the packet clock until loading ends, as far as known at
    /// the record. Zero once that time has passed. That does not say that a round is
    /// left, or that the weapon works.
    pub fn remaining_seconds(&self, time_ms: u32) -> Option<f32> {
        let left = f64::from(self.ready_seconds?) - f64::from(time_ms) / 1000.0;
        Some(left.max(0.0) as f32)
    }
}

/// A remaining time that counts down with the packet clock. Records that agree with
/// it within 0.15 s and never rise are one [`Span`]. Another end is another span.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Countdown {
    /// Seconds left at [`Span::first`]. `None` if nothing is counted.
    pub seconds: Option<f32>,
    /// Seconds left at [`Span::last`]. A countdown can pause without a record, so only
    /// this value tells how far it came.
    pub last_seconds: Option<f32>,
}

impl Span<Countdown> {
    /// Seconds left at a time, if the countdown goes on. This is no record: whether
    /// it did is known up to [`Self::last`] only. Below zero, the end passed without
    /// a record, as it does for a destroyed vehicle.
    pub fn remaining_seconds(&self, time_ms: u32) -> Option<f32> {
        let since = f64::from(time_ms) - f64::from(replay_time(self.first)?);
        Some((f64::from(self.value.seconds?) - since / 1000.0) as f32)
    }
}

/// The countdown of one group of weapons.
#[derive(Debug, Clone, PartialEq)]
pub struct Replenishment {
    pub kind: ReplenishmentKind,
    pub countdown: Vec<Span<Countdown>>,
}

/// Which weapons are replenished, by the name of the recorded variable. The slots that
/// belong to it are not recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum ReplenishmentKind {
    Bullet,
    SecondaryBullet,
    Rocket,
    SmokeGrenade,
    Torpedo,
    Bomb,
    MachineGun,
    CoaxialGun,
    Mortar,
}

impl ReplenishmentKind {
    /// By reflected variable of category 1.
    pub(crate) fn of_variable(id: u16) -> Option<Self> {
        Some(match id {
            78 => Self::Bullet,
            79 => Self::SecondaryBullet,
            80 => Self::Rocket,
            81 => Self::SmokeGrenade,
            85 => Self::Torpedo,
            86 => Self::Bomb,
            89 => Self::MachineGun,
            90 => Self::CoaxialGun,
            91 => Self::Mortar,
            _ => return None,
        })
    }
}

/// How a countdown went on after [`Span::last`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountdownEnd {
    /// It came to its end. New rounds nearly always came with it, but only [`Load`] shows
    /// them. Smoke grenades, torpedoes and bombs often have none there.
    RanOut,
    /// It went on with about the same time, mostly after it stood still.
    Paused,
    /// It ended with time left, also after a pause. Why is not recorded.
    Stopped,
    /// It went on with another time.
    Changed,
}

impl Replenishment {
    /// Every running countdown with its end. `None` if the records end first, or if the
    /// clock does not tell.
    pub fn ends(&self) -> impl Iterator<Item = (&Span<Countdown>, Option<CountdownEnd>)> {
        let next = self.countdown.iter().skip(1).map(Some).chain([None]);
        let running = self.countdown.iter().zip(next);
        running.filter_map(|(span, next)| {
            let left = span.value.last_seconds?;
            Some((span, next.and_then(|next| countdown_end(span, left, next))))
        })
    }
}

fn countdown_end(
    span: &Span<Countdown>,
    left: f32,
    next: &Span<Countdown>,
) -> Option<CountdownEnd> {
    let since = seconds_between(span.last, next.first)?;
    let is_due = since <= RECORDS_SECONDS && left - since <= COUNTDOWN_TOLERANCE_SECONDS;
    Some(match next.value.seconds {
        Some(now) if now <= left && left - now <= RESUMED_SECONDS => CountdownEnd::Paused,
        // A small rise is the same countdown, not the next one.
        Some(now) if !is_due || now - left <= COUNTDOWN_TOLERANCE_SECONDS => CountdownEnd::Changed,
        None if !is_due => CountdownEnd::Stopped,
        _ => CountdownEnd::RanOut,
    })
}

/// `None` without a clock, or if it goes back.
fn seconds_between(from: PacketProvenance, to: PacketProvenance) -> Option<f32> {
    let ms = replay_time(to)?.checked_sub(replay_time(from)?)?;
    Some(ms as f32 / 1000.0)
}

/// Records of a replenishment that counts down come every 82 ms, up to 0.3 s apart.
const RECORDS_SECONDS: f32 = 0.3;

/// A countdown that goes on after a pause has at most this much less.
const RESUMED_SECONDS: f32 = 0.25;

/// Crew of a ground vehicle or ship.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Crew {
    /// Crew that is left. For ships this is more than the members below.
    pub alive: u16,
    /// Mission seconds from which on the crew can be healed again. It is set, to a minute
    /// later, when a part was healed.
    pub healing_ready_seconds: Option<f32>,
    /// Positions in the vehicle. Their roles are not recorded. A replacement time below
    /// zero is none.
    pub members: Box<[CrewMember]>,
}

/// `EventFireSystemNetSync`: the parts that burn. The cause is not recorded here.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Fire {
    /// Can still be set for some milliseconds after the last part went out.
    pub is_burning: bool,
    pub parts: Box<[BurningPart]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct BurningPart {
    /// Place in the damage model of this vehicle.
    pub part_id: i16,
    /// Place in the list of all parts of the game version.
    pub global_part_id: i16,
    /// Place in a table of the game.
    pub fire_params_id: i32,
}

/// `EventExtinguishSystemNetSync`.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct Extinguisher {
    /// Extinguishers that a tank has left. Always zero for ships, which put out fires
    /// without one. In the only known case of an ally that put out the fire, it was the
    /// count of the ally that fell.
    pub count: u32,
    /// Seconds until extinguishing ends, from [`Span::first`]. Ships change it while they
    /// extinguish.
    pub seconds: Option<f32>,
    /// Seconds that the crew is busy, from [`Span::first`]. Tanks only. Mostly recorded
    /// with the start only, so its absence does not say that the crew is free.
    pub crew_busy_seconds: Option<f32>,
    /// Mission seconds from which on the next one can be used. Set when one was used, and
    /// cleared when the time has come.
    pub ready_seconds: Option<f32>,
}

/// From the first record with a time until extinguishing ends to the first without.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Extinguishing<'a> {
    pub records: &'a [Span<Extinguisher>],
    /// `None` if the records end before it, as they do for a destroyed vehicle.
    pub end: Option<&'a Span<Extinguisher>>,
}

impl Extinguishing<'_> {
    /// Whether it ended at its time, within 0.15 s. Other parts can still burn then. If
    /// not, it stopped before, for ships mostly because the fire was out. `None` if the
    /// end was not recorded, or only long after its time, or if the clock went back.
    pub fn is_completed(&self) -> Option<bool> {
        let last = self.records.last()?;
        let left = last.value.seconds? - seconds_between(last.first, self.end?.first)?;
        let is_known = left >= -COUNTDOWN_TOLERANCE_SECONDS;
        is_known.then_some(left <= COUNTDOWN_TOLERANCE_SECONDS)
    }
}

/// `EventAmmoStowageNetSync`: rounds or boxes outside of the weapons. Which stowage a
/// place belongs to, where it is and how much it holds is not recorded.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Stowage {
    /// Recorded timers, in seconds from [`Span::first`]. Below zero if one is overdue. A
    /// timer that ends seems to fill one place and to empty a later one. `None` if the
    /// record has no time, which does not say that nothing is under way. After the loss of
    /// a crew member, one can begin again without a record here.
    pub timer_seconds: Box<[Option<f32>]>,
    /// In the order of the vehicle, whose meaning is not recorded.
    pub places: Box<[AmmoStowageSlot]>,
}

/// `EventDamagePartRestored`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RestoredPart {
    /// Place in the damage model of this vehicle.
    pub part_id: i16,
    /// Place in the list of all parts of the game version.
    pub global_part_id: i16,
    /// Health that the part gets, 1 or more for all of it.
    pub target_relative_hp: f32,
}

/// One repair: the time from which a countdown was recorded until none was.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Repair<'a> {
    /// The countdown. There is a new span when its end changed.
    pub countdown: &'a [Span<Countdown>],
    /// The first record without a countdown. `None` if the records end before it.
    pub end: Option<PacketProvenance>,
    /// Parts restored with that record. Others are restored one by one while the repair
    /// runs ([`VehicleHistory::restored`]).
    pub restored: &'a [Observation<RestoredPart>],
}

impl Repair<'_> {
    /// Seconds that were left at [`Self::end`], by the last record before it. About zero
    /// or less if the time ran out, more if the repair stopped before. `None` if the end
    /// was not recorded or if the clock went back.
    pub fn seconds_left_at_end(&self) -> Option<f32> {
        let last = self.countdown.last()?;
        Some(last.value.last_seconds? - seconds_between(last.last, self.end?)?)
    }

    /// Whether the time ran out, within 0.15 s, and parts were restored with it. If
    /// not, the repair stopped before or restored nothing. `None` if the end was not
    /// recorded, or only after its time and without a part, or if the clock went back.
    pub fn is_completed(&self) -> Option<bool> {
        let left = self.seconds_left_at_end()?;
        if self.restored.is_empty() {
            return (left >= -COUNTDOWN_TOLERANCE_SECONDS).then_some(false);
        }
        Some(left <= COUNTDOWN_TOLERANCE_SECONDS)
    }
}

/// Largest difference between a countdown and the packet clock that makes no other
/// end. The clock of the records is up to about 0.05 s behind the sender's.
const COUNTDOWN_TOLERANCE_SECONDS: f32 = 0.15;

/// The parts of a repair are restored at the clock of its end or up to 50 ms before.
const RESTORED_BEFORE_END_MS: u32 = 100;

impl VehicleHistory {
    fn new(episode: Episode) -> Self {
        Self {
            episode,
            removed: None,
            extent: Extent::default(),
            end_ms: None,
            weapons: Vec::new(),
            repair: Vec::new(),
            replenishment: Vec::new(),
            crew: Vec::new(),
            healing: Vec::new(),
            healing_part: Vec::new(),
            regenerating: Vec::new(),
            fire: Vec::new(),
            extinguisher: Vec::new(),
            stowage: Vec::new(),
            restored: Vec::new(),
        }
    }

    fn is_empty(&self) -> bool {
        self.weapons.is_empty()
            && self.repair.is_empty()
            && self.replenishment.is_empty()
            && self.crew.is_empty()
            && self.healing.is_empty()
            && self.healing_part.is_empty()
            && self.regenerating.is_empty()
            && self.fire.is_empty()
            && self.extinguisher.is_empty()
            && self.stowage.is_empty()
            && self.restored.is_empty()
    }

    pub fn weapon(&self, weapon: WeaponPlace) -> Option<&WeaponHistory> {
        let found = self.weapons.binary_search_by_key(&weapon, |w| w.weapon);
        found.ok().map(|i| &self.weapons[i])
    }

    /// The latest record of a weapon at a moment, however old it is
    /// ([`Span::age_ms`]).
    pub fn load_at(&self, weapon: WeaponPlace, at: Moment) -> Result<&Span<Load>, StateGap> {
        self.latest(self.weapon(weapon).map_or(&[], |w| &w.loads), at)
    }

    /// As [`Self::load_at`] for [`Self::repair`].
    pub fn repair_at(&self, at: Moment) -> Result<&Span<Countdown>, StateGap> {
        self.latest(&self.repair, at)
    }

    /// As [`Self::load_at`] for a countdown of [`Self::replenishment`].
    pub fn replenishment_at(
        &self,
        kind: ReplenishmentKind,
        at: Moment,
    ) -> Result<&Span<Countdown>, StateGap> {
        let of_kind = self.replenishment.iter().find(|r| r.kind == kind);
        self.latest(of_kind.map_or(&[], |r| &r.countdown), at)
    }

    /// As [`Self::load_at`] for [`Self::crew`].
    pub fn crew_at(&self, at: Moment) -> Result<&Span<Crew>, StateGap> {
        self.latest(&self.crew, at)
    }

    /// As [`Self::load_at`] for [`Self::healing`].
    pub fn healing_at(&self, at: Moment) -> Result<&Span<Countdown>, StateGap> {
        self.latest(&self.healing, at)
    }

    /// As [`Self::load_at`] for [`Self::healing_part`].
    pub fn healing_part_at(&self, at: Moment) -> Result<&Span<Option<i16>>, StateGap> {
        self.latest(&self.healing_part, at)
    }

    /// As [`Self::load_at`] for [`Self::regenerating`].
    pub fn regenerating_at(&self, at: Moment) -> Result<&Span<bool>, StateGap> {
        self.latest(&self.regenerating, at)
    }

    /// As [`Self::load_at`] for [`Self::fire`].
    pub fn fire_at(&self, at: Moment) -> Result<&Span<Fire>, StateGap> {
        self.latest(&self.fire, at)
    }

    /// As [`Self::load_at`] for [`Self::extinguisher`].
    pub fn extinguisher_at(&self, at: Moment) -> Result<&Span<Extinguisher>, StateGap> {
        self.latest(&self.extinguisher, at)
    }

    /// As [`Self::load_at`] for [`Self::stowage`].
    pub fn stowage_at(&self, at: Moment) -> Result<&Span<Stowage>, StateGap> {
        self.latest(&self.stowage, at)
    }

    fn latest<'a, T>(&self, spans: &'a [Span<T>], at: Moment) -> Result<&'a Span<T>, StateGap> {
        self.extent.known_at(at, self.removed)?;
        if matches!(at, Moment::Time(time) if self.end_ms.is_none_or(|end| time > end)) {
            return Err(StateGap::AfterEnd);
        }
        let latest = at.latest(spans, |span| Some(span.first))?;
        latest.ok_or(StateGap::NotObserved)
    }

    /// The repairs in packet order.
    pub fn repairs(&self) -> impl Iterator<Item = Repair<'_>> {
        let is_running = |span: &Span<Countdown>| span.value.seconds.is_some();
        let mut rest = &self.repair[..];
        std::iter::from_fn(move || {
            rest = &rest[rest.iter().position(is_running)?..];
            let count = rest.iter().take_while(|span| is_running(span)).count();
            let (countdown, after) = rest.split_at(count);
            rest = after;
            let end = after.first().map(|span| span.first);
            let restored = countdown.first().zip(end);
            let restored =
                restored.map_or(&[][..], |(first, end)| self.restored_with(first.first, end));
            Some(Repair {
                countdown,
                end,
                restored,
            })
        })
    }

    /// The uses of extinguishers in packet order.
    pub fn extinguishings(&self) -> impl Iterator<Item = Extinguishing<'_>> {
        let is_running = |span: &Span<Extinguisher>| span.value.seconds.is_some();
        let mut rest = &self.extinguisher[..];
        std::iter::from_fn(move || {
            rest = &rest[rest.iter().position(is_running)?..];
            let count = rest.iter().take_while(|span| is_running(span)).count();
            let (records, after) = rest.split_at(count);
            rest = after;
            Some(Extinguishing {
                records,
                end: after.first(),
            })
        })
    }

    /// The parts restored between the first record of a countdown and its end, with the end.
    fn restored_with(
        &self,
        first: PacketProvenance,
        end: PacketProvenance,
    ) -> &[Observation<RestoredPart>] {
        let before = |at: PacketProvenance| {
            let is_before =
                |part: &Observation<_>| part.at.stream_packet_index < at.stream_packet_index;
            self.restored.partition_point(is_before)
        };
        let (from, until) = (before(first), before(end));
        let with_end = |part: &&Observation<_>| match (part.time_ms(), replay_time(end)) {
            (Some(part), Some(end)) => part <= end && end - part <= RESTORED_BEFORE_END_MS,
            _ => false,
        };
        let count = self.restored[from..until].iter().rev();
        let count = count.take_while(with_end).count();
        &self.restored[until - count..until]
    }
}

/// The states while the recording is walked.
#[derive(Debug)]
pub(crate) struct State {
    out: VehicleStates,
    vehicles: BTreeMap<Episode, VehicleHistory>,
    is_server: bool,
    used: usize,
    limit: usize,
    budget: Budget,
}

/// In the map of the pass and in the list of the report.
const VEHICLE_BYTES: usize = map_entry::<Episode, VehicleHistory>() + size_of::<VehicleHistory>();

/// The rest of the limit and the budget for one vehicle.
struct Room<'s> {
    used: &'s mut usize,
    limit: usize,
    budget: &'s Budget,
}

impl Room<'_> {
    /// Returns whether the value was kept.
    #[must_use]
    fn push<T>(&mut self, list: &mut Vec<T>, value: T, owned: usize) -> bool {
        let fits = *self.used < self.limit && self.budget.push(list, value, owned);
        *self.used += usize::from(fits);
        fits
    }

    /// Extends the last span or begins another. `value` is made only if there is room for it
    /// and the `owned` bytes that it needs elsewhere. Returns whether the record was kept.
    #[must_use]
    fn record<T>(
        &mut self,
        spans: &mut Vec<Span<T>>,
        at: PacketProvenance,
        is_same: impl FnOnce(&Span<T>) -> bool,
        owned: usize,
        value: impl FnOnce() -> T,
    ) -> bool {
        if let Some(last) = spans.last_mut()
            && is_same(last)
        {
            last.last = at;
            return true;
        }
        let fits = *self.used < self.limit && self.budget.reserve(spans, 1, owned);
        if fits {
            *self.used += 1;
            spans.push(Span {
                value: value(),
                first: at,
                last: at,
            });
        }
        fits
    }

    /// `None` if nothing is counted.
    #[must_use]
    fn countdown(
        &mut self,
        spans: &mut Vec<Span<Countdown>>,
        seconds: Option<f32>,
        at: PacketProvenance,
    ) -> bool {
        let is_same = |last: &Span<Countdown>| match (last.value.last_seconds, seconds) {
            (None, None) => true,
            (Some(before), Some(now)) => {
                let expected = replay_time(at).and_then(|ms| last.remaining_seconds(ms));
                now <= before
                    && expected.is_some_and(|e| (e - now).abs() <= COUNTDOWN_TOLERANCE_SECONDS)
            }
            _ => false,
        };
        let new = Countdown {
            seconds,
            last_seconds: seconds,
        };
        let is_kept = self.record(spans, at, is_same, 0, || new);
        if is_kept && let Some(last) = spans.last_mut() {
            last.value.last_seconds = seconds;
        }
        is_kept
    }
}

/// Collects without more room than the list needs.
fn exactly<T>(n: usize, items: impl Iterator<Item = T>) -> Box<[T]> {
    let mut list = Vec::with_capacity(n);
    list.extend(items.take(n));
    list.into_boxed_slice()
}

impl State {
    pub(crate) fn new(limit: usize, is_server: bool, budget: Budget) -> Self {
        Self {
            out: VehicleStates::default(),
            vehicles: BTreeMap::new(),
            is_server,
            used: 0,
            limit,
            budget,
        }
    }

    /// Lets `add` record something of a vehicle. After the first record that does not
    /// fit, none is kept, so that all lists end together.
    fn keep(
        &mut self,
        vehicle: Result<Episode, Issue>,
        at: PacketProvenance,
        add: impl FnOnce(&mut VehicleHistory, &mut Room<'_>) -> bool,
    ) {
        let episode = match vehicle {
            Ok(episode) => episode,
            Err(issue) => {
                *self.out.unresolved.entry(issue).or_default() += 1;
                return;
            }
        };
        let mut room = Room {
            used: &mut self.used,
            limit: self.limit,
            budget: &self.budget,
        };
        let is_kept = self.out.ended.is_none()
            && match self.vehicles.entry(episode) {
                Entry::Occupied(mut known) => add(known.get_mut(), &mut room),
                Entry::Vacant(place) => {
                    let mut new = VehicleHistory::new(episode);
                    let is_kept = add(&mut new, &mut room)
                        && (new.is_empty() || room.budget.take(VEHICLE_BYTES));
                    if is_kept && !new.is_empty() {
                        place.insert(new);
                    }
                    is_kept
                }
            };
        if !is_kept {
            self.out.ended.get_or_insert(at);
            self.out.omitted += 1;
        }
    }

    /// The slots of one ground record.
    pub(crate) fn turret_loads<'a>(
        &mut self,
        vehicle: Result<Episode, Issue>,
        loads: impl Iterator<Item = Option<WeaponLoad<'a>>>,
        at: PacketProvenance,
    ) {
        let mut errors = 0;
        self.keep(vehicle, at, |v, room| {
            let loads = loads
                .enumerate()
                .filter_map(|(slot, load)| Some((slot, load?)));
            for (slot, load) in loads {
                let is_time = |seconds: f32| seconds.is_finite() && seconds >= 0.0;
                if !is_time(load.load_start_seconds)
                    || !is_time(load.ready_seconds)
                    || usize::from(load.bullet_set) >= load.rounds().len()
                {
                    errors += 1;
                    continue;
                }
                let loading = Loading {
                    bullet_set: load.bullet_set,
                    next_bullet_set: load.next_bullet_set,
                    start_seconds: Some(load.load_start_seconds).filter(|s| *s > 0.0),
                    ready_seconds: Some(load.ready_seconds).filter(|s| *s > 0.0),
                };
                let limited =
                    |rounds: u16| (rounds != WeaponLoad::UNLIMITED).then_some(rounds.into());
                // The slot count is one byte.
                let place = WeaponPlace::Turret(TurretSlot(slot as u8));
                let rounds = || load.rounds().map(limited);
                if !v.load(place, at, Some(loading), rounds, None, room) {
                    return false;
                }
            }
            true
        });
        self.out.decode_errors += errors;
    }

    /// The weapons of one aircraft record.
    pub(crate) fn aircraft_loads(
        &mut self,
        vehicle: Result<Episode, Issue>,
        weapons: &aircraft::Weapons<'_>,
        at: PacketProvenance,
    ) {
        let is_server = self.is_server;
        let mut errors = 0;
        self.keep(vehicle, at, |v, room| {
            for (i, weapon) in (0..).zip(weapons.iter()) {
                let sets = || weapon.values.iter().filter(|_| is_server);
                let total = u32::try_from(weapon.value).ok();
                if total.is_none() || sets().any(|rounds| rounds < 0) {
                    errors += 1;
                    continue;
                }
                let place = WeaponPlace::List(WeaponPosition(i));
                let by_set = || sets().map(|rounds| u32::try_from(rounds).ok());
                if !v.load(place, at, None, by_set, total, room) {
                    return false;
                }
            }
            true
        });
        self.out.decode_errors += errors;
    }

    pub(crate) fn repair(
        &mut self,
        vehicle: Result<Episode, Issue>,
        seconds: f32,
        at: PacketProvenance,
    ) {
        self.countdown(vehicle, seconds, at, |v, left, room| {
            room.countdown(&mut v.repair, left, at)
        });
    }

    pub(crate) fn healing(
        &mut self,
        vehicle: Result<Episode, Issue>,
        seconds: f32,
        at: PacketProvenance,
    ) {
        self.countdown(vehicle, seconds, at, |v, left, room| {
            room.countdown(&mut v.healing, left, at)
        });
    }

    pub(crate) fn replenishment(
        &mut self,
        vehicle: Result<Episode, Issue>,
        kind: ReplenishmentKind,
        seconds: f32,
        at: PacketProvenance,
    ) {
        self.countdown(vehicle, seconds, at, |v, left, room| {
            if let Some(known) = v.replenishment.iter_mut().find(|r| r.kind == kind) {
                return room.countdown(&mut known.countdown, left, at);
            }
            let mut countdown = Vec::new();
            let is_kept = room.budget.reserve(&mut v.replenishment, 1, 0)
                && room.countdown(&mut countdown, left, at);
            if is_kept {
                v.replenishment.push(Replenishment { kind, countdown });
            }
            is_kept
        });
    }

    fn countdown(
        &mut self,
        vehicle: Result<Episode, Issue>,
        seconds: f32,
        at: PacketProvenance,
        add: impl FnOnce(&mut VehicleHistory, Option<f32>, &mut Room<'_>) -> bool,
    ) {
        if !seconds.is_finite() {
            return self.error();
        }
        let left = Some(seconds).filter(|s| *s > 0.0);
        self.keep(vehicle, at, |v, room| add(v, left, room));
    }

    /// Without members the vehicle has no crew layout.
    pub(crate) fn crew(
        &mut self,
        vehicle: Result<Episode, Issue>,
        layout: &CrewLayout<'_>,
        at: PacketProvenance,
    ) {
        let Some(head) = layout.head() else {
            return;
        };
        let mut seconds = layout.members().filter_map(|m| m.replacement_seconds);
        let deadline = head.healing_cooldown_deadline;
        if seconds.any(|seconds| !seconds.is_finite()) || !deadline.is_finite() {
            return self.error();
        }
        let healing_ready_seconds = Some(deadline).filter(|s| *s > 0.0);
        self.keep(vehicle, at, |v, room| {
            let is_same = |last: &Span<Crew>| {
                last.value.alive == head.alive_count
                    && last.value.healing_ready_seconds == healing_ready_seconds
                    && last.value.members.iter().copied().eq(layout.members())
            };
            let n = usize::from(layout.len());
            let owned = n * size_of::<CrewMember>();
            room.record(&mut v.crew, at, is_same, owned, || Crew {
                alive: head.alive_count,
                healing_ready_seconds,
                members: exactly(n, layout.members()),
            })
        });
    }

    /// `0xffff` names no part.
    pub(crate) fn healing_part(
        &mut self,
        vehicle: Result<Episode, Issue>,
        part: u16,
        at: PacketProvenance,
    ) {
        let part = (part != u16::MAX).then_some(part as i16);
        self.keep(vehicle, at, |v, room| {
            let is_same = |last: &Span<_>| last.value == part;
            room.record(&mut v.healing_part, at, is_same, 0, || part)
        });
    }

    pub(crate) fn regenerating(
        &mut self,
        vehicle: Result<Episode, Issue>,
        is_on: bool,
        at: PacketProvenance,
    ) {
        self.keep(vehicle, at, |v, room| {
            let is_same = |last: &Span<_>| last.value == is_on;
            room.record(&mut v.regenerating, at, is_same, 0, || is_on)
        });
    }

    /// Three words for each part: its two places, its parameters and an effect, which is
    /// no state of the vehicle.
    pub(crate) fn fire(
        &mut self,
        vehicle: Result<Episode, Issue>,
        is_burning: bool,
        data: &EcsList<'_>,
        at: PacketProvenance,
    ) {
        if !data.count.is_multiple_of(3) {
            return self.error();
        }
        let parts = || {
            let mut words = data.items().filter_map(|item| match item {
                ListItem::Raw(word) => word.reader().u32_le().ok(),
                _ => None,
            });
            std::iter::from_fn(move || {
                let [part, params, _effect] = [words.next()?, words.next()?, words.next()?];
                Some(BurningPart {
                    part_id: part as i16,
                    global_part_id: (part >> 16) as i16,
                    fire_params_id: params as i32,
                })
            })
        };
        self.keep(vehicle, at, |v, room| {
            let is_same = |last: &Span<Fire>| {
                last.value.is_burning == is_burning && last.value.parts.iter().copied().eq(parts())
            };
            let n = data.count as usize / 3;
            let owned = n.saturating_mul(size_of::<BurningPart>());
            room.record(&mut v.fire, at, is_same, owned, || Fire {
                is_burning,
                parts: exactly(n, parts()),
            })
        });
    }

    pub(crate) fn extinguisher(
        &mut self,
        vehicle: Result<Episode, Issue>,
        event: &DasNetSimpleEvent<'_>,
        at: PacketProvenance,
    ) {
        let &DasNetSimpleEvent::ExtinguishSystemNetSync {
            crew_busy_remaining_time: busy,
            extinguisher_remaining_time: left,
            time_to_next_extinguisher: ready,
            extinguisher_count,
        } = event
        else {
            return;
        };
        let count = u32::try_from(extinguisher_count);
        let (Ok(count), true) = (count, [busy, left, ready].iter().all(|s| s.is_finite())) else {
            return self.error();
        };
        let some = |seconds: f32| Some(seconds).filter(|s| *s > 0.0);
        let value = Extinguisher {
            count,
            seconds: some(left),
            crew_busy_seconds: some(busy),
            ready_seconds: some(ready),
        };
        self.keep(vehicle, at, |v, room| {
            // A time that is left is one of its record.
            let is_same = |last: &Span<Extinguisher>| {
                last.value == value && value.seconds.or(value.crew_busy_seconds).is_none()
            };
            room.record(&mut v.extinguisher, at, is_same, 0, || value)
        });
    }

    pub(crate) fn stowage(
        &mut self,
        vehicle: Result<Episode, Issue>,
        sync: &AmmoStowageSync<'_>,
        at: PacketProvenance,
    ) {
        if sync.timers().flatten().any(|seconds| !seconds.is_finite()) {
            return self.error();
        }
        self.keep(vehicle, at, |v, room| {
            let is_same = |last: &Span<Stowage>| {
                sync.timers().all(|seconds| seconds.is_none())
                    && last.value.timer_seconds.iter().copied().eq(sync.timers())
                    && last.value.places.iter().copied().eq(sync.slots())
            };
            let (timers, places) = (sync.timer_count as usize, sync.slot_count as usize);
            let owned = timers.saturating_mul(size_of::<Option<f32>>());
            let owned = owned.saturating_add(places.saturating_mul(size_of::<AmmoStowageSlot>()));
            room.record(&mut v.stowage, at, is_same, owned, || Stowage {
                timer_seconds: exactly(timers, sync.timers()),
                places: exactly(places, sync.slots()),
            })
        });
    }

    pub(crate) fn restored(
        &mut self,
        vehicle: Result<Episode, Issue>,
        part: RestoredPart,
        at: PacketProvenance,
    ) {
        if !part.target_relative_hp.is_finite() {
            return self.error();
        }
        self.keep(vehicle, at, |v, room| {
            room.push(&mut v.restored, Observation::observed(part, at), 0)
        });
    }

    pub(crate) fn remove(&mut self, episode: Episode, at: PacketProvenance) {
        if let Some(v) = self.vehicles.get_mut(&episode) {
            v.removed = Some(at);
        }
    }

    pub(crate) fn error(&mut self) {
        self.out.decode_errors += 1;
    }

    pub(crate) fn finish(
        self,
        gaps: &[PartGap],
        regressed: Option<&Range<u32>>,
        end_ms: Option<u32>,
    ) -> VehicleStates {
        let ended = self.out.ended;
        let vehicles = self.vehicles.into_values().map(|v| VehicleHistory {
            extent: Extent::new(v.episode, ended, gaps, regressed),
            end_ms,
            ..v
        });
        VehicleStates {
            vehicles: vehicles.collect(),
            ..self.out
        }
    }
}

impl VehicleHistory {
    /// `total` is the recorded one. Without it, it is the sum of the sets.
    fn load<I: Iterator<Item = Option<u32>>>(
        &mut self,
        weapon: WeaponPlace,
        at: PacketProvenance,
        loading: Option<Loading>,
        by_set: impl Fn() -> I,
        total: Option<u32>,
        room: &mut Room<'_>,
    ) -> bool {
        let rounds = total.or_else(|| by_set().sum());
        let is_same = |last: &Span<Load>| {
            let last = &last.value;
            last.rounds == rounds
                && last.loading == loading
                && last.by_set.iter().copied().eq(by_set())
        };
        let sets = by_set().count();
        let owned = sets * size_of::<Option<u32>>();
        let new = || Load {
            rounds,
            by_set: exactly(sets, by_set()),
            loading,
        };
        match self.weapons.binary_search_by_key(&weapon, |w| w.weapon) {
            Ok(i) => room.record(&mut self.weapons[i].loads, at, is_same, owned, new),
            Err(i) => {
                let mut loads = Vec::new();
                let is_kept = room.budget.reserve(&mut self.weapons, 1, 0)
                    && room.record(&mut loads, at, is_same, owned, new);
                if is_kept {
                    self.weapons.insert(i, WeaponHistory { weapon, loads });
                }
                is_kept
            }
        }
    }
}
