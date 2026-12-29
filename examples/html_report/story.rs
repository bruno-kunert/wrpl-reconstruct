//! Turns [`Timeline`](wrpl_reconstruct::timeline::Timeline) entries into
//! readable rows.
//!
//! A row states only what its entries record. Names, vehicles and owners are
//! those established at the entry's position in the timeline. Entries share a
//! row only when recorded keys tie them together: consecutive records of one
//! kind, subject and packet clock, or the only two copies of a hit context.
//! They are never joined because they are close in time. Every entry appears
//! in exactly one row, as a source or a repeat.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write;

use wrpl_reconstruct::timeline::{
    ClientHit, EntityTarget, GameplayEvent, GameplayKind, Hit, Kill, PartChange, TargetGap,
    UnitTarget,
};
use wrpl_reconstruct::wrpl::damage_model::PartHp;
use wrpl_reconstruct::{Episode, EventKind, Provenance, RemovalState, Report, UnitState};

use super::{Num, Text, Vehicles, bytes, list, or_unavailable, player_name, readable, write_list};

/// Groups of row categories and entry kinds, in page order.
pub const GROUPS: [&str; 5] = [
    "Vehicle lifecycle",
    "Player events",
    "Combat notifications",
    "Damage and health changes",
    "Statistics and chat",
];

/// Row categories: whether the page shows them at first, the index of their
/// group, and what one row is.
pub const CATEGORIES: [(&str, bool, usize, &str); 18] = [
    (
        "Spawn",
        true,
        1,
        "A respawn message for a vehicle that its owner's reference names, then or with its next change.",
    ),
    (
        "Vehicle change",
        true,
        1,
        "A player's reference names another vehicle, or none. This is not a spawn. The first one is often a placeholder.",
    ),
    (
        "Kill",
        true,
        2,
        "A Kill message. It can lack a credited player, and its victim can be a mission unit or a projectile.",
    ),
    (
        "Hit",
        true,
        2,
        "One recorded hit. Identical copies and the client's copy share its row. Not every hit is recorded.",
    ),
    (
        "Damage notice",
        true,
        2,
        "A severe or critical damage message. The criteria are unknown.",
    ),
    (
        "Damage change",
        true,
        3,
        "Two successive health snapshots of a vehicle differ. Not a number of hits.",
    ),
    (
        "Destroyed",
        true,
        0,
        "A vehicle's recorded state became dead, or was dead when first recorded. Includes mission units. Not a number of player deaths.",
    ),
    ("Chat", true, 4, "A chat message."),
    ("Award", true, 4, "Award notices of one player at one time."),
    (
        "Hidden award",
        false,
        4,
        "Award notices whose key starts with hidden_.",
    ),
    (
        "Vehicle created",
        false,
        0,
        "A vehicle entity was created. Includes placeholders and mission units.",
    ),
    (
        "Vehicle removed",
        false,
        0,
        "A vehicle entity left the recording. This is not a death.",
    ),
    (
        "Vehicle state",
        false,
        0,
        "Any other recorded state or owner change, such as a first state, ReadyToDie, a change between dead states or a change back to alive.",
    ),
    (
        "Parts",
        false,
        3,
        "Parts of one vehicle reported destroyed or restored at one time.",
    ),
    (
        "Death notice",
        false,
        2,
        "A death notice for a unit. Aircraft can receive several per death.",
    ),
    (
        "Statistics",
        false,
        4,
        "Counters of one player that changed at one time.",
    ),
    (
        "Identity",
        false,
        1,
        "The name or account of a slot was first recorded or changed.",
    ),
    (
        "Other respawn",
        false,
        1,
        "Any other respawn message: for a unit without an owner, a unit that its owner's reference does not name, or a vehicle that is not created yet.",
    ),
];

/// The holder of a player slot from one timeline position on.
struct Holder {
    slot: u16,
    /// `None` when unnamed, or when names are not requested.
    name: Option<String>,
    /// Position of its first entry in the timeline.
    since: usize,
}

#[derive(PartialEq)]
enum Segment {
    Text(String),
    /// Replay text of any writing direction.
    Quote(String),
    /// A player, a vehicle, or a player in a vehicle, as page indices.
    Who(Option<usize>, Option<usize>),
}

struct Source {
    event: usize,
    /// Packets of identical records at the same clock.
    repeats: Vec<u64>,
}

struct Row {
    /// The entry that gives the row its time and category: the first of a
    /// series, otherwise the last.
    event: usize,
    category: &'static str,
    sentence: Vec<Segment>,
    sources: Vec<Source>,
}

pub struct Story<'a> {
    events: &'a [GameplayEvent],
    vehicles: &'a mut Vehicles,
    names: bool,
    /// Position of the entry being told.
    at: usize,
    /// Bindings of a reference by the slot's previous account.
    outdated: BTreeSet<usize>,
    /// Respawn messages of a vehicle that the owner's next reference names, to
    /// the event of that reference.
    named_next: BTreeMap<usize, usize>,
    holders: Vec<Holder>,
    /// Per slot: the current holder and the recorded name.
    current_holder: BTreeMap<u16, (usize, Option<&'a [u8]>)>,
    /// The slots that currently have a recorded name.
    named: HashMap<&'a [u8], BTreeSet<u16>>,
    /// Per slot: the vehicle that the holder's latest reference names.
    references: BTreeMap<u16, Episode>,
    /// Owner claims of the live vehicles.
    claims: BTreeMap<Episode, i32>,
    /// Per slot: the vehicle last established for the holder, live or not.
    last_vehicle: BTreeMap<u16, Episode>,
    states: BTreeMap<Episode, UnitState>,
    rows: Vec<Row>,
}

impl<'a> Story<'a> {
    pub fn new(report: &'a Report, vehicles: &'a mut Vehicles, names: bool) -> Self {
        let events = report.timeline.as_ref().map_or(&[][..], |t| &t.events);
        let mut story = Self {
            events,
            vehicles,
            names,
            at: 0,
            outdated: BTreeSet::new(),
            named_next: named_next(events),
            holders: Vec::new(),
            current_holder: BTreeMap::new(),
            named: HashMap::new(),
            references: BTreeMap::new(),
            claims: BTreeMap::new(),
            last_vehicle: BTreeMap::new(),
            states: BTreeMap::new(),
            rows: Vec::new(),
        };
        story.tell();
        story
    }

