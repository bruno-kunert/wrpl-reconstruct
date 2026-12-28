use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use wrpl::Limits;
use wrpl::ecs::EntityId;
use wrpl::recording::{BoundaryAnomaly, Recording, StreamOutcome};
use wrpl_reconstruct::stats::FinalResults;
use wrpl_reconstruct::timeline::{EntityTarget, GameplayEvent, GameplayKind, UnitTarget};
use wrpl_reconstruct::{
    Association, Entry, Event, EventKind, Freshness, GroundSource, Motion, Observation, Options,
    PlayerSlot, PositionFrame, Provenance, RecordingError, Report, StateScope, Summary, Track,
    Vehicle, WorldState, reconstruct, reconstruct_from_seek, wrpl,
};

const USAGE: &str = concat!(
    "Usage: wrpl-reconstruct [options] [--] <part.wrpl>...\n",
    "Supply parts from one recording in any order. Times are packet-clock cutoffs in milliseconds.\n",
    "  --at-ms T             summary counts at cutoff T (repeatable)\n",
    "  --world-at T          world state at cutoff T: entities, vehicles, players (repeatable)\n",
    "  --entity ID           history and recorded motion of a full ECS ID (decimal, 0x hex or\n",
    "                        INDEX:GENERATION; repeatable; also limits tracks to these IDs)\n",
    "  --player SLOT         session-local player slot's vehicle-reference history and gameplay\n",
    "                        entries (repeatable)\n",
    "  --events              every lifecycle and state-change event in packet order\n",
    "  --timeline            gameplay timeline: recorded kills, awards, damage notices, hits,\n",
    "                        part kills/restores, death notices, respawns, chat and player\n",
    "                        names (names and text are not printed), reconstructed damage and\n",
    "                        statistic changes, and vehicle/player-reference transitions\n",
    "  --gameplay            gameplay summaries per kind and per player slot, compared with\n",
    "                        the final results where the counters are the same native values\n",
    "  --track-csv PATH      write recorded motion samples to a new CSV file (all vehicles\n",
    "                        unless --entity; an existing file is never replaced)\n",
    "  --max-track-points N  retained motion samples (default 5000000)\n",
    "  --seek-entry PART     enter at server seek snapshot PART instead of part 0: a partial\n",
    "                        state without entities, vehicles or motion from before PART;\n",
    "                        sample, world and final summary lines carry\n",
    "                        scope=since_seek_part:PART\n",
    "Exit status: 0 clean complete traversal; 1 processing error; 2 usage error;\n",
    "             3 incomplete or anomalous traversal or unreadable last results section\n",
    "             (partial report printed), results of earlier parts are not checked;\n",
    "             4 seek entry whose visited parts are clean (state is still partial).",
);

/// Limits for the outputs that list events or movement. They bound memory for
/// crafted files at several times what the largest validated recording needs.
/// Omissions are printed.
const HISTORY_MAX_EVENTS: usize = 500_000;
const MAX_TRACK_POINTS: usize = 5_000_000;

#[derive(Default)]
struct Cli {
    options: Options,
    paths: Vec<PathBuf>,
    entities: Vec<EntityId>,
    players: Vec<PlayerSlot>,
    events: bool,
    timeline: bool,
    gameplay: bool,
    track_csv: Option<PathBuf>,
    max_track_points: Option<usize>,
    seek_entry: Option<u16>,
}

fn parse_entity(value: &str) -> Option<EntityId> {
    let id = if let Some((index, generation)) = value.split_once(':') {
        let index = index.parse::<u32>().ok().filter(|&i| i <= 0xF_FFFF)?;
        let generation = generation.parse::<u32>().ok().filter(|&g| g <= 0x3FF)?;
        index << 10 | generation
    } else if let Some(hex) = value.strip_prefix("0x") {
        u32::from_str_radix(hex, 16).ok()?
    } else {
        value.parse().ok()?
    };
    (id != 0).then_some(EntityId(id))
}

fn value(
    args: &mut dyn Iterator<Item = OsString>,
    what: &'static str,
) -> Result<String, &'static str> {
    args.next().and_then(|v| v.into_string().ok()).ok_or(what)
}

