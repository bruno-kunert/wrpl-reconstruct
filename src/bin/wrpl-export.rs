//! Exports a recording as JSON Lines and CSV files with a manifest.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::process::ExitCode;

use wrpl_reconstruct::export::{Collection, ExportError, ExportOptions, Exporter, Written};
use wrpl_reconstruct::{PlayerSlot, reconstruct};

#[path = "../cli.rs"]
mod cli;
use cli::{open, parse_entity, replay_error, value};

const USAGE: &str = "\
Usage: wrpl-export [options] [--] OUT_DIR PART.wrpl...
Writes a new directory with one file per collection and manifest.json.
Supply all parts of one recording in any order. Times are packet-clock milliseconds.
  --only NAMES     these collections, separated by commas
  --all            also movement, turret_angles, views, sensor_targets,
                   vehicle_states and projectile_samples, which can be large
  --csv            CSV instead of JSON Lines for collections with flat rows
  --at MS          state at this time (repeatable), in the sample files
  --every MS       state at regular times, up to the end of the recording
  --from MS        start of --every (default 0)
  --to MS          end of --every
  --vehicle ID     only what concerns this full ECS ID, INDEX:GENERATION (repeatable)
  --player SLOT    only what concerns the players of this slot (repeatable)
  --names          include recorded player names
  --chat           include chat text
  --max-mib N      limit for all files together (default 8192)
  --retain-mib N   limit for what is kept of the recording in memory (default 1024).
                   What does not fit is left out and named in the manifest
Collections: ";

const EXIT: &str = "
Exit status: 0 complete export of a clean recording; 1 error, nothing is written;
             2 usage error; 3 written, but the recording is incomplete or anomalous
             or a limit was reached (see manifest.json).";

struct Cli {
    options: ExportOptions,
    max_retained_bytes: Option<usize>,
    out: PathBuf,
    parts: Vec<PathBuf>,
}