    fn tell(&mut self) {
        let (bound, outdated) = pending_references(self.events);
        self.outdated = outdated;
        let deferred: BTreeSet<usize> = bound.values().copied().collect();
        let pairs = hit_pairs(self.events);
        let paired: BTreeSet<usize> = pairs.values().copied().collect();
        let (mut repeats, repeated) = repeats(self.events);
        let first_claims = first_claims(self.events);
        for i in 0..self.events.len() {
            self.at = i;
            let event = &self.events[i];
            for episode in event.kind.episodes() {
                self.vehicles.index(episode);
            }
            if repeated.contains(&i) || paired.contains(&i) {
                continue;
            }
            if deferred.contains(&i) {
                // Its row is the later binding. Until then the slot has no
                // established vehicle.
                if let GameplayKind::Lifecycle {
                    event: EventKind::OwnedUnitObserved { slot, .. },
                    ..
                } = event.kind
                {
                    self.references.remove(&slot.0);
                }
                continue;
            }
            if let Some(&(episode, owner)) = first_claims.get(&i) {
                self.claims.insert(episode, owner);
            }
            let mut sources = vec![i];
            if let Some(&reference) = bound.get(&i) {
                sources.insert(0, reference);
            }
            let client = pairs.get(&i).copied();
            sources.extend(client);
            let (category, sentence) = self.sentence(i, client);
            if self.reported_by_state(i) {
                self.rows.pop();
                sources.insert(0, i - 1);
            }
            if !self.append(i, category, &sentence) {
                self.rows.push(Row {
                    event: i,
                    category,
                    sentence,
                    sources: Vec::new(),
                });
            }
            let row = self.rows.len() - 1;
            for event in sources {
                self.rows[row].sources.push(Source {
                    event,
                    repeats: repeats.remove(&event).unwrap_or_default(),
                });
            }
        }
        for row in 0..self.rows.len() {
            if self.rows[row].sources.len() > 1 {
                self.summarize(row);
            }
        }
    }

    /// Whether the entry belongs to the last row: the same kind of record
    /// about the same subject, shown alike, at the same packet clock.
    fn append(&self, i: usize, category: &str, sentence: &[Segment]) -> bool {
        let Some(row) = self.rows.last().filter(|r| r.category == category) else {
            return false;
        };
        let subject = row.sentence.first();
        if subject != sentence.first() || !matches!(subject, Some(Segment::Who(..))) {
            return false;
        }
        let last = row.sources.last().map_or(row.event, |s| s.event);
        let (a, b) = (&self.events[last], &self.events[i]);
        if a.time_ms().is_none() || a.time_ms() != b.time_ms() {
            return false;
        }
        match (&a.kind, &b.kind) {
            (
                GameplayKind::PartKilled { target: a, .. },
                GameplayKind::PartKilled { target: b, .. },
            )
            | (
                GameplayKind::PartRestored { target: a, .. },
                GameplayKind::PartRestored { target: b, .. },
            ) => a == b,
            (GameplayKind::Award(a), GameplayKind::Award(b)) => a.player == b.player,
            (
                GameplayKind::StatChanged { slot: a, .. },
                GameplayKind::StatChanged { slot: b, .. },
            ) => a == b,
            _ => false,
        }
    }

    /// Whether the entry is a death or revival and the last row is the state
    /// observation that reported it. The two directly follow each other in one
    /// packet.
    fn reported_by_state(&self, i: usize) -> bool {
        let changed = match &self.events[i].kind {
            GameplayKind::Lifecycle {
                event:
                    EventKind::VehicleDied { episode, .. } | EventKind::VehicleRevived { episode, .. },
                ..
            } => *episode,
            _ => return false,
        };
        let last = self.rows.last().filter(|r| r.event + 1 == i);
        last.is_some_and(|r| match &self.events[r.event].kind {
            GameplayKind::Lifecycle {
                event: EventKind::UnitStatusObserved { episode, .. },
                ..
            } => *episode == changed,
            _ => false,
        })
    }

    /// Rewrites the sentence of a row with several entries of one kind.
    fn summarize(&mut self, at: usize) {
        let row = &self.rows[at];
        let kinds = row.sources.iter().map(|s| &self.events[s.event].kind);
        let text = match &self.events[row.event].kind {
            GameplayKind::PartKilled { .. } => {
                format!(": {} parts reported destroyed", row.sources.len())
            }
            GameplayKind::PartRestored { .. } => {
                format!(": {} parts restored", row.sources.len())
            }
            GameplayKind::Award(_) => {
                let keys = kinds.filter_map(|k| match k {
                    GameplayKind::Award(a) => Some(award_key(a.award.as_deref())),
                    _ => None,
                });
                let keys: Vec<_> = keys.collect();
                format!(" received awards {}", keys.join(", "))
            }
            GameplayKind::StatChanged { .. } => {
                let changes: Vec<_> = kinds.filter_map(stat_change).collect();
                format!(": {}", changes.join(", "))
            }
            _ => return,
        };
        let sentence = &mut self.rows[at].sentence;
        sentence.truncate(1);
        sentence.push(Segment::Text(text));
    }

    /// The respawn messages told as spawns, by position in the timeline.
    pub fn spawns(&self) -> BTreeSet<usize> {
        let rows = self.rows.iter().filter(|r| r.category == "Spawn");
        rows.map(|r| r.event).collect()
    }

    fn holder(&mut self, slot: u16) -> usize {
        if let Some(&(holder, _)) = self.current_holder.get(&slot) {
            return holder;
        }
        // Not identified so far.
        self.add_holder(slot, None)
    }

    fn add_holder(&mut self, slot: u16, name: Option<&'a [u8]>) -> usize {
        let shown = name.filter(|n| self.names && !n.is_empty());
        let shown = shown.map(player_name);
        self.holders.push(Holder {
            slot,
            name: shown,
            since: self.at,
        });
        let holder = self.holders.len() - 1;
        let before = self.current_holder.insert(slot, (holder, name));
        if let Some(slots) = before.and_then(|(_, name)| self.named.get_mut(name?)) {
            slots.remove(&slot);
        }
        if let Some(name) = name {
            self.named.entry(name).or_default().insert(slot);
        }
        holder
    }

    /// The vehicle that the slot's latest reference and the vehicle's owner
    /// claim both establish at this position.
    fn current_vehicle(&self, slot: u16) -> Option<Episode> {
        let episode = *self.references.get(&slot)?;
        let owner = *self.claims.get(&episode)?;
        (owner == i32::from(slot)).then_some(episode)
    }