fn parse_args(args: impl Iterator<Item = OsString>) -> Result<Option<Cli>, &'static str> {
    let mut args = args;
    let mut cli = Cli::default();
    let mut positional = false;
    while let Some(arg) = args.next() {
        if !positional {
            let time = |s: String| s.parse::<u32>().ok();
            match arg.to_str() {
                Some("--help" | "-h") => return Ok(None),
                Some("--") => positional = true,
                Some("--at-ms") => cli.options.summary_times_ms.push(
                    time(value(&mut args, "--at-ms requires a value")?)
                        .ok_or("--at-ms requires an unsigned 32-bit millisecond value")?,
                ),
                Some("--world-at") => cli.options.snapshot_times_ms.push(
                    time(value(&mut args, "--world-at requires a value")?)
                        .ok_or("--world-at requires an unsigned 32-bit millisecond value")?,
                ),
                Some("--entity") => cli.entities.push(
                    parse_entity(&value(&mut args, "--entity requires a value")?)
                        .ok_or("--entity requires a nonzero full ECS ID")?,
                ),
                Some("--player") => cli.players.push(PlayerSlot(
                    value(&mut args, "--player requires a value")?
                        .parse::<u16>()
                        .ok()
                        .filter(|&s| s < 0x7ff)
                        .ok_or("--player requires a slot below 2047")?,
                )),
                Some("--events") => cli.events = true,
                Some("--timeline") => cli.timeline = true,
                Some("--gameplay") => cli.gameplay = true,
                Some("--seek-entry") => {
                    cli.seek_entry = Some(
                        value(&mut args, "--seek-entry requires a value")?
                            .parse::<u16>()
                            .map_err(|_| "--seek-entry requires a part number")?,
                    );
                }
                Some("--track-csv") => {
                    cli.track_csv = Some(PathBuf::from(value(
                        &mut args,
                        "--track-csv requires a path",
                    )?));
                }
                Some("--max-track-points") => {
                    cli.max_track_points = Some(
                        value(&mut args, "--max-track-points requires a value")?
                            .parse::<usize>()
                            .map_err(|_| "--max-track-points requires an unsigned count")?,
                    );
                }
                _ if arg.as_encoded_bytes().starts_with(b"-") => {
                    return Err("unrecognized option (use -- before a path starting with '-')");
                }
                _ => cli.paths.push(PathBuf::from(arg)),
            }
            continue;
        }
        cli.paths.push(PathBuf::from(arg));
    }
    if cli.paths.is_empty() {
        return Err("supply at least one replay part");
    }
    // Never truncate an existing file (in particular an input part, through
    // any alias or hard link). The CSV is also created with `create_new`.
    if cli.track_csv.as_ref().is_some_and(|csv| csv.exists()) {
        return Err("--track-csv destination already exists");
    }
    if cli.events || !cli.entities.is_empty() || !cli.players.is_empty() {
        cli.options.max_events = HISTORY_MAX_EVENTS;
    }
    if cli.timeline || cli.gameplay || !cli.players.is_empty() {
        cli.options.max_timeline_events = HISTORY_MAX_EVENTS;
    }
    if cli.track_csv.is_some() || !cli.entities.is_empty() {
        cli.options.max_track_points = cli.max_track_points.unwrap_or(MAX_TRACK_POINTS);
        if !cli.entities.is_empty() {
            cli.options.track_entities = Some(cli.entities.iter().copied().collect());
        }
    }
    Ok(Some(cli))
}

fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1)) {
        Ok(None) => match writeln!(io::stdout().lock(), "{USAGE}") {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => output_error(&error),
        },
        Ok(Some(cli)) => run(cli),
        Err(reason) => {
            eprintln!("wrpl-reconstruct: {reason}\n{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> ExitCode {
    let recording = match Recording::from_paths(&cli.paths, Limits::default()) {
        Ok(recording) => recording,
        Err(error) => {
            // An input that fails alike alone is named by its position. Its
            // path can be private.
            let kind = std::mem::discriminant(&error);
            let faulty = |path| {
                let alone = Recording::from_paths([path], Limits::default());
                alone.is_err_and(|e| std::mem::discriminant(&e) == kind)
            };
            let stage = match cli.paths.iter().position(faulty) {
                Some(i) => format!("opening input {} of {}", i + 1, cli.paths.len()),
                None => "opening recording".to_owned(),
            };
            return replay_error(&stage, &error.into());
        }
    };
    let report = match cli.seek_entry {
        None => reconstruct(&recording, cli.options.clone()),
        Some(part) => reconstruct_from_seek(&recording, part, cli.options.clone()),
    };
    let report = match report {
        Ok(report) => report,
        Err(error) => return replay_error("reconstructing recording", &error),
    };
    // Read in every mode: a file can be cut off after its packets.
    let results = report.final_results(&recording);
    let mut out = io::BufWriter::new(io::stdout().lock());
    let written = write_report(&mut out, &recording, &report)
        .and_then(|()| write_views(&mut out, &cli, &report))
        .and_then(|()| write_gameplay(&mut out, &cli, &report, &results))
        .and_then(|()| out.flush());
    if let Err(error) = written {
        return output_error(&error);
    }
    if let Some(path) = &cli.track_csv {
        let file = match File::create_new(path) {
            Ok(file) => file,
            Err(error) => return output_error(&error),
        };
        let mut csv = io::BufWriter::new(file);
        if let Err(error) = write_tracks_csv(&mut csv, &report.tracks).and_then(|()| csv.flush()) {
            // A partial file would look complete and block the next run.
            drop(csv);
            let _ = std::fs::remove_file(path);
            return output_error(&error);
        }
    }
    if let Err(error) = &results {
        eprintln!("wrpl-reconstruct: reading results: {error}");
        ExitCode::from(3)
    } else if report.is_clean() {
        ExitCode::SUCCESS
    } else if report.is_partial() && report.visited_stream_is_clean() {
        ExitCode::from(4)
    } else {
        ExitCode::from(3)
    }
}

fn output_error(error: &io::Error) -> ExitCode {
    eprintln!("wrpl-reconstruct: writing output: {}", error.kind());
    ExitCode::FAILURE
}

fn replay_error(stage: &str, error: &RecordingError) -> ExitCode {
    eprintln!("wrpl-reconstruct: {stage}: {error}");
    ExitCode::FAILURE
}

fn write_report(
    out: &mut impl Write,
    recording: &Recording<PathBuf>,
    report: &Report,
) -> io::Result<()> {
    let identity = recording.identity();
    let recorder = if identity.is_server() {
        "server"
    } else {
        "client"
    };
    writeln!(out, "format={:#X} recorder={recorder}", identity.version)?;
    match report.entry {
        Entry::Ordinary => writeln!(out, "entry=ordinary")?,
        Entry::Seek(seek) => writeln!(
            out,
            "entry=seek anchor_part={} anchor_ms={} unattached_statuses={} (partial: no entities, ECS registry, unit bindings or ground bases from before the entry)",
            seek.anchor_part,
            time_text(seek.time_ms),
            report.final_state.unattached.len(),
        )?,
    }

    let done = &report.completion;
    write!(out, "parts supplied=[")?;
    for (index, part) in recording.parts().enumerate() {
        if index != 0 {
            write!(out, ", ")?;
        }
        write!(out, "{}", part.part_number())?;
    }
    writeln!(
        out,
        "] visited={:?} unvisited_ordinary={:?}",
        done.visited_parts, done.unvisited_ordinary_parts,
    )?;
    writeln!(
        out,
        "seek_slots present={:?} missing={:?} (entered only by --seek-entry)",
        done.seek_anchors_present, done.seek_anchors_missing,
    )?;
    writeln!(
        out,
        "stream outcome={:?} clean={} packets={}",
        done.outcome,
        report.is_clean(),
        done.total_packets,
    )?;
    for gap in &report.part_gaps {
        writeln!(
            out,
            "missing parts between {} and {} (no identity continues)",
            gap.from_part, gap.to_part
        )?;
    }
    if report.is_partial() {
        writeln!(
            out,
            "seek visited_clean={} (partial state)",
            report.visited_stream_is_clean()
        )?;
    }

    let results_parts = recording.parts().filter(|part| part.has_results()).count();
    let terminal_results = if done.outcome == StreamOutcome::Completed {
        done.visited_parts
            .last()
            .and_then(|&number| recording.part(number))
            .map(|part| {
                if part.has_results() {
                    "present"
                } else {
                    "absent"
                }
            })
            .unwrap_or("unknown")
    } else {
        "unknown"
    };
    writeln!(
        out,
        "results_metadata header_parts={results_parts} ordinary_terminal={terminal_results} (presence only)",
    )?;

    for sample in &report.summaries {
        write!(
            out,
            "sample at_ms={} status={:?}",
            sample.requested_ms, sample.status,
        )?;
        if let Some(state) = &sample.state {
            write_summary(out, state)?;
        } else {
            writeln!(out, " state=unavailable")?;
        }
    }
    write!(out, "final")?;
    write_summary(out, &report.final_state.summary)?;

    writeln!(
        out,
        "diagnostics metric_kinds={} issue_kinds={} retained_events={} omitted_events={}",
        report.coverage.metrics.len(),
        report.coverage.issues.len(),
        report.events.len(),
        report.coverage.omitted_events,
    )?;
    for (metric, count) in &report.coverage.metrics {
        writeln!(out, "metric {metric:?} count={count}")?;
    }
    for (issue, detail) in &report.coverage.issues {
        writeln!(
            out,
            "issue {issue:?} count={} first=part:{}:packet:{}",
            detail.count, detail.first.part_number, detail.first.packet_index_in_part,
        )?;
    }
    let mut boundaries = BTreeMap::new();
    for anomaly in &done.anomalies {
        *boundaries.entry(boundary_kind(anomaly)).or_insert(0_u64) += 1;
    }
    for (kind, count) in boundaries {
        writeln!(out, "boundary {kind} retained_count={count}")?;
    }
    writeln!(out, "boundary omitted={}", done.omitted_anomalies)
}

fn write_summary(out: &mut impl Write, state: &Summary) -> io::Result<()> {
    match state.scope {
        StateScope::FromStart => {}
        StateScope::SinceSeekEntry { anchor_part } => {
            write!(out, " scope=since_seek_part:{anchor_part}")?;
        }
        StateScope::SinceMissingPart { part } => {
            write!(out, " scope=since_part_after_missing:{part}")?;
        }
        other => write!(out, " scope={other:?}")?,
    }
    write!(out, " through_ms=")?;
    match state.through_ms {
        Some(ms) => write!(out, "{ms}")?,
        None => write!(out, "none")?,
    }
    writeln!(
        out,
        " entities={} vehicles={} player_slots={} associations(resolved={} unresolved={}) current_claims(superseded={} unreferenced={} conflicting={}) lifecycle(alive={} dead={} no_state={}) motion(aircraft={} ground={} absent={})",
        state.live_entities,
        state.live_vehicles,
        state.player_slots,
        state.resolved_associations,
        state.unresolved_associations,
        state.superseded_current_claims,
        state.unreferenced_current_claims,
        state.conflicting_current_claims,
        state.vehicles_alive,
        state.vehicles_dead,
        state.vehicles_without_state,
        state.vehicles_with_aircraft,
        state.vehicles_with_ground,
        state.vehicles_without_motion,
    )
}

fn boundary_kind(anomaly: &BoundaryAnomaly) -> &'static str {
    match anomaly {
        BoundaryAnomaly::PacketAfterBoundary { .. } => "PacketAfterBoundary",
        BoundaryAnomaly::MultipleBoundaries { .. } => "MultipleBoundaries",
        BoundaryAnomaly::UnexpectedContinuationTarget { .. } => "UnexpectedContinuationTarget",
        BoundaryAnomaly::ContinuationCycle { .. } => "ContinuationCycle",
        BoundaryAnomaly::TimestampRegression { .. } => "TimestampRegression",
        BoundaryAnomaly::BoundaryTimestampMismatch { .. } => "BoundaryTimestampMismatch",
        BoundaryAnomaly::MissingExplicitTimestampAtBoundary { .. } => {
            "MissingExplicitTimestampAtBoundary"
        }
        BoundaryAnomaly::UnvisitedOrdinaryParts { .. } => "UnvisitedOrdinaryParts",
        BoundaryAnomaly::UnknownPacketKind { .. } => "UnknownPacketKind",
    }
}

fn time_text(ms: Option<u32>) -> String {
    ms.map_or_else(|| "none".to_owned(), |t| t.to_string())
}

fn entity_text(id: EntityId) -> String {
    format!("{}:{}", id.index(), id.generation())
}

fn freshness_text(freshness: Freshness) -> String {
    match freshness {
        Freshness::AtCutoff => "at_cutoff".to_owned(),
        Freshness::LastKnown { age_ms } => format!("last_known(age_ms={age_ms})"),
        Freshness::Untimed => "untimed".to_owned(),
    }
}

fn provenance_text(p: Provenance) -> &'static str {
    match p {
        Provenance::Observed => "observed",
        Provenance::Reconstructed => "reconstructed",
    }
}

