//! Structured export of a [`Report`] as JSON Lines, CSV and one JSON manifest
//! (feature `export`).
//!
//! An [`Exporter`] borrows a finished reconstruction and writes one [`Collection`]
//! at a time, row by row. It decodes nothing and computes only what the report's own
//! methods return. The schema is in `docs/export.md`.
//!
//! ```no_run
//! use wrpl_reconstruct::export::{ExportOptions, Exporter};
//! use wrpl_reconstruct::reconstruct;
//! use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
//!
//! let recording = Recording::from_paths(["0000.wrpl"], Limits::default())?;
//! let options = ExportOptions::default();
//! let report = reconstruct(&recording, options.reconstruction())?;
//! let combat = report.combat();
//! let written = Exporter::new(&recording, &combat, &options)?.write_dir("out")?;
//! println!("complete: {}", written.complete);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

mod events;
mod manifest;
mod rows;
mod samples;
mod states;
mod value;

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Serialize;
use wrpl::ecs::EntityId;
use wrpl::recording::{PartSource, Recording, RecordingIdentity};

use crate::combat::Combat;
use crate::mission::MissionSetup;
use crate::players::{PlayerId, Players};
use crate::stats::FinalResults;
use crate::timeline::TimelineIssue;
use crate::weapons::WeaponRecords;
use crate::{CutoffStatus, Episode, Metric, Options, Origin, PlayerSlot, Report};

/// `schema` of the manifest.
pub const SCHEMA: &str = "wrpl-export";
/// `schema_version` of the manifest. It grows when a field or a value changes its
/// meaning or is removed. New collections, fields and names of kinds do not change it.
pub const SCHEMA_VERSION: u32 = 1;
/// The file that is written last.
pub const MANIFEST: &str = "manifest.json";
/// Most times of [`Samples`] in one export.
pub const MAX_SAMPLES: usize = 100_000;

/// Rows of one kind, in one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Collection {
    /// The accounts of the recording's slots.
    Players,
    /// When each player had which vehicle.
    PlayerVehicles,
    /// The recorded values of each player's statistics.
    Statistics,
    /// The rows of the final results.
    Results,
    /// The vehicle episodes.
    Vehicles,
    /// The recorded motion of each vehicle.
    Movement,
    /// The recorded angles of each turret slot.
    TurretAngles,
    /// Camera and aim of the clients.
    Views,
    /// Targets of sensors and sights.
    SensorTargets,
    /// Rounds, loading, repairs, replenishment, crew, fires and stowages of vehicles.
    VehicleStates,
    /// The projectile entities, without their trajectories.
    Projectiles,
    /// The trajectories.
    ProjectileSamples,
    /// Gameplay in packet order, with the players that each record concerns.
    Events,
    /// The definitions of zones, airfields and tasks.
    Objectives,
    /// Each recorded value of the match, the teams and the objectives.
    MissionEvents,
    /// Zones that changed to a team, with the credited players.
    Captures,
    /// The requested times and what is known at them.
    SampleTimes,
    /// The vehicles at the requested times.
    SampledVehicles,
    /// The players at the requested times.
    SampledPlayers,
    /// The match, teams and objectives at the requested times.
    SampledMission,
}

/// The part of a [`Report`] that a collection comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Events,
    Tracks,
    History,
    Timeline,
    Weapons,
    Projectiles,
    VehicleStates,
    Mission,
}

impl Collection {
    pub const ALL: &[Self] = &[
        Self::Players,
        Self::PlayerVehicles,
        Self::Statistics,
        Self::Results,
        Self::Vehicles,
        Self::Movement,
        Self::TurretAngles,
        Self::Views,
        Self::SensorTargets,
        Self::VehicleStates,
        Self::Projectiles,
        Self::ProjectileSamples,
        Self::Events,
        Self::Objectives,
        Self::MissionEvents,
        Self::Captures,
        Self::SampleTimes,
        Self::SampledVehicles,
        Self::SampledPlayers,
        Self::SampledMission,
    ];

