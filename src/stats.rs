//! Player statistics, their latest reflected values per session-local slot,
//! and the recording's final results.

use std::collections::{BTreeMap, HashMap};

use wrpl::blk::Value;
use wrpl::recording::{PacketProvenance, PartSource, Recording};
use wrpl::reflection::PlayerStat;
use wrpl::results;

use crate::timeline::{Timeline, TimelineIssue};
use crate::{Observation, PlayerSlot, RecordingError, Report};

/// Limit on [`FinalResults::rows`]. A session has at most 2,047 player slots.
pub const MAX_RESULT_ROWS: usize = 4096;

/// Category-14 player statistics with an established native key. The four
/// unnamed words of the statistic snapshot are not tracked. Counters can
/// overlap. Kill classes are not a disjoint partition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Stat {
    /// Variable 38 round score.
    Score,
    Kills,
    TeamKills,
    Deaths,
    GroundKills,
    HumanKills,
    NavalKills,
    AiKills,
    AiGroundKills,
    AiNavalKills,
    Assists,
    CaptureZone,
    DamageZone,
    DestroyZone,
    SpawnScore,
    ScoutKills,
    AwardDamage,
    AirSevereDamage,
    ShipSevereDamage,
    MissileEvades,
    ShellInterceptions,
}

impl Stat {
    pub const ALL: &'static [Self] = &[
        Self::Score,
        Self::Kills,
        Self::TeamKills,
        Self::Deaths,
        Self::GroundKills,
        Self::HumanKills,
        Self::NavalKills,
        Self::AiKills,
        Self::AiGroundKills,
        Self::AiNavalKills,
        Self::Assists,
        Self::CaptureZone,
        Self::DamageZone,
        Self::DestroyZone,
        Self::SpawnScore,
        Self::ScoutKills,
        Self::AwardDamage,
        Self::AirSevereDamage,
        Self::ShipSevereDamage,
        Self::MissileEvades,
        Self::ShellInterceptions,
    ];

    /// The results DataBlock key written for the same native member, if
    /// any (`shellIntgerceptions` is the native spelling).
    pub fn results_key(self) -> Option<&'static str> {
        Some(match self {
            Self::Score => "score",
            Self::Kills => "kills",
            Self::TeamKills => "teamKills",
            Self::Deaths => "deaths",
            Self::GroundKills => "groundKills",
            Self::HumanKills => "humanKills",
            Self::NavalKills => "navalKills",
            Self::AiKills => "aiKills",
            Self::AiGroundKills => "aiGroundKills",
            Self::AiNavalKills => "aiNavalKills",
            Self::Assists => "assists",
            Self::CaptureZone => "captureZone",
            Self::DamageZone => "damageZone",
            Self::AwardDamage => "awardDamage",
            Self::MissileEvades => "missileEvades",
            Self::ShellInterceptions => "shellIntgerceptions",
            Self::DestroyZone
            | Self::SpawnScore
            | Self::ScoutKills
            | Self::AirSevereDamage
            | Self::ShipSevereDamage => return None,
        })
    }

    pub(crate) fn of(self, s: &PlayerStat) -> Option<i32> {
        Some(match self {
            Self::Score => return None,
            Self::Kills => s.kills.into(),
            Self::TeamKills => s.team_kills.into(),
            Self::Deaths => s.deaths.into(),
            Self::GroundKills => s.ground_kills.into(),
            Self::HumanKills => s.human_kills.into(),
            Self::NavalKills => s.naval_kills.into(),
            Self::AiKills => s.ai_kills.into(),
            Self::AiGroundKills => s.ai_ground_kills.into(),
            Self::AiNavalKills => s.ai_naval_kills.into(),
            Self::Assists => s.assists.into(),
            Self::CaptureZone => s.capture_zone.into(),
            Self::DamageZone => s.damage_zone,
            Self::DestroyZone => s.destroy_zone,
            Self::SpawnScore => s.spawn_score.into(),
            Self::ScoutKills => s.scout_kills.into(),
            Self::AwardDamage => s.award_damage,
            Self::AirSevereDamage => s.air_severe_damage.into(),
            Self::ShipSevereDamage => s.ship_severe_damage.into(),
            Self::MissileEvades => s.missile_evades.into(),
            Self::ShellInterceptions => s.shell_interceptions.into(),
        })
    }
}

/// The latest category-14 values of one account at one slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayerRecord {
    pub slot: PlayerSlot,
    /// Variable 2 account id. `None` before one was observed at the slot.
    pub account_id: Option<i64>,
    /// The latest recorded display name, a part of variable 2. Not an identity
    /// key and not necessarily UTF-8. For the name at an earlier packet, see
    /// [`crate::timeline::GameplayKind::PlayerIdentified`].
    pub name: Option<Box<[u8]>>,
    /// Variable 9.
    pub team: Option<u8>,
    pub stats: BTreeMap<Stat, i32>,
    /// Where each of `stats` was observed. The changes between are timeline
    /// entries.
    pub observed: BTreeMap<Stat, StatObserved>,
    /// The packet in which this account replaced another one at the slot.
    pub since: Option<PacketProvenance>,
    /// Number of accounts that the slot had before.
    pub occupancy: u32,
    /// A later account replaced this one at the slot.
    pub displaced: bool,
}