fn carrier_text(motion: &Motion) -> &'static str {
    match motion {
        Motion::Aircraft(_) => "aircraft",
        Motion::Ground(g) => match g.source {
            GroundSource::F074 => "f074",
            GroundSource::F073 => "f073",
        },
    }
}

fn frame_text(frame: PositionFrame) -> &'static str {
    match frame {
        PositionFrame::Absolute => "absolute",
        PositionFrame::DatumRelativeHeight => "datum_relative_height",
    }
}

fn write_motion(out: &mut impl Write, cutoff: u32, o: Observation<Motion>) -> io::Result<()> {
    let pose = o.value.pose();
    let [x, y, z] = pose.position;
    write!(
        out,
        " {}=({x:.1},{y:.1},{z:.1};{};{};{};at_ms={})",
        carrier_text(&o.value),
        frame_text(pose.frame),
        provenance_text(o.provenance),
        freshness_text(o.freshness(cutoff)),
        time_text(o.time_ms()),
    )
}

fn write_vehicle(out: &mut impl Write, cutoff: u32, v: &Vehicle) -> io::Result<()> {
    write!(
        out,
        " type={} index={} owner={} owner_current={}",
        v.unit_type.map_or("?".to_owned(), |t| t.value.to_string()),
        v.unit_index
            .map_or("?".to_owned(), |i| i.value.get().to_string()),
        v.owner_slot.map_or("?".to_owned(), |o| o.value.to_string()),
        v.is_owner_current
            .map_or("?".to_owned(), |o| o.value.to_string()),
    )?;
    match v.state {
        Some(o) => write!(
            out,
            " state={:?}({})",
            o.value,
            freshness_text(o.freshness(cutoff))
        )?,
        None => write!(out, " state=unavailable")?,
    }
    for motion in v.motion() {
        write_motion(out, cutoff, motion)?;
    }
    Ok(())
}

fn write_world(out: &mut impl Write, cutoff: u32, state: &WorldState) -> io::Result<()> {
    for entity in &state.entities {
        write!(
            out,
            "  entity {} created_ms={}",
            entity.episode,
            time_text(wrpl_reconstruct::replay_time(entity.created)),
        )?;
        if let Some(v) = &entity.vehicle {
            write_vehicle(out, cutoff, v)?;
            if let Some(claim) = entity.current_claim {
                write!(out, " claim={claim:?}")?;
            }
        }
        writeln!(out)?;
    }
    for p in &state.players {
        writeln!(
            out,
            "  player slot={} ref={} ref_at_ms={} association={}",
            p.slot.0,
            entity_text(p.owned_unit.value),
            time_text(p.owned_unit.time_ms()),
            association_text(p.association),
        )?;
    }
    for u in &state.unattached {
        writeln!(
            out,
            "  unattached {} episode={} state={:?}({})",
            entity_text(u.entity),
            u.episode.map_or("none".to_owned(), |e| e.to_string()),
            u.state.value,
            freshness_text(u.state.freshness(cutoff)),
        )?;
    }
    Ok(())
}

fn association_text(association: Association) -> String {
    match association {
        Association::Cleared => "cleared".to_owned(),
        Association::Resolved(e) => format!("resolved({e})"),
        Association::Unresolved(gap) => format!("unresolved({gap:?})"),
    }
}

fn event_text(e: &Event) -> String {
    format!(
        "time_ms={} packet={} part={} {} {}",
        time_text(e.time_ms()),
        e.at.stream_packet_index,
        e.at.part_number,
        provenance_text(e.provenance),
        kind_text(e.value),
    )
}