    /// The name of the file without its extension.
    pub fn name(self) -> &'static str {
        match self {
            Self::Players => "players",
            Self::PlayerVehicles => "player_vehicles",
            Self::Statistics => "statistics",
            Self::Results => "results",
            Self::Vehicles => "vehicles",
            Self::Movement => "movement",
            Self::TurretAngles => "turret_angles",
            Self::Views => "views",
            Self::SensorTargets => "sensor_targets",
            Self::VehicleStates => "vehicle_states",
            Self::Projectiles => "projectiles",
            Self::ProjectileSamples => "projectile_samples",
            Self::Events => "events",
            Self::Objectives => "objectives",
            Self::MissionEvents => "mission_events",
            Self::Captures => "captures",
            Self::SampleTimes => "sample_times",
            Self::SampledVehicles => "sampled_vehicles",
            Self::SampledPlayers => "sampled_players",
            Self::SampledMission => "sampled_mission",
        }
    }

    /// Whether every row is flat, so that the collection can be CSV.
    pub fn is_tabular(self) -> bool {
        !matches!(
            self,
            Self::Results
                | Self::VehicleStates
                | Self::Projectiles
                | Self::Events
                | Self::Objectives
                | Self::Captures
        )
    }

    /// Whether it holds single observations of vehicles and projectiles, which make
    /// up most of an export.
    pub fn is_bulk(self) -> bool {
        matches!(
            self,
            Self::Movement
                | Self::TurretAngles
                | Self::Views
                | Self::SensorTargets
                | Self::VehicleStates
                | Self::ProjectileSamples
        )
    }

    /// Whether it needs [`ExportOptions::samples`].
    pub fn is_sampled(self) -> bool {
        matches!(
            self,
            Self::SampleTimes | Self::SampledVehicles | Self::SampledPlayers | Self::SampledMission
        )
    }

    fn sources(self) -> &'static [Source] {
        use Source as S;
        match self {
            Self::Players | Self::PlayerVehicles | Self::Statistics | Self::Results => {
                &[S::Timeline]
            }
            Self::Vehicles => &[S::Events],
            Self::Movement => &[S::Tracks],
            Self::TurretAngles | Self::Views | Self::SensorTargets => &[S::Weapons],
            Self::VehicleStates => &[S::VehicleStates],
            Self::ProjectileSamples => &[S::Projectiles],
            // Projectiles name events by their number, which all of these determine.
            Self::Projectiles | Self::Events => &[S::Timeline, S::Weapons, S::Projectiles],
            Self::Objectives | Self::MissionEvents => &[S::Mission],
            Self::Captures => &[S::Mission, S::Timeline],
            Self::SampleTimes | Self::SampledVehicles => &[S::History, S::Tracks],
            Self::SampledPlayers => &[S::History, S::Tracks, S::Timeline],
            Self::SampledMission => &[S::History, S::Tracks, S::Mission],
        }
    }
}

impl FromStr for Collection {
    type Err = UnknownCollection;

    fn from_str(name: &str) -> Result<Self, UnknownCollection> {
        let mut all = Self::ALL.iter().copied();
        all.find(|c| c.name() == name).ok_or(UnknownCollection)
    }
}

/// No [`Collection`] has this name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnknownCollection;

impl fmt::Display for UnknownCollection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no collection has this name")
    }
}

impl std::error::Error for UnknownCollection {}

/// How the rows of a collection are written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Format {
    /// One JSON object per line.
    JsonLines,
    /// Only for [`Collection::is_tabular`].
    Csv,
}

/// Times for the state of the world. A state consists of the latest records up to its
/// time. None is interpolated, so a short interval repeats records and adds none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Samples {
    /// Single times in packet-clock milliseconds.
    pub at: Vec<u32>,
    /// Regular times from `from` on, to `to` or else the last clock.
    pub every: Option<NonZeroU32>,
    pub from: u32,
    pub to: Option<u32>,
}

impl Samples {
    pub fn is_empty(&self) -> bool {
        self.at.is_empty() && self.every.is_none()
    }