    fn vehicle(&mut self, episode: Episode) -> Segment {
        let vehicle = self.vehicles.index(episode);
        Segment::Who(None, Some(vehicle))
    }

    /// The vehicle with the player its owner claim names.
    fn owned(&mut self, episode: Episode, owner: Option<i32>) -> Segment {
        let slot = owner.and_then(|o| u16::try_from(o).ok());
        let holder = slot.map(|s| self.holder(s));
        Segment::Who(holder, Some(self.vehicles.index(episode)))
    }

    /// The player with the vehicle established at this position.
    fn player(&mut self, slot: u16) -> Segment {
        let vehicle = self.current_vehicle(slot);
        let vehicle = vehicle.map(|e| self.vehicles.index(e));
        Segment::Who(Some(self.holder(slot)), vehicle)
    }

    fn player_only(&mut self, slot: u16) -> Segment {
        Segment::Who(Some(self.holder(slot)), None)
    }

    fn unit(&mut self, target: &Option<UnitTarget>) -> Segment {
        match target {
            Some(t) => match t.resolved {
                Ok(episode) => self.owned(episode, t.owner_slot),
                Err(gap) => text(match gap {
                    TargetGap::NoUnit => "no vehicle",
                    TargetGap::Ambiguous => "an ambiguous vehicle",
                    _ => "an unknown vehicle",
                }),
            },
            None => text("an unknown vehicle"),
        }
    }

    fn entity(&mut self, target: &EntityTarget) -> Segment {
        match target.resolved {
            Ok(episode) => self.owned(episode, target.owner_slot),
            Err(_) => text("an unknown vehicle"),
        }
    }

    /// The credited player in the recorded offender vehicle, if its owner claim
    /// agrees. Otherwise the player alone, and what the message records about
    /// the offender. The player's current vehicle can be a later one.
    fn credited(
        &mut self,
        player: Option<i32>,
        offender: &Option<UnitTarget>,
        name: &Option<Box<[u8]>>,
    ) -> (Option<Segment>, Vec<Segment>) {
        let slot = player.and_then(|p| u16::try_from(p).ok());
        let vehicle = offender.and_then(|o| Some((o.episode()?, o.owner_slot)));
        if let Some((episode, owner)) = vehicle {
            let offender = self.owned(episode, owner);
            if slot.is_some_and(|s| owner == Some(i32::from(s))) {
                return (Some(offender), Vec::new());
            }
            let player = slot.map(|s| self.player_only(s));
            return (player, vec![text(", recorded offender "), offender]);
        }
        let name = named(name).map(|n| text(format!(", recorded offender vehicle {n}")));
        let player = slot.map(|s| self.player_only(s));
        (player, name.into_iter().collect())
    }

    /// The category and sentence of an entry. Applies what it establishes.
    fn sentence(&mut self, i: usize, client: Option<usize>) -> (&'static str, Vec<Segment>) {
        let events = self.events;
        let event = &events[i];
        match &event.kind {
            GameplayKind::Lifecycle {
                event: life,
                owner_slot,
            } => self.lifecycle(*life, *owner_slot),
            GameplayKind::UnitRespawned(r) => {
                let target = r.target;
                let vehicle = self.entity(&target);
                let player = target.owner_slot.and_then(|o| u16::try_from(o).ok());
                if let Some(player) = player
                    && let Some(episode) = target.episode()
                    && (self.current_vehicle(player) == Some(episode)
                        || self.named_next.contains_key(&i))
                {
                    let who = self.player_only(player);
                    let vehicle = self.vehicle(episode);
                    return ("Spawn", vec![who, text(" spawned in "), vehicle]);
                }
                let what = text(" respawned, not established as a player's current vehicle");
                ("Other respawn", vec![vehicle, what])
            }
            GameplayKind::Kill(k) => ("Kill", self.kill(k)),
            GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => {
                let what = match event.kind {
                    GameplayKind::SevereDamage(_) => "Severe damage notice: ",
                    _ => "Critical damage notice: ",
                };
                let (player, other) =
                    self.credited(d.offender_player, &d.offender, &d.offender_vehicle);
                let mut s = vec![text(what)];
                s.push(player.unwrap_or_else(|| text("no credited player")));
                s.push(text(" against "));
                s.push(self.unit(&d.victim));
                s.extend(other);
                ("Damage notice", s)
            }
            GameplayKind::Hit(h) => {
                let client = client.and_then(|c| match &events[c].kind {
                    GameplayKind::ClientHit(c) => Some(c),
                    _ => None,
                });
                ("Hit", self.hit(h, client))
            }
            GameplayKind::ClientHit(c) => {
                let s = vec![
                    self.entity(&c.recipient),
                    text(" was hit"),
                    text(exact(c).unwrap_or_else(|| ", no damage detail".to_owned())),
                ];
                ("Hit", s)
            }
            GameplayKind::DamageChanged(d) => {
                let mut what = Vec::new();
                for (count, verb) in [
                    (d.lowered, "lowered"),
                    (d.raised, "raised"),
                    (d.zeroed, "to zero"),
                ] {
                    if count > 0 {
                        what.push(format!("{count} {verb}"));
                    }
                }
                let what = if what.is_empty() {
                    ": part states changed, no change in HP grade".to_owned()
                } else {
                    format!(": HP grades of {} parts, {}", d.part_count, what.join(", "))
                };
                ("Damage change", vec![self.entity(&d.target), text(what)])
            }
            GameplayKind::PartKilled { target, .. } => (
                "Parts",
                vec![self.entity(target), text(": 1 part reported destroyed")],
            ),
            GameplayKind::PartRestored { target, .. } => (
                "Parts",
                vec![self.entity(target), text(": 1 part restored")],
            ),
            GameplayKind::UnitDead { target } => (
                "Death notice",
                vec![text("Death notice for "), self.entity(target)],
            ),
            GameplayKind::Award(a) => {
                let key = a.award.as_deref();
                let hidden = key.is_some_and(|k| k.starts_with(b"hidden_"));
                let player = match a.player.and_then(|p| u16::try_from(p).ok()) {
                    Some(slot) => self.player(slot),
                    None => text("An unknown player"),
                };
                let what = text(format!(" received award {}", award_key(key)));
                let category = if hidden { "Hidden award" } else { "Award" };
                (category, vec![player, what])
            }
            GameplayKind::StatChanged { slot, .. } => {
                let what = stat_change(&event.kind).unwrap_or_default();
                let s = vec![self.player(slot.0), text(format!(": {what}"))];
                ("Statistics", s)
            }
            GameplayKind::Chat(c) => {
                let sender = self.sender(&c.sender);
                let sender = match sender {
                    Some(slot) => self.player(slot),
                    None if c.sender.is_empty() => text("A sender without a name"),
                    None if self.names => Segment::Quote(player_name(&c.sender)),
                    None => text("An unmatched sender"),
                };
                if !self.names {
                    return ("Chat", vec![sender, text(" sent a chat message")]);
                }
                let said = Segment::Quote(readable(&c.text));
                let s = vec![sender, text(": \u{201c}"), said, text("\u{201d}")];
                ("Chat", s)
            }
            GameplayKind::PlayerIdentified {
                slot,
                name,
                replaced,
            } => {
                if *replaced {
                    // They belong to the previous account.
                    self.references.remove(&slot.0);
                    self.last_vehicle.remove(&slot.0);
                }
                let holder = self.add_holder(slot.0, Some(name));
                let verb = if *replaced { "is now held by" } else { "is" };
                let what = text(format!("Slot {} {verb} ", slot.0));
                ("Identity", vec![what, Segment::Who(Some(holder), None)])
            }
            GameplayKind::BotFlag { slot, is_bot } => {
                let what = match is_bot {
                    true => " is marked as a bot by the game",
                    false => " is not marked as a bot by the game",
                };
                ("Identity", vec![self.player_only(slot.0), text(what)])
            }
            _ => ("Vehicle state", vec![text("Another kind of entry")]),
        }
    }