fn kind_text(kind: EventKind) -> String {
    match kind {
        EventKind::EntityCreated(ep) => format!("EntityCreated {ep}"),
        EventKind::EntityRemoved(ep) => format!("EntityRemoved {ep}"),
        EventKind::VehicleIdentified(ep) => format!("VehicleIdentified {ep}"),
        EventKind::UnitIndexChanged { episode, index } => format!(
            "UnitIndexChanged {episode} index={}",
            index.map_or("none".to_owned(), |i| i.get().to_string())
        ),
        EventKind::OwnerClaimChanged {
            episode,
            owner_slot,
            current,
        } => format!("OwnerClaimChanged {episode} owner={owner_slot:?} current={current:?}"),
        EventKind::OwnedUnitObserved {
            slot,
            entity,
            episode,
        } => format!(
            "OwnedUnitObserved slot={} ref={} episode={}",
            slot.0,
            entity_text(entity),
            episode.map_or("unresolved".to_owned(), |e| e.to_string())
        ),
        EventKind::OwnedUnitBound { slot, episode } => {
            format!("OwnedUnitBound slot={} {episode}", slot.0)
        }
        EventKind::UnitStatusObserved { episode, state } => {
            format!("UnitStatusObserved {episode} state={}", state.wire())
        }
        EventKind::VehicleDied { episode, state } => {
            format!("VehicleDied {episode} state={state:?}")
        }
        EventKind::VehicleRevived { episode, state } => {
            format!("VehicleRevived {episode} state={state:?}")
        }
        EventKind::VehicleRemoved { episode, state } => {
            format!("VehicleRemoved {episode} last_state={state:?}")
        }
        other => format!("{other:?}"),
    }
}

fn write_track_summary(out: &mut impl Write, track: &Track) -> io::Result<()> {
    let mut carriers = BTreeMap::new();
    for p in &track.points {
        *carriers.entry(carrier_text(&p.motion)).or_insert(0_u64) += 1;
    }
    let first = track.points.first().and_then(|p| p.time_ms());
    let last = track.points.last().and_then(|p| p.time_ms());
    writeln!(
        out,
        "  track {} points={} carriers={carriers:?} first_ms={} last_ms={}",
        track.episode,
        track.points.len(),
        time_text(first),
        time_text(last),
    )
}

fn write_views(out: &mut impl Write, cli: &Cli, report: &Report) -> io::Result<()> {
    for snapshot in &report.snapshots {
        write!(
            out,
            "world at_ms={} status={:?}",
            snapshot.requested_ms, snapshot.status
        )?;
        match &snapshot.state {
            Some(state) => {
                write_summary(out, &state.summary)?;
                write_world(out, snapshot.requested_ms, state)?;
            }
            None => writeln!(out, " state=unavailable")?,
        }
    }
    for &id in &cli.entities {
        writeln!(out, "entity {} history", entity_text(id))?;
        for event in report.entity_history(id) {
            writeln!(out, "  {}", event_text(event))?;
        }
        for track in report.tracks_of(id) {
            write_track_summary(out, track)?;
        }
    }
    for &slot in &cli.players {
        writeln!(out, "player slot={} history", slot.0)?;
        for event in report.player_history(slot) {
            writeln!(out, "  {}", event_text(event))?;
        }
    }
    if cli.events {
        for event in &report.events {
            writeln!(out, "event {}", event_text(event))?;
        }
    }
    if cli.options.max_track_points > 0 {
        writeln!(
            out,
            "tracks episodes={} points={} omitted_points={}",
            report.tracks.len(),
            report.tracks.iter().map(|t| t.points.len()).sum::<usize>(),
            report.coverage.omitted_track_points,
        )?;
    }
    Ok(())
}

fn write_tracks_csv(out: &mut impl Write, tracks: &[Track]) -> io::Result<()> {
    writeln!(
        out,
        "entity_index,entity_generation,episode_first_packet,stream_packet,part,packet_in_part,\
time_ms,time_origin,provenance,unit_index,carrier,position_frame,x,y,z,qx,qy,qz,qw,vx,vy,vz,\
mission_seconds,unit_version"
    )?;
    for track in tracks {
        for p in &track.points {
            let pose = p.motion.pose();
            let (carrier, frame) = (carrier_text(&p.motion), frame_text(pose.frame));
            let [x, y, z] = pose.position;
            let [qx, qy, qz, qw] = pose.orientation;
            let [vx, vy, vz] = pose.velocity;
            let (mission, version) = match &p.motion {
                Motion::Ground(g) => (g.mission_seconds.to_string(), g.unit_version.to_string()),
                Motion::Aircraft(_) => (String::new(), String::new()),
            };
            writeln!(
                out,
                "{},{},{},{},{},{},{},{:?},{},{},{carrier},{frame},{x},{y},{z},{qx},{qy},{qz},{qw},{vx},{vy},{vz},{mission},{version}",
                track.episode.entity.index(),
                track.episode.entity.generation(),
                track.episode.first_packet,
                p.at.stream_packet_index,
                p.at.part_number,
                p.at.packet_index_in_part,
                time_text(p.time_ms()),
                p.at.timestamp_origin,
                provenance_text(p.provenance),
                p.unit_index.get(),
            )?;
        }
    }
    Ok(())
}

fn slot_text(raw: Option<i32>) -> String {
    raw.map_or("absent".to_owned(), |v| v.to_string())
}

fn owner_text(owner: Option<i32>) -> String {
    owner.map_or(String::new(), |o| format!(",owner_claim={o}"))
}

fn unit_target_text(target: Option<UnitTarget>) -> String {
    let Some(t) = target else {
        return "absent".to_owned();
    };
    let what = match t.resolved {
        Ok(e) => e.to_string(),
        Err(gap) => format!("{gap:?}"),
    };
    format!("{what}(raw={:#06x}{})", t.raw, owner_text(t.owner_slot))
}