    /// Each time once, in order.
    fn times(&self, last: Option<u32>) -> Result<Vec<u32>, ExportError> {
        let regular = self.every.zip(self.to.or(last)).into_iter();
        let regular = regular.flat_map(|(every, to)| {
            (self.from..=to).step_by(usize::try_from(every.get()).unwrap_or(usize::MAX))
        });
        let times = self.at.iter().copied().chain(regular);
        let mut times: Vec<u32> = times.take(MAX_SAMPLES + 1).collect();
        if times.len() > MAX_SAMPLES {
            return Err(ExportError::TooManySamples);
        }
        times.sort_unstable();
        times.dedup();
        Ok(times)
    }
}

/// What to export. End a literal with `..ExportOptions::default()`, because fields
/// can be added.
#[derive(Debug, Clone)]
pub struct ExportOptions {
    /// By default everything that is neither [`Collection::is_bulk`] nor
    /// [`Collection::is_sampled`].
    pub collections: BTreeSet<Collection>,
    /// Write tabular collections as CSV. The others are always JSON Lines.
    pub csv: bool,
    /// Include recorded player names. Off by default, as they are personal data.
    pub names: bool,
    /// Include the text of chat messages. Off by default. The sender is a name and
    /// needs `names` as well.
    pub chat: bool,
    pub samples: Samples,
    /// Only what concerns these vehicles, by full ECS ID, or `players`. Everything if
    /// both are empty. The mission is never limited.
    pub vehicles: BTreeSet<EntityId>,
    /// Only what concerns the players of these slots, or `vehicles`.
    pub players: BTreeSet<PlayerSlot>,
    /// Limit of [`Exporter::write_dir`] on the bytes of all files together. Exceeding it
    /// is an error.
    pub max_bytes: u64,
}

impl Default for ExportOptions {
    fn default() -> Self {
        let summary = |c: &Collection| !c.is_bulk() && !c.is_sampled();
        Self {
            collections: Collection::ALL.iter().copied().filter(summary).collect(),
            csv: false,
            names: false,
            chat: false,
            samples: Samples::default(),
            vehicles: BTreeSet::new(),
            players: BTreeSet::new(),
            max_bytes: 8 << 30,
        }
    }
}

impl ExportOptions {
    /// What [`crate::reconstruct`] has to keep for this export, and nothing else. The
    /// limits are at least nine times what any of 127 recordings needs, except 1.5 times
    /// for weapon observations, of which ships with many turrets have 26 million. All
    /// lists share [`Options::max_retained_bytes`], which bounds the memory for a crafted
    /// file. The manifest names each list that ended.
    pub fn reconstruction(&self) -> Options {
        let limit = |source, limit| if self.needs(source) { limit } else { 0 };
        // A filter finds the vehicles of a player and the other way round.
        let filters = !self.vehicles.is_empty() || !self.players.is_empty();
        Options {
            max_events: limit(Source::Events, 1_000_000),
            max_track_points: limit(Source::Tracks, 10_000_000),
            max_world_changes: limit(Source::History, 2_000_000),
            max_timeline_events: match filters {
                true => 1_000_000,
                false => limit(Source::Timeline, 1_000_000),
            },
            max_weapon_observations: limit(Source::Weapons, 40_000_000),
            weapon_records: self.weapon_records(),
            max_projectile_samples: limit(Source::Projectiles, 4_000_000),
            max_vehicle_states: limit(Source::VehicleStates, 1_000_000),
            max_mission_events: limit(Source::Mission, 200_000),
            ..Options::default()
        }
    }

    fn weapon_records(&self) -> WeaponRecords {
        let mut all = WeaponRecords::NONE;
        for collection in &self.collections {
            match collection {
                Collection::TurretAngles => all.turrets = true,
                Collection::Views => all.views = true,
                Collection::SensorTargets => all.targets = true,
                Collection::Projectiles | Collection::Events => all.firings = true,
                _ => {}
            }
        }
        all
    }

    fn needs(&self, source: Source) -> bool {
        let mut all = self.collections.iter();
        all.any(|c| c.sources().contains(&source))
    }