    fn lifecycle(&mut self, life: EventKind, owner: Option<i32>) -> (&'static str, Vec<Segment>) {
        match life {
            EventKind::VehicleIdentified(e) => {
                self.claims.extend(owner.map(|o| (e, o)));
                let slot = owner.and_then(|o| u16::try_from(o).ok());
                // The vehicle was referenced before anything identified it.
                if let Some(slot) = slot.filter(|s| self.last_vehicle.get(s) != Some(&e))
                    && let Some(s) = self.established(slot, e)
                {
                    return ("Vehicle change", s);
                }
                let s = vec![text("Vehicle created: "), self.owned(e, owner)];
                ("Vehicle created", s)
            }
            EventKind::VehicleRemoved { episode, state } => {
                self.claims.remove(&episode);
                self.states.remove(&episode);
                let last = text(match state {
                    RemovalState::Alive => ", last state alive",
                    RemovalState::Dead => ", last state dead",
                    RemovalState::NoState => ", no state recorded",
                });
                let s = vec![text("Vehicle removed: "), self.owned(episode, owner), last];
                ("Vehicle removed", s)
            }
            EventKind::VehicleDied { episode, state } => {
                let s = vec![
                    self.owned(episode, owner),
                    text(format!(" was destroyed, state {state:?}")),
                ];
                ("Destroyed", s)
            }
            EventKind::VehicleRevived { episode, state } => {
                let s = vec![
                    self.owned(episode, owner),
                    text(format!(" changed from destroyed to state {state:?}")),
                ];
                ("Vehicle state", s)
            }
            EventKind::UnitStatusObserved { episode, state } => {
                let before = self.states.insert(episode, state);
                let who = self.owned(episode, owner);
                match before {
                    None if state.is_dead() => {
                        let what = format!(" was first observed destroyed, state {state:?}");
                        ("Destroyed", vec![who, text(what)])
                    }
                    None => (
                        "Vehicle state",
                        vec![who, text(format!(" has state {state:?}"))],
                    ),
                    Some(before) => {
                        let what = format!(" changed state from {before:?} to {state:?}");
                        ("Vehicle state", vec![who, text(what)])
                    }
                }
            }
            EventKind::OwnedUnitObserved { slot, entity, .. } if entity.0 == 0 => {
                self.references.remove(&slot.0);
                let s = vec![self.player_only(slot.0), text(" has no current vehicle")];
                ("Vehicle change", s)
            }
            EventKind::OwnedUnitObserved {
                slot,
                episode: None,
                ..
            } => {
                self.references.remove(&slot.0);
                let what = text(" refers to a vehicle that is not live at this point");
                ("Vehicle change", vec![self.player_only(slot.0), what])
            }
            EventKind::OwnedUnitBound { slot, episode } if self.outdated.contains(&self.at) => {
                let what = format!(
                    "A reference by the previous holder of slot {} names ",
                    slot.0
                );
                ("Vehicle change", vec![text(what), self.vehicle(episode)])
            }
            EventKind::OwnedUnitObserved {
                slot,
                episode: Some(episode),
                ..
            }
            | EventKind::OwnedUnitBound { slot, episode } => {
                self.references.insert(slot.0, episode);
                let sentence = self.established(slot.0, episode).unwrap_or_else(|| {
                    let owner = self.claims.get(&episode).copied();
                    let what = text(" refers to a vehicle without a matching owner claim: ");
                    vec![self.player_only(slot.0), what, self.owned(episode, owner)]
                });
                ("Vehicle change", sentence)
            }
            EventKind::OwnerClaimChanged { episode, .. } => {
                let before = match owner {
                    Some(owner) => self.claims.insert(episode, owner),
                    None => self.claims.remove(&episode),
                };
                let slot = owner.and_then(|o| u16::try_from(o).ok());
                let gained = slot.filter(|_| before != owner);
                if let Some(s) = gained.and_then(|slot| self.established(slot, episode)) {
                    return ("Vehicle change", s);
                }
                let vehicle = self.vehicle(episode);
                let owner = match slot {
                    Some(slot) => self.player_only(slot),
                    None => text("no player"),
                };
                let s = vec![text("Owner claim of "), vehicle, text(" names "), owner];
                ("Vehicle state", s)
            }
            _ => ("Vehicle state", vec![text(format!("{life:?}"))]),
        }
    }

    /// The sentence for a vehicle that becomes the player's current one.
    fn established(&mut self, slot: u16, episode: Episode) -> Option<Vec<Segment>> {
        if self.current_vehicle(slot) != Some(episode) {
            return None;
        }
        let previous = self.last_vehicle.insert(slot, episode);
        let who = self.player_only(slot);
        let vehicle = self.vehicle(episode);
        Some(match previous.filter(|&p| p != episode) {
            Some(previous) => {
                let previous = self.vehicle(previous);
                vec![
                    who,
                    text(" changed vehicle from "),
                    previous,
                    text(" to "),
                    vehicle,
                ]
            }
            None => vec![who, text(" has vehicle "), vehicle],
        })
    }