fn entity_target_text(t: EntityTarget) -> String {
    let what = match t.resolved {
        Ok(e) => e.to_string(),
        Err(gap) => format!("{}({gap:?})", entity_text(t.entity)),
    };
    match t.owner_slot {
        Some(o) => format!("{what}(owner_claim={o})"),
        None => what,
    }
}

fn gameplay_text(e: &GameplayEvent) -> String {
    let what = match &e.kind {
        GameplayKind::Kill(k) => format!(
            "Kill credited_slot={} offender={} victim={} victim_slot_hint={} projectile_kind={} death_reason={}",
            slot_text(k.offender_player),
            unit_target_text(k.offender),
            unit_target_text(k.victim),
            slot_text(k.victim_player_hint),
            k.projectile_kind
                .map_or("absent".to_owned(), |v| v.to_string()),
            slot_text(k.death_reason),
        ),
        GameplayKind::Award(a) => format!(
            "Award slot={} key={} stage={} wp={} exp={}",
            slot_text(a.player),
            a.award
                .as_deref()
                .map_or("absent".to_owned(), |k| String::from_utf8_lossy(k)
                    .escape_debug()
                    .to_string()),
            slot_text(a.stage),
            slot_text(a.wp),
            slot_text(a.exp),
        ),
        GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => format!(
            "{} victim={} credited_slot={} offender={}",
            if matches!(e.kind, GameplayKind::SevereDamage(_)) {
                "SevereDamage"
            } else {
                "CriticalDamage"
            },
            unit_target_text(d.victim),
            slot_text(d.offender_player),
            unit_target_text(d.offender),
        ),
        GameplayKind::Hit(h) => {
            let detail = h.detail.map_or(" detail=undecoded".to_owned(), |d| {
                format!(
                    " mission_s={:.3} parts={} reduced={} zeroed={}",
                    d.mission_seconds, d.part_count, d.parts_reduced, d.parts_zeroed
                )
            });
            format!(
                "Hit victim={} offender={} spawner={}{detail}",
                entity_target_text(h.victim),
                unit_target_text(h.offender),
                unit_target_text(h.spawner),
            )
        }
        GameplayKind::ClientHit(c) => {
            let detail = c.detail.map_or(" detail=undecoded".to_owned(), |d| {
                format!(
                    " role={:?} mission_s={:.3} parts={} reduced={} zeroed={} (exact HP)",
                    d.role, d.mission_seconds, d.part_count, d.parts_reduced, d.parts_zeroed
                )
            });
            format!(
                "ClientHit recipient={}{detail}",
                entity_target_text(c.recipient)
            )
        }
        GameplayKind::PartKilled {
            target,
            part_id,
            global_part_id,
        } => format!(
            "PartKilled {} part={part_id} global_part={global_part_id}",
            entity_target_text(*target)
        ),
        GameplayKind::PartRestored {
            target,
            part_id,
            global_part_id,
            target_relative_hp,
        } => format!(
            "PartRestored {} part={part_id} global_part={global_part_id} target_hp={target_relative_hp}",
            entity_target_text(*target)
        ),
        GameplayKind::UnitDead { target } => format!("UnitDead {}", entity_target_text(*target)),
        GameplayKind::UnitRespawned(r) => format!(
            "UnitRespawned {} in_air={} spawn_base={} spawn_area={}",
            entity_target_text(r.target),
            r.in_air.map_or("absent".to_owned(), |v| v.to_string()),
            slot_text(r.spawn_base),
            slot_text(r.spawn_area),
        ),
        // Names and chat are private. Only the library returns them.
        GameplayKind::Chat(c) => format!("Chat code={} text_bytes={}", c.code, c.text.len()),
        GameplayKind::PlayerIdentified { slot, replaced, .. } => {
            format!("PlayerIdentified slot={} replaced={replaced}", slot.0)
        }
        GameplayKind::DamageChanged(d) => format!(
            "DamageChanged {} version={} parts={} lowered={} raised={} zeroed={} left_zero={} state_changed={}",
            entity_target_text(d.target),
            d.unit_version,
            d.part_count,
            d.lowered,
            d.raised,
            d.zeroed,
            d.left_zero,
            d.state_changed,
        ),
        GameplayKind::StatChanged {
            slot,
            stat,
            before,
            after,
        } => format!("StatChanged slot={} {stat:?} {before}->{after}", slot.0),
        GameplayKind::Lifecycle { event, owner_slot } => {
            format!("{}{}", kind_text(*event), owner_text(*owner_slot))
        }
        // Not printed in full, because a new kind could hold private text.
        other => kind_name(other).to_owned(),
    };
    let repeat = e
        .repeat_of
        .map_or(String::new(), |p| format!(" repeat_of_packet={p}"));
    format!(
        "time_ms={} packet={} part={} {}{repeat} {what}",
        time_text(e.time_ms()),
        e.at.stream_packet_index,
        e.at.part_number,
        provenance_text(e.provenance),
    )
}