    fn format(&self, collection: Collection) -> Format {
        match self.csv && collection.is_tabular() {
            true => Format::Csv,
            false => Format::JsonLines,
        }
    }
}

/// Why there is no export. Nothing is left at the destination.
#[derive(Debug)]
#[non_exhaustive]
pub enum ExportError {
    /// The destination exists.
    Exists,
    /// `NAME.partial` beside the destination exists. An export that was killed leaves
    /// it.
    PartialExists,
    /// The report was made without what this collection needs
    /// ([`ExportOptions::reconstruction`]).
    NotReconstructed(Collection),
    /// The collection is not [`Collection::is_tabular`].
    NotTabular(Collection),
    /// A sampled collection without [`Samples`], or with a range that has no time.
    NoSamples,
    /// The report is of another recording.
    OtherRecording,
    /// More than [`MAX_SAMPLES`] times.
    TooManySamples,
    /// The report has no such vehicle or player. A limit can have left it out.
    NothingSelected,
    /// The files exceed [`ExportOptions::max_bytes`].
    TooLarge {
        max_bytes: u64,
    },
    Io(io::Error),
}

impl fmt::Display for ExportError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exists => write!(f, "the destination already exists"),
            Self::PartialExists => write!(
                f,
                "a .partial directory of an interrupted export is beside the destination"
            ),
            Self::NotReconstructed(c) => {
                write!(f, "the report lacks the data for {}", c.name())
            }
            Self::NotTabular(c) => write!(f, "{} has no CSV form", c.name()),
            Self::NoSamples => write!(f, "there are no sample times"),
            Self::OtherRecording => write!(f, "the report is of another recording"),
            Self::TooManySamples => write!(f, "more than {MAX_SAMPLES} sample times"),
            Self::NothingSelected => {
                write!(f, "a selected vehicle or player is not in the report")
            }
            Self::TooLarge { max_bytes } => {
                write!(f, "the export exceeds the limit of {max_bytes} bytes")
            }
            // Never with a path, which can be private.
            Self::Io(error) => write!(f, "writing: {}", error.kind()),
        }
    }
}

impl std::error::Error for ExportError {}

impl From<io::Error> for ExportError {
    fn from(error: io::Error) -> Self {
        let limit = error.get_ref().and_then(|e| e.downcast_ref::<Exceeded>());
        match limit {
            Some(&Exceeded(max_bytes)) => Self::TooLarge { max_bytes },
            None => Self::Io(error),
        }
    }
}

impl From<csv::Error> for ExportError {
    fn from(error: csv::Error) -> Self {
        match error.into_kind() {
            csv::ErrorKind::Io(error) => error.into(),
            other => Self::Io(io::Error::other(format!("{other:?}"))),
        }
    }
}

/// One file of an export.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[non_exhaustive]
pub struct FileInfo {
    /// [`Collection::name`].
    pub name: &'static str,
    pub file: String,
    pub format: &'static str,
    pub records: u64,
    pub bytes: u64,
    /// A limit of the reconstruction left out rows or values that the recording has.
    pub truncated: bool,
}

/// What [`Exporter::write_dir`] wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Written {
    pub files: Vec<FileInfo>,
    /// `complete` of the manifest: the recording was read from its start to its end,
    /// no file is truncated and its results are readable. It does not mean that
    /// everything in the recording was decoded, which the manifest's `issues` tell.
    pub complete: bool,
}

/// Writes collections of one report.
pub struct Exporter<'a> {
    report: &'a Report,
    combat: &'a Combat<'a>,
    players: Option<Players<'a>>,
    identity: RecordingIdentity,
    setup: Option<MissionSetup>,
    /// `Err` if the section is not readable.
    results: Result<Option<FinalResults>, ()>,
    options: &'a ExportOptions,
    times: Vec<u32>,
    selection: Option<Selection>,
}

/// Without the report, which holds names and accounts.
impl fmt::Debug for Exporter<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Exporter");
        debug.field("options", self.options).finish_non_exhaustive()
    }
}

/// The vehicles and players of a filter.
#[derive(Debug)]
struct Selection {
    vehicles: BTreeSet<Episode>,
    players: BTreeSet<PlayerId>,
}