fn parse_args(mut args: impl Iterator<Item = OsString>) -> Result<Option<Cli>, &'static str> {
    let mut options = ExportOptions::default();
    let mut only = None::<BTreeSet<Collection>>;
    let mut max_retained_bytes = None;
    let (mut all, mut range) = (false, false);
    let mut paths = Vec::new();
    let mut positional = false;
    while let Some(arg) = args.next() {
        if positional {
            paths.push(PathBuf::from(arg));
            continue;
        }
        let mut time = |what| -> Result<u32, &'static str> {
            value(&mut args, what)?.parse().map_err(|_| what)
        };
        match arg.to_str() {
            Some("--help" | "-h") => return Ok(None),
            Some("--") => positional = true,
            Some("--only") => {
                let names = value(&mut args, "--only requires names of collections")?;
                let names = names.split(',').map(str::parse::<Collection>);
                let names: Result<BTreeSet<_>, _> = names.collect();
                let names = names.map_err(|_| "--only names an unknown collection")?;
                only.get_or_insert_default().extend(names);
            }
            Some("--all") => all = true,
            Some("--csv") => options.csv = true,
            Some("--names") => options.names = true,
            Some("--chat") => options.chat = true,
            Some("--at") => options.samples.at.push(time("--at requires milliseconds")?),
            Some("--every") => {
                let what = "--every requires milliseconds above 0";
                options.samples.every = Some(NonZeroU32::new(time(what)?).ok_or(what)?);
            }
            Some("--from") => {
                options.samples.from = time("--from requires milliseconds")?;
                range = true;
            }
            Some("--to") => {
                options.samples.to = Some(time("--to requires milliseconds")?);
                range = true;
            }
            Some("--vehicle") => {
                let what = "--vehicle requires a full ECS ID";
                let id = parse_entity(&value(&mut args, what)?).ok_or(what)?;
                options.vehicles.insert(id);
            }
            Some("--player") => {
                let what = "--player requires a slot below 2047";
                let slot = value(&mut args, what)?.parse::<u16>().ok();
                let slot = slot.filter(|&slot| slot < 0x7ff).ok_or(what)?;
                options.players.insert(PlayerSlot(slot));
            }
            Some("--max-mib") => {
                let what = "--max-mib requires a number";
                let mib = value(&mut args, what)?.parse::<u64>().ok();
                options.max_bytes = mib.and_then(|mib| mib.checked_mul(1 << 20)).ok_or(what)?;
            }
            Some("--retain-mib") => {
                let what = "--retain-mib requires a number";
                let mib = value(&mut args, what)?.parse::<usize>().ok();
                let bytes = mib.and_then(|mib| mib.checked_mul(1 << 20));
                max_retained_bytes = Some(bytes.ok_or(what)?);
            }
            _ if arg.as_encoded_bytes().starts_with(b"-") => {
                return Err("unrecognized option (use -- before a path starting with '-')");
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    let is_sampled = !options.samples.is_empty();
    if range && options.samples.every.is_none() {
        return Err("--from and --to need --every");
    }
    if options
        .samples
        .to
        .is_some_and(|to| to < options.samples.from)
    {
        return Err("--to is before --from");
    }
    match only {
        Some(_) if all => return Err("--only and --all exclude each other"),
        Some(only) => options.collections = only,
        None if all => {
            let single = Collection::ALL.iter().copied().filter(|c| !c.is_sampled());
            options.collections = single.collect();
        }
        None => {}
    }
    let names_samples = options.collections.iter().any(|c| c.is_sampled());
    if names_samples && !is_sampled {
        return Err("sample collections need --at or --every");
    }
    if is_sampled && !names_samples {
        let sampled = Collection::ALL.iter().copied().filter(|c| c.is_sampled());
        options.collections.extend(sampled);
    }
    if paths.len() < 2 {
        return Err("supply an output directory and at least one replay part");
    }
    let parts = paths.split_off(1);
    let out = paths.remove(0);
    Ok(Some(Cli {
        options,
        max_retained_bytes,
        out,
        parts,
    }))
}

fn main() -> ExitCode {
    match parse_args(std::env::args_os().skip(1)) {
        Ok(None) => {
            let names: Vec<_> = Collection::ALL.iter().map(|c| c.name()).collect();
            let names = names.join(", ");
            match writeln!(io::stdout().lock(), "{USAGE}{names}{EXIT}") {
                Ok(()) => ExitCode::SUCCESS,
                Err(error) => failed(&error.into()),
            }
        }
        Ok(Some(cli)) => run(&cli),
        Err(reason) => {
            eprintln!("wrpl-export: {reason}, see --help");
            ExitCode::from(2)
        }
    }
}

fn run(cli: &Cli) -> ExitCode {
    // Before a pass that can take seconds. The export checks again.
    if cli.out.symlink_metadata().is_ok() {
        return failed(&ExportError::Exists);
    }
    let recording = match open(&cli.parts) {
        Ok(recording) => recording,
        Err(code) => return code,
    };
    let mut keep = cli.options.reconstruction();
    if let Some(bytes) = cli.max_retained_bytes {
        keep.max_retained_bytes = bytes;
    }
    let report = match reconstruct(&recording, keep) {
        Ok(report) => report,
        Err(error) => return replay_error("reconstructing recording", &error),
    };
    let combat = report.combat();
    let exporter = Exporter::new(&recording, &combat, &cli.options);
    let written = match exporter.and_then(|exporter| exporter.write_dir(&cli.out)) {
        Ok(written) => written,
        Err(error) => return failed(&error),
    };
    if let Err(error) = print(&written) {
        // The export itself is whole.
        eprintln!("wrpl-export: printing the summary: {}", error.kind());
    }
    match written.complete && report.is_clean() {
        true => ExitCode::SUCCESS,
        false => ExitCode::from(3),
    }
}

fn failed(error: &ExportError) -> ExitCode {
    eprintln!("wrpl-export: {error}");
    ExitCode::FAILURE
}

fn print(written: &Written) -> io::Result<()> {
    let mut out = io::stdout().lock();
    for file in &written.files {
        let truncated = if file.truncated { " truncated" } else { "" };
        writeln!(
            out,
            "{} records={} bytes={}{truncated}",
            file.file, file.records, file.bytes
        )?;
    }
    writeln!(out, "complete={}", written.complete)
}