fn kind_name(kind: &GameplayKind) -> &'static str {
    match kind {
        GameplayKind::Kill(_) => "Kill",
        GameplayKind::Award(_) => "Award",
        GameplayKind::SevereDamage(_) => "SevereDamage",
        GameplayKind::CriticalDamage(_) => "CriticalDamage",
        GameplayKind::Hit(_) => "Hit",
        GameplayKind::ClientHit(_) => "ClientHit",
        GameplayKind::PartKilled { .. } => "PartKilled",
        GameplayKind::PartRestored { .. } => "PartRestored",
        GameplayKind::UnitDead { .. } => "UnitDead",
        GameplayKind::UnitRespawned(_) => "UnitRespawned",
        GameplayKind::Chat(_) => "Chat",
        GameplayKind::PlayerIdentified { .. } => "PlayerIdentified",
        GameplayKind::DamageChanged(_) => "DamageChanged",
        GameplayKind::StatChanged { .. } => "StatChanged",
        GameplayKind::Lifecycle { event, .. } => match event {
            EventKind::VehicleIdentified(_) => "VehicleIdentified",
            EventKind::UnitStatusObserved { .. } => "UnitStatusObserved",
            EventKind::VehicleDied { .. } => "VehicleDied",
            EventKind::VehicleRevived { .. } => "VehicleRevived",
            EventKind::VehicleRemoved { .. } => "VehicleRemoved",
            EventKind::OwnedUnitObserved { .. } => "OwnedUnitObserved",
            EventKind::OwnedUnitBound { .. } => "OwnedUnitBound",
            EventKind::OwnerClaimChanged { .. } => "OwnerClaimChanged",
            _ => "Lifecycle",
        },
        _ => "Other",
    }
}