impl<'a> Exporter<'a> {
    /// `combat` is [`Report::combat`] of the report of this recording. Reads the
    /// results section of the recording, but not its packets.
    pub fn new<S: PartSource>(
        recording: &Recording<S>,
        combat: &'a Combat<'a>,
        options: &'a ExportOptions,
    ) -> Result<Self, ExportError> {
        let report = combat.report();
        if report.origin != Origin(recording.identity()) {
            return Err(ExportError::OtherRecording);
        }
        let last = report.final_state.summary.through_ms;
        let mut this = Self {
            report,
            combat,
            players: combat.players(),
            identity: recording.identity(),
            setup: recording
                .parts()
                .next()
                .map(|p| MissionSetup::new(p.header())),
            results: report.final_results(recording).map_err(|_| ()),
            options,
            times: options.samples.times(last)?,
            selection: None,
        };
        let mut collections = options.collections.iter();
        if this.times.is_empty() && collections.any(|c| c.is_sampled()) {
            return Err(ExportError::NoSamples);
        }
        // The players and their vehicles are known only from the timeline.
        let filters = !options.vehicles.is_empty() || !options.players.is_empty();
        if filters && report.timeline.is_none() {
            let first = options.collections.first().copied();
            let first = first.unwrap_or(Collection::Players);
            return Err(ExportError::NotReconstructed(first));
        }
        this.selection = this.select()?;
        for &collection in &options.collections {
            this.check(collection)?;
        }
        Ok(this)
    }

    fn select(&self) -> Result<Option<Selection>, ExportError> {
        let options = self.options;
        if options.vehicles.is_empty() && options.players.is_empty() {
            return Ok(None);
        }
        let mut found = Selection {
            vehicles: BTreeSet::new(),
            players: BTreeSet::new(),
        };
        let list = self.players.as_ref().map_or(&[][..], |p| p.list());
        for &entity in &options.vehicles {
            let vehicles = self.report.vehicles.iter().map(|v| v.episode);
            let before = found.vehicles.len();
            found
                .vehicles
                .extend(vehicles.filter(|v| v.entity == entity));
            if found.vehicles.len() == before {
                return Err(ExportError::NothingSelected);
            }
        }
        for player in list {
            if player
                .vehicles
                .iter()
                .any(|v| found.vehicles.contains(&v.episode))
            {
                found.players.insert(player.id);
            }
        }
        for &slot in &options.players {
            let players = list.iter().filter(|p| p.id.slot == slot);
            let owned = self.report.vehicles.iter();
            let owned = owned.filter(|v| v.owner_slot == Some(slot.0.into()));
            if players.clone().next().is_none() && owned.clone().next().is_none() {
                return Err(ExportError::NothingSelected);
            }
            found.vehicles.extend(owned.map(|v| v.episode));
            for player in players {
                found.players.insert(player.id);
                found
                    .vehicles
                    .extend(player.vehicles.iter().map(|v| v.episode));
            }
        }
        Ok(Some(found))
    }

    fn has_vehicle(&self, vehicle: Episode) -> bool {
        let selection = self.selection.as_ref();
        selection.is_none_or(|s| s.vehicles.contains(&vehicle))
    }

    fn has_player(&self, player: PlayerId) -> bool {
        let selection = self.selection.as_ref();
        selection.is_none_or(|s| s.players.contains(&player))
    }

    /// Whether the report has what a collection needs.
    fn check(&self, collection: Collection) -> Result<(), ExportError> {
        let report = self.report;
        let missing = collection.sources().iter().any(|source| match source {
            // An event that is missing is counted.
            Source::Events => false,
            Source::Tracks => !self.has_all_tracks(),
            Source::History => !report.has_history(),
            Source::Timeline => report.timeline.is_none(),
            Source::Weapons => report.weapons.as_ref().is_none_or(|w| match collection {
                Collection::TurretAngles => !w.records.turrets,
                Collection::Views => !w.records.views,
                Collection::SensorTargets => !w.records.targets,
                _ => !w.records.firings,
            }),
            Source::Projectiles => report.projectiles.is_none(),
            Source::VehicleStates => report.vehicle_states.is_none(),
            Source::Mission => report.mission.is_none(),
        });
        match missing {
            true => Err(ExportError::NotReconstructed(collection)),
            false => Ok(()),
        }
    }

