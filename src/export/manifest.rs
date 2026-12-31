//! The manifest: what was exported, from what, and what is missing.

use std::collections::BTreeMap;
use std::io::Write;

use serde::Serialize;
use wrpl::recording::{BoundaryAnomaly, PacketProvenance, StreamOutcome};

use super::value::{Check, entity_id, name};
use super::{ExportError, Exporter, FileInfo, SCHEMA, SCHEMA_VERSION, Source, write_json};
use crate::mission::OutcomeGap;
use crate::{Entry, replay_time};

#[derive(Serialize)]
struct Manifest<'a> {
    schema: &'static str,
    schema_version: u32,
    generator: &'static str,
    complete: bool,
    recording: RecordingValue,
    reconstruction: Reconstruction,
    options: Options,
    results: Option<Results>,
    results_readable: bool,
    outcome: Option<OutcomeValue>,
    collections: &'a [FileInfo],
}

#[derive(Serialize)]
struct RecordingValue {
    format: String,
    game_version: String,
    recorder: &'static str,
    recorder_slot: Option<u16>,
    packets: u64,
    last_ms: Option<u32>,
    level: Option<String>,
    mission: Option<String>,
    chapter: Option<String>,
    difficulty: Option<u8>,
    time_limit_minutes: Option<u32>,
    score_limit: Option<u32>,
}

#[derive(Serialize)]
struct Reconstruction {
    entry: &'static str,
    entry_part: Option<u16>,
    clean: bool,
    reached_end: bool,
    outcome: &'static str,
    visited_parts: Vec<u16>,
    unvisited_parts: Vec<u16>,
    part_gaps: Vec<Gap>,
    boundary_anomalies: BTreeMap<&'static str, u64>,
    omitted_boundary_anomalies: u64,
    retained: Retained,
    /// Whether each source was requested, and what a limit left out.
    sources: BTreeMap<&'static str, SourceValue>,
    issues: BTreeMap<String, IssueValue>,
    timeline_issues: BTreeMap<String, u64>,
    unresolved: BTreeMap<String, u64>,
    decode_errors: BTreeMap<&'static str, u64>,
    unassigned: BTreeMap<String, u64>,
    unattached_projectile_records: u64,
    metrics: BTreeMap<String, u64>,
}

#[derive(Serialize)]
struct Gap {
    from_part: u16,
    to_part: u16,
    last_ms: Option<u32>,
    next_packet: Option<u64>,
    next_ms: Option<u32>,
}

/// The memory that all sources share.
#[derive(Serialize)]
struct Retained {
    bytes: u64,
    limit: u64,
    is_exhausted: bool,
}

#[derive(Default, Serialize)]
struct SourceValue {
    omitted: u64,
    ended_packet: Option<u64>,
    ended_ms: Option<u32>,
}

#[derive(Serialize)]
struct IssueValue {
    count: u64,
    first_packet: u64,
}

#[derive(Serialize)]
struct Options {
    csv: bool,
    names: bool,
    chat: bool,
    vehicles: Vec<String>,
    players: Vec<u16>,
    samples: usize,
}

#[derive(Serialize)]
struct Results {
    part: u16,
    is_final: bool,
    status: Option<String>,
    rows: usize,
    omitted_rows: usize,
}

#[derive(Serialize)]
struct OutcomeValue {
    winner: Option<u8>,
    gap: Option<&'static str>,
    recorder_team: Option<u8>,
    recorder_status: Option<String>,
    win_awards: BTreeMap<u8, usize>,
    teams_without_tickets: Vec<u8>,
    debriefing_packet: Option<u64>,
    debriefing_ms: Option<u32>,
}

impl SourceValue {
    fn new(omitted: u64, ended: Option<PacketProvenance>) -> Self {
        Self {
            omitted,
            ended_packet: ended.map(|at| at.stream_packet_index),
            ended_ms: ended.and_then(replay_time),
        }
    }
}

fn outcome(outcome: StreamOutcome) -> &'static str {
    match outcome {
        StreamOutcome::Completed => "completed",
        StreamOutcome::SinglePartCompleted { .. } => "single_part_completed",
        StreamOutcome::MissingStartPart { .. } => "missing_start_part",
        StreamOutcome::MissingContinuation { .. } => "missing_continuation",
        StreamOutcome::SeekSnapshotContinuation { .. } => "seek_snapshot_continuation",
        StreamOutcome::UnexpectedPartEof { .. } => "unexpected_part_eof",
        StreamOutcome::ContinuationCycle { .. } => "continuation_cycle",
        _ => "other",
    }
}