fn write_gameplay(
    out: &mut impl Write,
    cli: &Cli,
    report: &Report,
    results: &Result<Option<FinalResults>, RecordingError>,
) -> io::Result<()> {
    let Some(timeline) = &report.timeline else {
        return Ok(());
    };
    if cli.timeline {
        for e in &timeline.events {
            writeln!(out, "gameplay {}", gameplay_text(e))?;
        }
    }
    for &slot in &cli.players {
        writeln!(out, "player slot={} gameplay", slot.0)?;
        for e in timeline.player_history(slot) {
            writeln!(out, "  {}", gameplay_text(e))?;
        }
    }
    if report.is_partial() {
        writeln!(
            out,
            "gameplay scope=partial (seek entry: no unit bindings, statistics or damage baselines from before the entry)"
        )?;
    }
    writeln!(
        out,
        "gameplay entries={} omitted={} repeats={}",
        timeline.events.len(),
        timeline.omitted_events,
        timeline
            .events
            .iter()
            .filter(|e| e.repeat_of.is_some())
            .count(),
    )?;
    let mut kinds = BTreeMap::<(&str, &str), (u64, u64)>::new();
    if cli.gameplay {
        for e in &timeline.events {
            let entry = kinds
                .entry((kind_name(&e.kind), provenance_text(e.provenance)))
                .or_default();
            entry.0 += 1;
            entry.1 += u64::from(e.repeat_of.is_some());
        }
    }
    for ((kind, provenance), (count, repeats)) in &kinds {
        writeln!(
            out,
            "gameplay kind {kind} {provenance} count={count} repeats={repeats}"
        )?;
    }
    for (issue, count) in &timeline.issues {
        writeln!(out, "gameplay issue {issue:?} count={count}")?;
    }
    if !cli.gameplay {
        return Ok(());
    }
    // Damage and vehicle summaries count first observations only.
    let first = || timeline.events.iter().filter(|e| e.repeat_of.is_none());
    let (mut hits, mut reduced, mut zeroed) = (0_u64, 0_u64, 0_u64);
    let (mut lowered, mut changed_zero) = (0_u64, 0_u64);
    let mut damaged = std::collections::BTreeSet::new();
    for e in first() {
        match &e.kind {
            GameplayKind::Hit(h) => {
                hits += 1;
                if let Some(d) = h.detail {
                    reduced += u64::from(d.parts_reduced);
                    zeroed += u64::from(d.parts_zeroed);
                }
            }
            GameplayKind::DamageChanged(d) => {
                lowered += u64::from(d.lowered);
                changed_zero += u64::from(d.zeroed);
                if let Ok(ep) = d.target.resolved {
                    damaged.insert(ep);
                }
            }
            _ => {}
        }
    }
    let count = |name: &str| {
        let named = kinds.iter().filter(|((kind, _), _)| *kind == name);
        named.map(|(_, (n, repeats))| n - repeats).sum::<u64>()
    };
    let mut stated = std::collections::BTreeSet::new();
    let first_dead = timeline.events.iter().filter(|e| match e.kind {
        GameplayKind::Lifecycle {
            event: EventKind::UnitStatusObserved { episode, state },
            ..
        } => stated.insert(episode) && state.is_dead(),
        _ => false,
    });
    let first_dead = first_dead.count();
    writeln!(
        out,
        "gameplay damage hits={hits} hit_parts_reduced={reduced} hit_parts_zeroed={zeroed} part_kills={} part_restores={} compact_parts_lowered={lowered} compact_parts_zeroed={changed_zero} episodes_with_compact_changes={} (first observations; grades, not exact HP)",
        count("PartKilled"),
        count("PartRestored"),
        damaged.len(),
    )?;
    writeln!(
        out,
        "gameplay vehicles identified={} died={} first_observed_dead={} revived={} removed={} unit_dead_notices={} kills={} (separate observations, not linked)",
        count("VehicleIdentified"),
        count("VehicleDied"),
        first_dead,
        count("VehicleRevived"),
        count("VehicleRemoved"),
        count("UnitDead"),
        count("Kill"),
    )?;
    // The results row of each player record.
    let mut row_of = vec![None; timeline.players.len()];
    match results {
        Err(_) => writeln!(out, "gameplay results unreadable")?,
        Ok(Some(results)) => {
            let rows = &results.rows;
            let joined = results.join(timeline);
            for (row, &player) in rows.iter().zip(&joined).rev() {
                if let Some(player) = player {
                    row_of[player] = Some(row);
                }
            }
            let terminal = results.is_final;
            writeln!(
                out,
                "gameplay results part={} terminal={terminal} rows={} joined={} (by account; displaced slots included{})",
                results.part,
                rows.len(),
                joined.iter().filter(|j| j.is_some()).count(),
                if terminal {
                    ""
                } else {
                    "; non-terminal results are an earlier snapshot, later statistic changes are not in them"
                },
            )?;
            if results.omitted_rows > 0 {
                writeln!(
                    out,
                    "gameplay results rows_omitted={}",
                    results.omitted_rows
                )?;
            }
        }
        Ok(None) => writeln!(out, "gameplay results absent")?,
    }
    // Messages per slot: credited kills, kills of owned vehicles and awards.
    let mut messages = BTreeMap::<i32, [u64; 3]>::new();
    for e in first() {
        let counted = match &e.kind {
            GameplayKind::Kill(k) => {
                let owner = k.victim.and_then(|v| v.owner_slot);
                [(0, k.offender_player), (1, owner)]
            }
            GameplayKind::Award(a) => [(2, a.player), (2, None)],
            _ => continue,
        };
        for (what, slot) in counted {
            if let Some(slot) = slot {
                messages.entry(slot).or_default()[what] += 1;
            }
        }
    }
    let mut records = BTreeMap::<PlayerSlot, usize>::new();
    for player in &timeline.players {
        *records.entry(player.slot).or_default() += 1;
    }
    for (player, row) in timeline.players.iter().zip(row_of) {
        write!(
            out,
            "player slot={} team={}{}",
            player.slot.0,
            player.team.map_or("unknown".to_owned(), |t| t.to_string()),
            if player.displaced { " displaced" } else { "" },
        )?;
        for (stat, value) in &player.stats {
            write!(out, " {stat:?}={value}")?;
        }
        writeln!(out)?;
        if !player.displaced && records.get(&player.slot) == Some(&1) {
            let slot = i32::from(player.slot.0);
            let [kills, victims, awards] = messages.get(&slot).copied().unwrap_or_default();
            writeln!(
                out,
                "  messages kills_credited={kills} kills_of_owned_vehicles={victims} awards={awards} (message counts, not results counters)"
            )?;
        }
        match row {
            None => writeln!(out, "  results unjoined")?,
            Some(row) => {
                let mut equal = 0;
                let mut differ = Vec::new();
                for (stat, &value) in &row.values {
                    match player.stats.get(stat) {
                        Some(&v) if v == value => equal += 1,
                        Some(&v) => differ.push(format!("{stat:?}(reflected={v},results={value})")),
                        None => differ.push(format!("{stat:?}(reflected=absent,results={value})")),
                    }
                }
                writeln!(
                    out,
                    "  results equal={equal} differ={}",
                    if differ.is_empty() {
                        "none".to_owned()
                    } else {
                        differ.join(" ")
                    }
                )?;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> impl Iterator<Item = OsString> {
        list.iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
            .into_iter()
    }

    /// A fresh directory created exclusively for one test.
    fn exclusive_dir() -> PathBuf {
        let base = std::env::temp_dir();
        for n in 0.. {
            let dir = base.join(format!("wrpl-reconstruct-cli-{}-{n}", std::process::id()));
            match std::fs::create_dir(&dir) {
                Ok(()) => return dir,
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => panic!("creating a test directory: {error}"),
            }
        }
        unreachable!()
    }

    #[test]
    fn csv_output_never_replaces_an_existing_file() {
        let dir = exclusive_dir();
        let part = dir.join("0000.wrpl");
        std::fs::write(&part, b"input").unwrap();
        let part_text = part.to_str().unwrap();
        let alias = dir.join(".").join("0000.wrpl");
        assert!(parse_args(args(&["--track-csv", alias.to_str().unwrap(), part_text])).is_err());
        // Where the filesystem supports hard links, a link to an input is refused too.
        let link = dir.join("hard.csv");
        let linked = std::fs::hard_link(&part, &link).is_ok();
        if linked {
            assert!(parse_args(args(&["--track-csv", link.to_str().unwrap(), part_text])).is_err());
        }
        let out = dir.join("motion.csv");
        let cli = parse_args(args(&["--track-csv", out.to_str().unwrap(), part_text]))
            .unwrap()
            .unwrap();
        assert!(cli.options.max_track_points > 0 && cli.options.track_entities.is_none());
        assert_eq!(std::fs::read(&part).unwrap(), b"input");
        if linked {
            std::fs::remove_file(&link).unwrap();
        }
        std::fs::remove_file(&part).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn entity_ids_accept_decimal_hex_and_index_generation() {
        assert_eq!(parse_entity("1025"), Some(EntityId(1025)));
        assert_eq!(parse_entity("0x401"), Some(EntityId(1025)));
        assert_eq!(parse_entity("1:1"), Some(EntityId(1025)));
        assert_eq!(parse_entity("1:1024"), None);
        assert_eq!(parse_entity("0"), None);
        assert_eq!(parse_entity("0:0"), None);
    }
}