/// The observations of one statistic of one account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StatObserved {
    pub first: Observation<i32>,
    /// The latest packet that carried the statistic, changed or not.
    pub latest: PacketProvenance,
}

impl PlayerRecord {
    pub(crate) fn new(slot: PlayerSlot) -> Self {
        Self {
            slot,
            account_id: None,
            name: None,
            team: None,
            stats: BTreeMap::new(),
            observed: BTreeMap::new(),
            since: None,
            occupancy: 0,
            displaced: false,
        }
    }
}

/// One `player` row of the results DataBlock. `user_id` is the decimal
/// account string. Rows without a positive id cannot be joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResultRow {
    pub user_id: Option<i64>,
    pub team: Option<i32>,
    pub values: BTreeMap<Stat, i32>,
}

/// `status` of a results DataBlock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResultStatus {
    Success,
    /// The team did not win. Both teams can fail.
    Fail,
    /// Another text, which no known recording has.
    Other,
}

/// Results of the last visited part that carries a results DataBlock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FinalResults {
    pub part: u16,
    /// Whether the traversal reached the end of the recording and its last
    /// part carries these results. Otherwise they are an interim snapshot that
    /// can lack later statistic changes, for example because the last part is
    /// missing.
    pub is_final: bool,
    /// `status`. In a client recording the result of the recorder's team. In a
    /// server recording it is `Success` at the end of nearly every match and says nothing
    /// about the teams. `None` if there is none, for example because the recorder
    /// left before the end.
    pub status: Option<ResultStatus>,
    pub rows: Vec<ResultRow>,
    /// Rows beyond [`MAX_RESULT_ROWS`], which are not kept.
    pub omitted_rows: usize,
}

impl Report {
    /// Reads the results of the recording this report was made from. `None`
    /// when no visited part has them. Independent of the timeline, but
    /// [`FinalResults::join`] needs its [`PlayerRecord`]s. Check
    /// [`FinalResults::is_final`] before treating them as the outcome.
    ///
    /// Reads only the last visited part with a results section and fails if
    /// that section does not decode, for example because it is cut off. Damage
    /// that still decodes is not detected. Results of earlier parts are not
    /// checked.
    pub fn final_results<S: PartSource>(
        &self,
        recording: &Recording<S>,
    ) -> Result<Option<FinalResults>, RecordingError> {
        // The parser reads the last visited part with a results section, but
        // skips an empty one. The game writes the offset after the results, so
        // an empty section was cut off.
        let mut visited = self.completion.visited_parts.iter().rev();
        let Some((part, section)) = visited.find_map(|&part| {
            let section = recording.part(part)?.layout().results.clone()?;
            Some((part, section))
        }) else {
            return Ok(None);
        };
        let failed = |cause: wrpl::Error| RecordingError {
            part: Some(part),
            ..cause.into()
        };
        if section.is_empty() {
            return Err(failed(wrpl::Error::Truncated {
                what: "results BLK",
                needed: 1,
                available: 0,
            }));
        }
        let Some(last) = recording.last_results(&self.completion).map_err(failed)? else {
            return Ok(None);
        };
        let status = match last.blk.root().param(b"status") {
            Some(Value::Str(b"success")) => Some(ResultStatus::Success),
            Some(Value::Str(b"fail")) => Some(ResultStatus::Fail),
            Some(_) => Some(ResultStatus::Other),
            None => None,
        };
        let mut players = results::players(&last.blk);
        let rows = players
            .by_ref()
            .take(MAX_RESULT_ROWS)
            .map(|row| ResultRow {
                user_id: row.user_id,
                team: row.team,
                values: Stat::ALL
                    .iter()
                    .filter_map(|&stat| Some((stat, row.counter(stat.results_key()?)?)))
                    .collect(),
            })
            .collect();
        Ok(Some(FinalResults {
            part: last.part,
            is_final: last.from_last_visited_part && self.tail_is_complete(),
            status,
            rows,
            omitted_rows: players.count(),
        }))
    }
}

impl FinalResults {
    /// The index in [`Timeline::players`] of each row's record, in row order: the
    /// unique record (current or displaced) of the row's positive account ID.
    /// Names, slots and nonpositive IDs are never used. If a record is omitted
    /// ([`TimelineIssue::PlayerRecordOmitted`]), it could be another one of any
    /// account, so none is unique.
    pub fn join(&self, timeline: &Timeline) -> Vec<Option<usize>> {
        if timeline
            .issues
            .contains_key(&TimelineIssue::PlayerRecordOmitted)
        {
            return vec![None; self.rows.len()];
        }
        // `None` for an account with several records.
        let mut accounts = HashMap::<i64, Option<usize>>::new();
        for (i, player) in timeline.players.iter().enumerate() {
            if let Some(id) = player.account_id.filter(|&id| id > 0) {
                accounts
                    .entry(id)
                    .and_modify(|found| *found = None)
                    .or_insert(Some(i));
            }
        }
        let rows = self.rows.iter();
        rows.map(|r| *accounts.get(&r.user_id?)?).collect()
    }
}