    /// Whether each resolved sample is kept or counted as omitted. If not, tracks were
    /// not requested, or only for some vehicles.
    fn has_all_tracks(&self) -> bool {
        let report = self.report;
        let count = |metric| report.coverage.metrics.get(&metric).copied().unwrap_or(0);
        let resolved = count(Metric::AircraftSampleResolved) + count(Metric::GroundSampleResolved);
        let kept: usize = report.tracks.iter().map(|t| t.points.len()).sum();
        kept as u64 + report.coverage.omitted_track_points == resolved
    }

    /// Whether a limit left out rows.
    fn is_truncated(&self, collection: Collection) -> bool {
        use Collection as C;
        let report = self.report;
        let has = |issue| {
            let timeline = report.timeline.as_ref();
            timeline.is_some_and(|t| t.issues.contains_key(&issue))
        };
        let timeline = report.timeline.as_ref();
        let timeline = timeline.is_some_and(|t| t.ended.is_some());
        let records = has(TimelineIssue::PlayerRecordOmitted);
        // Limits that leave out a change, a repeat or parts of an entry.
        let entries = [
            TimelineIssue::MessageLimit,
            TimelineIssue::RepeatWindowFull,
            TimelineIssue::DamageBaselineBudget,
            TimelineIssue::PartChangesOmitted,
        ];
        let entries = timeline || entries.into_iter().any(has);
        let weapons = report.weapons.as_ref().is_some_and(|w| w.omitted > 0);
        let projectiles = report.projectiles.as_ref();
        let projectiles = projectiles.is_some_and(|p| p.omitted > 0);
        let recorded = report.vehicle_states.as_ref();
        let recorded = recorded.is_some_and(|s| s.omitted > 0);
        let mission = report.mission.as_ref().is_some_and(|m| m.omitted > 0);
        let coverage = &report.coverage;
        // Without its description, a vehicle has no type and is not identified.
        let vehicles = coverage.omitted_vehicles > 0;
        let not_kept = |&time: &u32| report.resolve(time).status == CutoffStatus::NotRetained;
        let states = || self.times.iter().any(not_kept);
        // What a selection takes in follows from the timeline and the descriptions of the
        // vehicles.
        let is_selected = self.selection.is_some()
            && !matches!(
                collection,
                C::Objectives | C::MissionEvents | C::Captures | C::SampleTimes | C::SampledMission
            );
        if is_selected && (timeline || records || vehicles) {
            return true;
        }
        match collection {
            C::Players | C::PlayerVehicles | C::Statistics => timeline || records,
            // Without all records, a row can lack its player.
            C::Results => match &self.results {
                Ok(Some(results)) => results.omitted_rows > 0 || records,
                Ok(None) => false,
                Err(()) => true,
            },
            C::Vehicles => vehicles || coverage.omitted_events > 0,
            C::Movement => coverage.omitted_track_points > 0,
            C::TurretAngles => weapons || vehicles,
            C::Views | C::SensorTargets => weapons,
            C::VehicleStates => recorded,
            C::ProjectileSamples => projectiles,
            C::Projectiles | C::Events => entries || records || weapons || projectiles || vehicles,
            C::Objectives | C::MissionEvents => mission,
            C::Captures => mission || timeline || records,
            C::SampleTimes | C::SampledVehicles => states(),
            C::SampledPlayers => timeline || states(),
            C::SampledMission => mission || states(),
        }
    }