    fn kill(&mut self, k: &Kill) -> Vec<Segment> {
        let (player, other) = self.credited(k.offender_player, &k.offender, &k.offender_vehicle);
        let no_unit = k
            .victim
            .is_some_and(|v| v.resolved == Err(TargetGap::NoUnit));
        let hint = k.victim_player_hint.and_then(|h| u16::try_from(h).ok());
        let mut victim = match (no_unit, hint) {
            (true, _) => match named(&k.victim_name) {
                Some(name) => vec![text(format!("projectile {name}"))],
                None => vec![text("no vehicle")],
            },
            (false, _) => vec![self.unit(&k.victim)],
        };
        let unresolved = k.victim.is_none_or(|v| v.resolved.is_err());
        if let Some(hint) = hint.filter(|_| unresolved) {
            victim.extend([text(", victim slot hint "), self.player_only(hint)]);
        }
        let mut s = match player {
            Some(player) => vec![player, text(" received kill credit for ")],
            None => vec![text("Kill without a credited player: ")],
        };
        s.append(&mut victim);
        s.extend(other);
        if let Some(name) = named(&k.projectile_name) {
            s.push(text(format!(", {name}")));
        }
        s
    }

    fn hit(&mut self, h: &Hit, client: Option<&ClientHit>) -> Vec<Segment> {
        let victim = self.entity(&h.victim);
        let offender = h.offender.and_then(|o| Some((o.episode()?, o.owner_slot)));
        let mut s = match offender {
            Some((episode, owner)) => vec![self.owned(episode, owner), text(" hit "), victim],
            None => vec![victim, text(" was hit by an unknown vehicle")],
        };
        let source = h.spawner.and_then(|o| Some((o.episode()?, o.owner_slot)));
        if let Some((episode, owner)) = source
            && offender.map(|o| o.0) != Some(episode)
        {
            s.extend([text(", fired by "), self.owned(episode, owner)]);
        }
        let damage = client.and_then(exact).or_else(|| {
            h.detail
                .map(|d| damage("HP grades", d.part_count, d.parts_reduced, d.parts_zeroed))
        });
        s.push(text(
            damage.unwrap_or_else(|| ", no damage detail".to_owned()),
        ));
        s
    }

    /// The only slot whose recorded name equals the chat sender.
    fn sender(&self, sender: &[u8]) -> Option<u16> {
        let slots = self.named.get(sender).filter(|_| !sender.is_empty())?;
        slots.first().copied().filter(|_| slots.len() == 1)
    }

    /// The number of holders whose first entry is at or before each time, then
    /// at the end. The last of them for a slot holds it at that time. The clock
    /// must not go backwards if times are given.
    pub fn holders_at(&self, times_ms: &[u32]) -> Vec<usize> {
        let mut clock = 0;
        let clocks: Vec<u32> = self
            .events
            .iter()
            .map(|e| {
                // An entry without a clock follows the one before it.
                clock = e.time_ms().unwrap_or(clock);
                clock
            })
            .collect();
        let ends = times_ms
            .iter()
            .map(|&t| clocks.partition_point(|&c| c <= t));
        ends.chain([self.events.len()])
            .map(|end| self.holders.partition_point(|h| h.since < end))
            .collect()
    }

    /// `"holders"` holds `[slot, name]`, `"rows"` holds
    /// `[ms, category, reconstructed, sentence, slots, vehicles, sources]`.
    /// A sentence part is a string, `[replay text]` or `[player, vehicle]`. A source is
    /// `[kind, ms, packet, part, index in part, reconstructed, repeats, fields]`
    /// and a field `[label, value, unresolved]`.
    pub fn write(&self, out: &mut impl std::io::Write) -> std::io::Result<()> {
        let categories = CATEGORIES.map(|(name, on, group, about)| {
            format!("[{},{},{group},{}]", Text(name), u8::from(on), Text(about))
        });
        write!(out, ",\"categories\":{}", list(categories))?;
        write!(out, ",\"holders\":")?;
        write_list(out, &self.holders, |out, h| {
            write!(out, "[{},{}]", h.slot, Num(h.name.as_ref().map(Text)))
        })?;
        write!(out, ",\"rows\":")?;
        write_list(out, &self.rows, |out, row| {
            let event = &self.events[row.event];
            let category = CATEGORIES.iter().position(|c| c.0 == row.category);
            let mut slots = BTreeSet::new();
            let mut vehicles = BTreeSet::new();
            for source in &row.sources {
                let kind = &self.events[source.event].kind;
                slots.extend(kind.player_slots().map(|s| s.0));
                vehicles.extend(kind.episodes().filter_map(|e| self.vehicles.get(e)));
            }
            write!(
                out,
                "[{},{},{},",
                Num(event.time_ms()),
                category.unwrap_or_default(),
                u8::from(event.provenance == Provenance::Reconstructed),
            )?;
            write_list(out, &row.sentence, |out, segment| match segment {
                Segment::Text(text) => write!(out, "{}", Text(text)),
                Segment::Quote(text) => write!(out, "[{}]", Text(text)),
                Segment::Who(holder, vehicle) => {
                    slots.extend(holder.map(|h| self.holders[h].slot));
                    vehicles.extend(*vehicle);
                    write!(out, "[{},{}]", Num(*holder), Num(*vehicle))
                }
            })?;
            write!(out, ",{},{},", list(slots), list(vehicles))?;
            write_list(out, &row.sources, |out, s| self.write_source(out, s, row))?;
            write!(out, "]")
        })
    }

    fn write_source(
        &self,
        out: &mut impl std::io::Write,
        source: &Source,
        row: &Row,
    ) -> std::io::Result<()> {
        // Relevant to chat, whose sentence starts with the sender.
        let matched = matches!(row.sentence.first(), Some(Segment::Who(..)));
        let event = &self.events[source.event];
        let at = event.at;
        let mut fields = self.fields(&event.kind, matched);
        if let Some(&reference) = self.named_next.get(&source.event) {
            let packet = self.events[reference].at.stream_packet_index;
            let what = format!("named by the owner's next reference, packet {packet}");
            fields.push(("Player's vehicle", what, false));
        }
        write!(
            out,
            "[{},{},{},{},{},{},{},",
            Text(kind_name(&event.kind)),
            Num(event.time_ms()),
            at.stream_packet_index,
            at.part_number,
            at.packet_index_in_part,
            u8::from(event.provenance == Provenance::Reconstructed),
            list(&source.repeats),
        )?;
        write_list(out, fields, |out, (label, value, gap)| {
            write!(out, "[{},{},{}]", Text(label), Text(value), u8::from(gap))
        })?;
        write!(out, "]")
    }