fn anomaly(anomaly: &BoundaryAnomaly) -> &'static str {
    match anomaly {
        BoundaryAnomaly::PacketAfterBoundary { .. } => "packet_after_boundary",
        BoundaryAnomaly::MultipleBoundaries { .. } => "multiple_boundaries",
        BoundaryAnomaly::UnexpectedContinuationTarget { .. } => "unexpected_continuation_target",
        BoundaryAnomaly::ContinuationCycle { .. } => "continuation_cycle",
        BoundaryAnomaly::TimestampRegression { .. } => "timestamp_regression",
        BoundaryAnomaly::BoundaryTimestampMismatch { .. } => "boundary_timestamp_mismatch",
        BoundaryAnomaly::MissingExplicitTimestampAtBoundary { .. } => {
            "missing_explicit_timestamp_at_boundary"
        }
        BoundaryAnomaly::UnvisitedOrdinaryParts { .. } => "unvisited_ordinary_parts",
        BoundaryAnomaly::UnknownPacketKind { .. } => "unknown_packet_kind",
    }
}

impl Exporter<'_> {
    pub(super) fn write_manifest(
        &self,
        files: &[FileInfo],
        complete: bool,
        mut out: impl Write,
    ) -> Result<(), ExportError> {
        let results = self.results.as_ref().ok().and_then(Option::as_ref);
        let manifest = Manifest {
            schema: SCHEMA,
            schema_version: SCHEMA_VERSION,
            generator: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")),
            complete,
            recording: self.recording(),
            reconstruction: self.reconstruction(),
            options: Options {
                csv: self.options.csv,
                names: self.options.names,
                chat: self.options.chat,
                vehicles: self
                    .options
                    .vehicles
                    .iter()
                    .map(|&id| entity_id(id))
                    .collect(),
                players: self.options.players.iter().map(|slot| slot.0).collect(),
                samples: self.times.len(),
            },
            results: results.map(|results| Results {
                part: results.part,
                is_final: results.is_final,
                status: results.status.map(name),
                rows: results.rows.len(),
                omitted_rows: results.omitted_rows,
            }),
            results_readable: self.results.is_ok(),
            outcome: self.outcome(),
            collections: files,
        };
        write_json(&manifest, &mut out)?;
        out.write_all(b"\n")?;
        Ok(())
    }

    fn recording(&self) -> RecordingValue {
        let setup = self.setup.as_ref();
        // Settings of the header. One that is not UTF-8 is still readable.
        let text = |bytes: &[u8]| Check::default().text("", bytes);
        RecordingValue {
            format: format!("{:#X}", self.identity.version),
            game_version: self.identity.game_version.to_string(),
            recorder: match self.identity.is_server() {
                true => "server",
                false => "client",
            },
            recorder_slot: self.report.recorder.map(|slot| slot.0),
            packets: self.report.completion.total_packets,
            last_ms: self.report.final_state.summary.through_ms,
            level: setup.map(|s| text(&s.level)),
            mission: setup.map(|s| text(&s.name)),
            chapter: setup.map(|s| text(&s.chapter)),
            difficulty: setup.and_then(|s| s.difficulty),
            time_limit_minutes: setup.map(|s| s.time_limit_minutes),
            score_limit: setup.map(|s| s.score_limit),
        }
    }

    fn reconstruction(&self) -> Reconstruction {
        let report = self.report;
        let (entry, entry_part) = match report.entry {
            Entry::Ordinary => ("ordinary", None),
            Entry::Seek(seek) => ("seek", Some(seek.anchor_part)),
        };
        let done = &report.completion;
        let mut boundary_anomalies = BTreeMap::new();
        for found in &done.anomalies {
            *boundary_anomalies.entry(anomaly(found)).or_default() += 1;
        }
        let coverage = &report.coverage;
        let mut sources = BTreeMap::new();
        let mut unresolved = BTreeMap::new();
        let mut decode_errors = BTreeMap::new();
        sources.insert(
            "vehicles",
            SourceValue::new(coverage.omitted_vehicles, None),
        );
        // Not requested, they would count everything as omitted or nothing at all.
        if self.options.needs(Source::Events) {
            sources.insert("events", SourceValue::new(coverage.omitted_events, None));
        }
        if self.options.needs(Source::Tracks) {
            sources.insert(
                "tracks",
                SourceValue::new(coverage.omitted_track_points, None),
            );
        }
        if let Some(t) = &report.timeline {
            sources.insert("timeline", SourceValue::new(t.omitted_events, t.ended));
        }
        if let Some(w) = &report.weapons {
            sources.insert("weapons", SourceValue::new(w.omitted, w.ended));
            decode_errors.insert("weapons", w.decode_errors);
            let named = w.unresolved.iter();
            unresolved.extend(named.map(|(&i, &n)| (format!("weapons_{}", name(i)), n)));
        }
        if let Some(p) = &report.projectiles {
            sources.insert("projectiles", SourceValue::new(p.omitted, p.ended));
            decode_errors.insert("projectiles", p.decode_errors);
        }
        if let Some(s) = &report.vehicle_states {
            sources.insert("vehicle_states", SourceValue::new(s.omitted, s.ended));
            decode_errors.insert("vehicle_states", s.decode_errors);
            let named = s.unresolved.iter();
            unresolved.extend(named.map(|(&i, &n)| (format!("vehicle_states_{}", name(i)), n)));
        }
        if let Some(m) = &report.mission {
            sources.insert("mission", SourceValue::new(m.omitted, m.ended));
            decode_errors.insert("mission", m.decode_errors);
            unresolved.insert("mission_undefined_objective".to_owned(), m.unresolved);
        }
        let issues = coverage.issues.iter().map(|(&issue, found)| {
            let first_packet = found.first.stream_packet_index;
            let count = found.count;
            (
                name(issue),
                IssueValue {
                    count,
                    first_packet,
                },
            )
        });
        let timeline = report.timeline.iter().flat_map(|t| &t.issues);
        let unassigned = self.players.iter().flat_map(|p| &p.unassigned);
        let projectiles = report.projectiles.as_ref();
        Reconstruction {
            entry,
            entry_part,
            clean: report.is_clean(),
            reached_end: report.reached_end(),
            outcome: outcome(done.outcome),
            visited_parts: done.visited_parts.clone(),
            unvisited_parts: done.unvisited_ordinary_parts.clone(),
            part_gaps: report
                .part_gaps
                .iter()
                .map(|gap| Gap {
                    from_part: gap.from_part,
                    to_part: gap.to_part,
                    last_ms: gap.last_ms,
                    next_packet: gap.next.map(|next| next.stream_packet_index),
                    next_ms: gap.next_ms,
                })
                .collect(),
            boundary_anomalies,
            omitted_boundary_anomalies: done.omitted_anomalies,
            retained: Retained {
                bytes: report.retained.bytes,
                limit: report.retained.limit,
                is_exhausted: report.retained.is_exhausted,
            },
            sources,
            issues: issues.collect(),
            timeline_issues: timeline.map(|(&issue, &n)| (name(issue), n)).collect(),
            unresolved,
            decode_errors,
            unassigned: unassigned.map(|(&gap, &n)| (name(gap), n)).collect(),
            unattached_projectile_records: projectiles.map_or(0, |p| p.unattached.len() as u64),
            metrics: coverage
                .metrics
                .iter()
                .map(|(&m, &n)| (name(m), n))
                .collect(),
        }
    }

    /// Only if everything that it is made from was requested.
    fn outcome(&self) -> Option<OutcomeValue> {
        self.report.mission.as_ref()?;
        let results = self.results.as_ref().ok().and_then(Option::as_ref);
        let outcome = self.players.as_ref()?.outcome(results);
        let winner = outcome.winner();
        Some(OutcomeValue {
            winner: winner.ok().map(|team| team.0),
            gap: winner.err().map(|gap| match gap {
                OutcomeGap::NotRecorded => "not_recorded",
                OutcomeGap::Conflict => "conflict",
            }),
            recorder_team: outcome.recorder.map(|(team, _)| team.0),
            recorder_status: outcome.recorder.map(|(_, status)| name(status)),
            win_awards: outcome
                .win_awards
                .iter()
                .map(|(team, &n)| (team.0, n))
                .collect(),
            teams_without_tickets: outcome
                .without_tickets
                .iter()
                .map(|(team, _)| team.0)
                .collect(),
            debriefing_packet: outcome.debriefing.map(|at| at.stream_packet_index),
            debriefing_ms: outcome.debriefing.and_then(replay_time),
        })
    }
}