    /// Writes one collection, whether [`ExportOptions::collections`] has it or not, and
    /// returns the number of rows. `out` is written in small pieces.
    pub fn write(
        &self,
        collection: Collection,
        format: Format,
        out: impl Write,
    ) -> Result<u64, ExportError> {
        use Collection as C;
        self.check(collection)?;
        if collection.is_sampled() && self.times.is_empty() {
            return Err(ExportError::NoSamples);
        }
        if format == Format::Csv && !collection.is_tabular() {
            return Err(ExportError::NotTabular(collection));
        }
        let mut rows = Rows::new(format, out);
        match collection {
            C::Players => self.players(&mut rows),
            C::PlayerVehicles => self.player_vehicles(&mut rows),
            C::Statistics => self.statistics(&mut rows),
            C::Results => self.results(&mut rows),
            C::Vehicles => self.vehicles(&mut rows),
            C::Movement => self.movement(&mut rows),
            C::TurretAngles => self.turret_angles(&mut rows),
            C::Views => self.views(&mut rows),
            C::SensorTargets => self.sensor_targets(&mut rows),
            C::VehicleStates => self.vehicle_states(&mut rows),
            C::Projectiles => self.projectiles(&mut rows),
            C::ProjectileSamples => self.projectile_samples(&mut rows),
            C::Events => self.events(&mut rows),
            C::Objectives => self.objectives(&mut rows),
            C::MissionEvents => self.mission_events(&mut rows),
            C::Captures => self.captures(&mut rows),
            C::SampleTimes => self.sample_times(&mut rows),
            C::SampledVehicles => self.sampled_vehicles(&mut rows),
            C::SampledPlayers => self.sampled_players(&mut rows),
            C::SampledMission => self.sampled_mission(&mut rows),
        }?;
        rows.finish()
    }

    /// Writes [`ExportOptions::collections`] and [`MANIFEST`] into a new directory. It
    /// gets its name when everything is written, so a directory with that name is
    /// whole. Until then, it is `NAME.partial` beside it. An error removes that.
    pub fn write_dir(&self, path: impl AsRef<Path>) -> Result<Written, ExportError> {
        let path = path.as_ref();
        if path.symlink_metadata().is_ok() {
            return Err(ExportError::Exists);
        }
        let name = path.file_name();
        let mut name = name
            .ok_or(io::ErrorKind::InvalidInput)
            .map_err(io::Error::from)?
            .to_owned();
        name.push(".partial");
        let partial = Partial::create(path.with_file_name(name))?;
        let left = Cell::new(self.options.max_bytes);
        let create = |file: &str| -> Result<_, ExportError> {
            Ok(Counted {
                out: File::create_new(partial.path.join(file))?,
                written: 0,
                left: &left,
                max_bytes: self.options.max_bytes,
            })
        };
        let mut files = Vec::new();
        for &collection in &self.options.collections {
            let format = self.options.format(collection);
            let (extension, format_name) = match format {
                Format::JsonLines => ("jsonl", "jsonl"),
                Format::Csv => ("csv", "csv"),
            };
            let file = format!("{}.{extension}", collection.name());
            let mut out = BufWriter::with_capacity(1 << 17, create(&file)?);
            let records = self.write(collection, format, &mut out)?;
            out.flush()?;
            files.push(FileInfo {
                name: collection.name(),
                file,
                format: format_name,
                records,
                bytes: out.get_ref().written,
                truncated: self.is_truncated(collection),
            });
        }
        let complete = self.is_complete(&files);
        let mut out = BufWriter::new(create(MANIFEST)?);
        self.write_manifest(&files, complete, &mut out)?;
        out.flush()?;
        drop(out);
        partial.keep(path)?;
        Ok(Written { files, complete })
    }

    fn is_complete(&self, files: &[FileInfo]) -> bool {
        let report = self.report;
        let truncated = files.iter().any(|f| f.truncated);
        report.reached_end() && !report.is_partial() && !truncated && self.results.is_ok()
    }
}

/// A directory that is removed unless it is kept.
struct Partial {
    path: PathBuf,
    is_kept: bool,
}