    /// The decoded values of an entry. `matched` tells whether a chat sender
    /// was found.
    fn fields(&self, kind: &GameplayKind, matched: bool) -> Vec<(&'static str, String, bool)> {
        let value = |label, value: String| (label, value, false);
        let number = |label, v: Option<i32>| (label, or_unavailable(v), v.is_none());
        let key = |label, v: &Option<Box<[u8]>>| match v.as_deref() {
            Some([]) => (label, "empty".to_owned(), false),
            v => (label, or_unavailable(v.map(bytes)), v.is_none()),
        };
        match kind {
            GameplayKind::Lifecycle { event, owner_slot } => {
                let mut fields = Vec::new();
                match *event {
                    EventKind::OwnedUnitObserved {
                        slot,
                        entity,
                        episode,
                    } => {
                        fields.push(value("Slot", slot.0.to_string()));
                        let id = format!("{}:{}", entity.index(), entity.generation());
                        fields.push(match episode {
                            Some(e) => value("Referenced vehicle", e.to_string()),
                            None if entity.0 == 0 => value("Referenced vehicle", "none".into()),
                            None => ("Referenced entity", format!("{id}, not live"), true),
                        });
                    }
                    EventKind::OwnedUnitBound { slot, episode } => {
                        fields.push(value("Slot", slot.0.to_string()));
                        fields.push(value("Referenced vehicle", episode.to_string()));
                    }
                    EventKind::UnitStatusObserved { episode, state }
                    | EventKind::VehicleDied { episode, state }
                    | EventKind::VehicleRevived { episode, state } => {
                        fields.push(value("Vehicle", episode.to_string()));
                        fields.push(value("State", format!("{state:?} ({})", state.wire())));
                    }
                    EventKind::VehicleRemoved { episode, state } => {
                        fields.push(value("Vehicle", episode.to_string()));
                        fields.push(value("Last state", format!("{state:?}")));
                    }
                    EventKind::OwnerClaimChanged {
                        episode, current, ..
                    } => {
                        fields.push(value("Vehicle", episode.to_string()));
                        let flag = or_unavailable(current);
                        fields.push(("Owner's current vehicle", flag, current.is_none()));
                    }
                    _ => {
                        let episode = event.episode().map(|e| e.to_string());
                        fields.push(value("Vehicle", or_unavailable(episode)));
                    }
                }
                if event.episode().is_some() {
                    fields.push(number("Owner claim", *owner_slot));
                }
                fields
            }
            GameplayKind::Kill(k) => vec![
                number("Credited slot", k.offender_player),
                unit_field("Offender", &k.offender),
                key("Offender vehicle name", &k.offender_vehicle),
                unit_field("Victim", &k.victim),
                number("Victim slot hint", k.victim_player_hint),
                key("Victim name key", &k.victim_name),
                key("Projectile", &k.projectile_name),
                number("Projectile kind (raw)", k.projectile_kind.map(i32::from)),
                number("Death reason (raw)", k.death_reason),
            ],
            GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => vec![
                number("Credited slot", d.offender_player),
                unit_field("Offender", &d.offender),
                key("Offender vehicle name", &d.offender_vehicle),
                unit_field("Victim", &d.victim),
                value("HP", "not part of this notice".to_owned()),
            ],
            GameplayKind::Hit(h) => {
                let mut fields = vec![
                    entity_field("Victim", &h.victim),
                    unit_field("Offender", &h.offender),
                    unit_field("Firing source", &h.spawner),
                ];
                match h.detail {
                    Some(d) => fields.extend([
                        value("Projectile uid", d.projectile_uid.to_string()),
                        value("Mission time", format!("{:.3} s", d.mission_seconds)),
                        value(
                            "Parts",
                            counts(d.part_count, d.parts_reduced, d.parts_zeroed),
                        ),
                        parts_field("HP before, HP grade after", &h.parts, d.parts_reduced),
                    ]),
                    None => fields.push(("Hit context", "not decodable".to_owned(), true)),
                }
                fields
            }
            GameplayKind::ClientHit(c) => {
                let mut fields = vec![entity_field("Recipient", &c.recipient)];
                match c.detail {
                    Some(d) => fields.extend([
                        value("Recording client is", format!("{:?}", d.role)),
                        value("Projectile uid", d.projectile_uid.to_string()),
                        value("Mission time", format!("{:.3} s", d.mission_seconds)),
                        value(
                            "Parts",
                            counts(d.part_count, d.parts_reduced, d.parts_zeroed),
                        ),
                        parts_field("Exact HP before and after", &c.parts, d.parts_reduced),
                    ]),
                    None => fields.push(("Hit context", "not decodable".to_owned(), true)),
                }
                fields
            }
            GameplayKind::PartKilled {
                target,
                part_id,
                global_part_id,
            } => vec![
                entity_field("Vehicle", target),
                value("Part", format!("{part_id} (global {global_part_id})")),
            ],
            GameplayKind::PartRestored {
                target,
                part_id,
                global_part_id,
                target_relative_hp,
            } => vec![
                entity_field("Vehicle", target),
                value("Part", format!("{part_id} (global {global_part_id})")),
                value("Target relative HP", target_relative_hp.to_string()),
            ],
            GameplayKind::UnitRespawned(r) => vec![
                entity_field("Vehicle", &r.target),
                (
                    "Position (x, y, z)",
                    or_unavailable(
                        r.position
                            .map(|p| format!("{:.1}, {:.1}, {:.1}", p[0], p[1], p[2])),
                    ),
                    r.position.is_none(),
                ),
                ("In air", or_unavailable(r.in_air), r.in_air.is_none()),
                number("Spawn base", r.spawn_base),
                number("Spawn area", r.spawn_area),
            ],
            GameplayKind::UnitDead { target } => vec![entity_field("Vehicle", target)],
            GameplayKind::DamageChanged(d) => vec![
                entity_field("Vehicle", &d.target),
                value("Unit version", d.unit_version.to_string()),
                value(
                    "Parts",
                    format!(
                        "{}, {} lowered, {} raised, {} to zero, {} left zero, {} state codes changed",
                        d.part_count, d.lowered, d.raised, d.zeroed, d.left_zero, d.state_changed
                    ),
                ),
                parts_field("HP grade before and after", &d.parts, d.lowered + d.raised),
            ],
            GameplayKind::StatChanged {
                slot,
                stat,
                before,
                after,
            } => vec![
                value("Slot", slot.0.to_string()),
                value("Statistic", format!("{stat:?} {before} to {after}")),
            ],
            GameplayKind::Award(a) => vec![
                number("Slot", a.player),
                key("Award key", &a.award),
                number("Stage (raw)", a.stage),
                number("wp (raw)", a.wp),
                number("exp (raw)", a.exp),
            ],
            GameplayKind::Chat(c) => {
                let sender = self.names.then(|| value("Sender", player_name(&c.sender)));
                let mut fields = vec![match matched {
                    true => value("Player", "matched by the recorded name".to_owned()),
                    false => (
                        "Player",
                        "no single player with the sender's name".to_owned(),
                        true,
                    ),
                }];
                fields.extend(sender);
                fields.push(value("Code (raw)", c.code.to_string()));
                fields
            }
            GameplayKind::PlayerIdentified { slot, replaced, .. } => vec![
                value("Slot", slot.0.to_string()),
                value("Another account before", replaced.to_string()),
            ],
            GameplayKind::BotFlag { slot, is_bot } => vec![
                value("Slot", slot.0.to_string()),
                value("Bot flag", is_bot.to_string()),
            ],
            _ => Vec::new(),
        }
    }
}