impl Partial {
    fn create(path: PathBuf) -> Result<Self, ExportError> {
        match fs::create_dir(&path) {
            Ok(()) => Ok(Self {
                path,
                is_kept: false,
            }),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                Err(ExportError::PartialExists)
            }
            Err(error) => Err(error.into()),
        }
    }

    fn keep(mut self, path: &Path) -> Result<(), ExportError> {
        // Another process can have created it meanwhile. Between this and the next line,
        // only an empty directory could be replaced.
        if path.symlink_metadata().is_ok() {
            return Err(ExportError::Exists);
        }
        fs::rename(&self.path, path)?;
        self.is_kept = true;
        Ok(())
    }
}

impl Drop for Partial {
    fn drop(&mut self) {
        if !self.is_kept {
            // `create` made it, so everything in it is of this export.
            let _ = fs::remove_dir_all(&self.path);
        }
    }
}

/// The limit of [`ExportOptions::max_bytes`] in an [`io::Error`].
#[derive(Debug)]
struct Exceeded(u64);

impl fmt::Display for Exceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "more than {} bytes", self.0)
    }
}

impl std::error::Error for Exceeded {}

/// Counts the bytes of a file against the limit of all files.
struct Counted<'a, W> {
    out: W,
    written: u64,
    left: &'a Cell<u64>,
    max_bytes: u64,
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let left = self.left.get();
        if bytes.len() as u64 > left {
            return Err(io::Error::other(Exceeded(self.max_bytes)));
        }
        let written = self.out.write(bytes)?;
        self.written += written as u64;
        self.left.set(left - written as u64);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// The rows of one collection.
struct Rows<W: Write> {
    out: Out<W>,
    records: u64,
}

enum Out<W: Write> {
    JsonLines(W),
    Csv(Box<csv::Writer<W>>),
}

impl<W: Write> Rows<W> {
    fn new(format: Format, out: W) -> Self {
        let csv = |out| {
            let mut builder = csv::WriterBuilder::new();
            Out::Csv(Box::new(builder.has_headers(false).from_writer(out)))
        };
        Self {
            out: match format {
                Format::JsonLines => Out::JsonLines(out),
                Format::Csv => csv(out),
            },
            records: 0,
        }
    }

    fn is_csv(&self) -> bool {
        matches!(self.out, Out::Csv(_))
    }

    /// Starts a table with the names of its columns, so that one without rows has them
    /// too.
    fn table<T: Serialize + Default>(&mut self) -> Result<(), ExportError> {
        if let Out::Csv(out) = &mut self.out {
            let mut names = csv::Writer::from_writer(Vec::new());
            names.serialize(T::default())?;
            let names = names.into_inner().map_err(|e| e.into_error())?;
            let names = names.split(|&b| b == b'\n').next().unwrap_or_default();
            let names = names.split(|&b| b == b',');
            out.write_record(names)?;
        }
        Ok(())
    }

    fn push(&mut self, row: &impl Serialize) -> Result<(), ExportError> {
        match &mut self.out {
            Out::JsonLines(out) => {
                write_json(row, &mut *out)?;
                out.write_all(b"\n")?;
            }
            Out::Csv(out) => out.serialize(row)?,
        }
        self.records += 1;
        Ok(())
    }

    fn finish(self) -> Result<u64, ExportError> {
        match self.out {
            Out::JsonLines(mut out) => out.flush()?,
            Out::Csv(mut out) => out.flush()?,
        }
        Ok(self.records)
    }
}

fn write_json(value: &impl Serialize, out: impl Write) -> Result<(), ExportError> {
    let mut json = serde_json::Serializer::with_formatter(out, Plain);
    Ok(value.serialize(&mut json).map_err(io::Error::from)?)
}

/// Compact JSON that also escapes the characters that some tools take for the end of a
/// line, that control a terminal or that reorder text.
struct Plain;

impl serde_json::ser::Formatter for Plain {
    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        out: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let is_special = |c: char| {
            c.is_control()
                || matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        };
        let mut rest = fragment;
        while let Some(at) = rest.find(is_special) {
            let (plain, special) = rest.split_at(at);
            out.write_all(plain.as_bytes())?;
            let mut following = special.chars();
            if let Some(c) = following.next() {
                write!(out, "\\u{:04x}", u32::from(c))?;
            }
            rest = following.as_str();
        }
        out.write_all(rest.as_bytes())
    }
}