fn text(value: impl Into<String>) -> Segment {
    Segment::Text(value.into())
}

/// A recorded name key, unless it is absent or empty.
fn named(key: &Option<Box<[u8]>>) -> Option<String> {
    let key = key.as_deref().filter(|k| !k.is_empty());
    key.map(bytes)
}

/// The packets of the identical records of each entry, and the entries that
/// are such repeats.
fn repeats(events: &[GameplayEvent]) -> (HashMap<usize, Vec<u64>>, BTreeSet<usize>) {
    let mut first = HashMap::new();
    let mut repeats = HashMap::<usize, Vec<u64>>::new();
    let mut repeated = BTreeSet::new();
    for (i, event) in events.iter().enumerate() {
        let packet = event.at.stream_packet_index;
        if let Some(&original) = event.repeat_of.and_then(|p| first.get(&p)) {
            repeats.entry(original).or_default().push(packet);
            repeated.insert(i);
        } else if event.provenance == Provenance::Observed {
            // At most one message of a packet can have repeats.
            first.insert(packet, i);
        }
    }
    (repeats, repeated)
}

/// The owner claim a vehicle is created with, by the reference that its
/// creation binds. The identification follows in the same packet.
fn first_claims(events: &[GameplayEvent]) -> BTreeMap<usize, (Episode, i32)> {
    let mut identified = BTreeMap::new();
    for event in events {
        if let GameplayKind::Lifecycle {
            event: EventKind::VehicleIdentified(episode),
            owner_slot: Some(owner),
        } = event.kind
        {
            identified.insert((event.at.stream_packet_index, episode), owner);
        }
    }
    let bound = events.iter().enumerate().filter_map(|(i, event)| {
        let GameplayKind::Lifecycle {
            event: EventKind::OwnedUnitBound { episode, .. },
            ..
        } = event.kind
        else {
            return None;
        };
        let owner = identified.get(&(event.at.stream_packet_index, episode))?;
        Some((i, (episode, *owner)))
    });
    bound.collect()
}

/// The respawn messages of a vehicle that the owner's next reference names, to
/// that reference. A reference of another account does not count.
fn named_next(events: &[GameplayEvent]) -> BTreeMap<usize, usize> {
    let mut next = BTreeMap::new();
    let mut named = BTreeMap::new();
    for (i, event) in events.iter().enumerate().rev() {
        match &event.kind {
            GameplayKind::Lifecycle {
                event: EventKind::OwnedUnitObserved { slot, episode, .. },
                ..
            } => {
                next.insert(slot.0, (i, *episode));
            }
            GameplayKind::Lifecycle {
                event: EventKind::OwnedUnitBound { slot, episode },
                ..
            } => {
                next.insert(slot.0, (i, Some(*episode)));
            }
            GameplayKind::PlayerIdentified {
                slot,
                replaced: true,
                ..
            } => {
                next.remove(&slot.0);
            }
            GameplayKind::UnitRespawned(r) => {
                let owner = r.target.owner_slot.and_then(|o| u16::try_from(o).ok());
                let reference = owner.and_then(|o| next.get(&o));
                if let Some(&(reference, Some(episode))) = reference
                    && r.target.episode() == Some(episode)
                {
                    named.insert(i, reference);
                }
            }
            _ => {}
        }
    }
    named
}

/// The binding event of a reference that preceded its vehicle, to the event of
/// that reference. Bindings after another account took the slot are returned
/// apart.
fn pending_references(events: &[GameplayEvent]) -> (BTreeMap<usize, usize>, BTreeSet<usize>) {
    let (mut open, mut outdated) = (BTreeMap::new(), BTreeSet::new());
    let (mut bound, mut bound_outdated) = (BTreeMap::new(), BTreeSet::new());
    for (i, event) in events.iter().enumerate() {
        let event = match event.kind {
            GameplayKind::Lifecycle { event, .. } => event,
            GameplayKind::PlayerIdentified {
                slot,
                replaced: true,
                ..
            } => {
                if open.remove(&slot).is_some() {
                    outdated.insert(slot);
                }
                continue;
            }
            _ => continue,
        };
        if let EventKind::OwnedUnitObserved { slot, .. } = event {
            outdated.remove(&slot);
        }
        match event {
            EventKind::OwnedUnitObserved {
                slot,
                episode: None,
                ..
            } => {
                open.insert(slot, i);
            }
            EventKind::OwnedUnitObserved { slot, .. } => {
                open.remove(&slot);
            }
            EventKind::OwnedUnitBound { slot, .. } => {
                if let Some(reference) = open.remove(&slot) {
                    bound.insert(i, reference);
                } else if outdated.remove(&slot) {
                    bound_outdated.insert(i);
                }
            }
            _ => {}
        }
    }
    (bound, bound_outdated)
}

/// Recipient, projectile uid, mission time and packet clock of a hit context.
/// A client hit is the client's copy of the hit context with the same key.
type HitKey = (u32, u32, u32, Option<u32>);

/// Each hit and its client copy. Several hits or copies with one key cannot be
/// told apart and stay unpaired.
fn hit_pairs(events: &[GameplayEvent]) -> BTreeMap<usize, usize> {
    let mut found = HashMap::<HitKey, [Vec<usize>; 2]>::new();
    for (i, event) in events.iter().enumerate() {
        let (side, entity, uid, seconds) = match &event.kind {
            _ if event.repeat_of.is_some() => continue,
            GameplayKind::Hit(Hit {
                victim,
                detail: Some(d),
                ..
            }) => (0, victim.entity, d.projectile_uid, d.mission_seconds),
            GameplayKind::ClientHit(ClientHit {
                recipient,
                detail: Some(d),
                ..
            }) => (1, recipient.entity, d.projectile_uid, d.mission_seconds),
            _ => continue,
        };
        let key = (entity.0, uid, seconds.to_bits(), event.time_ms());
        found.entry(key).or_default()[side].push(i);
    }
    let pairs = found.into_values().filter_map(|[hits, copies]| {
        let ([hit], [copy]) = (&hits[..], &copies[..]) else {
            return None;
        };
        Some((*hit, *copy))
    });
    pairs.collect()
}

fn exact(hit: &ClientHit) -> Option<String> {
    let d = hit.detail?;
    Some(damage(
        "exact HP",
        d.part_count,
        d.parts_reduced,
        d.parts_zeroed,
    ))
}

fn damage(precision: &str, parts: u16, reduced: u16, zeroed: u16) -> String {
    if reduced == 0 {
        return format!(", {precision}: no part lowered");
    }
    format!(", {precision}: {}", counts(parts, reduced, zeroed))
}

fn counts(parts: u16, reduced: u16, zeroed: u16) -> String {
    let zeroed = match zeroed {
        0 => String::new(),
        n => format!(", {n} to zero"),
    };
    format!("{reduced} of {parts} parts lowered{zeroed}")
}

fn award_key(key: Option<&[u8]>) -> String {
    key.map_or("unavailable".to_owned(), bytes)
}

fn stat_change(kind: &GameplayKind) -> Option<String> {
    match kind {
        GameplayKind::StatChanged {
            stat,
            before,
            after,
            ..
        } => Some(format!("{stat:?} {before} to {after}")),
        _ => None,
    }
}

fn unit_field(label: &'static str, target: &Option<UnitTarget>) -> (&'static str, String, bool) {
    let Some(t) = target else {
        return (label, "unavailable".to_owned(), true);
    };
    let raw = t.raw;
    match t.resolved {
        Ok(episode) => {
            let owner = or_unavailable(t.owner_slot);
            let value = format!("{episode}, raw {raw:#06x}, owner claim {owner}");
            (label, value, false)
        }
        Err(gap) => (label, format!("{gap:?}, raw {raw:#06x}"), true),
    }
}

fn entity_field(label: &'static str, t: &EntityTarget) -> (&'static str, String, bool) {
    match t.resolved {
        Ok(episode) => {
            let owner = or_unavailable(t.owner_slot);
            (label, format!("{episode}, owner claim {owner}"), false)
        }
        Err(gap) => {
            let id = t.entity;
            let value = format!("{}:{}, {gap:?}", id.index(), id.generation());
            (label, value, true)
        }
    }
}

fn parts_field(
    label: &'static str,
    parts: &[PartChange],
    counted: u16,
) -> (&'static str, String, bool) {
    if parts.len() != usize::from(counted) {
        return (label, "omitted beyond the report limit".to_owned(), true);
    }
    let mut value = String::new();
    for p in parts {
        let end = if value.is_empty() { "" } else { "; " };
        let _ = write!(
            value,
            "{end}part {}: {} to {}",
            p.part,
            hp(p.before),
            hp(p.after)
        );
    }
    if value.is_empty() {
        value.push_str("none");
    }
    (label, value, false)
}

/// Relative HP. A grade is shown with the range it stands for.
fn hp(value: PartHp) -> String {
    let percent = |hp: u16| f64::from(hp) * 100.0 / f64::from(u16::MAX);
    match value {
        PartHp::Exact(hp) => format!("{:.2} % ({hp})", percent(hp)),
        PartHp::Graded(grade) => {
            let range = grade.hp_range();
            let (low, high) = (percent(*range.start()), percent(*range.end()));
            format!("grade {} ({low:.1} to {high:.1} %)", grade.get())
        }
    }
}

pub fn kind_name(kind: &GameplayKind) -> &'static str {
    match kind {
        GameplayKind::Lifecycle { event, .. } => match event {
            EventKind::VehicleIdentified(_) => "Vehicle identified",
            EventKind::VehicleDied { .. } => "Vehicle died",
            EventKind::VehicleRevived { .. } => "Vehicle revived",
            EventKind::VehicleRemoved { .. } => "Vehicle removed",
            EventKind::OwnedUnitObserved { .. } => "Player reference",
            EventKind::OwnedUnitBound { .. } => "Reference bound",
            EventKind::OwnerClaimChanged { .. } => "Owner claim changed",
            _ => "State observed",
        },
        GameplayKind::Kill(_) => "Kill",
        GameplayKind::SevereDamage(_) => "Severe damage",
        GameplayKind::CriticalDamage(_) => "Critical damage",
        GameplayKind::Hit(_) => "Hit",
        GameplayKind::ClientHit(_) => "Client hit",
        GameplayKind::DamageChanged(_) => "Damage changed",
        GameplayKind::PartKilled { .. } => "Part killed",
        GameplayKind::PartRestored { .. } => "Part restored",
        GameplayKind::UnitDead { .. } => "Unit dead notice",
        GameplayKind::UnitRespawned(_) => "Unit respawned",
        GameplayKind::Award(_) => "Award",
        GameplayKind::StatChanged { .. } => "Statistic changed",
        GameplayKind::Chat(_) => "Chat",
        GameplayKind::PlayerIdentified { .. } => "Player identified",
        GameplayKind::BotFlag { .. } => "Bot flag",
        _ => "Other",
    }
}
