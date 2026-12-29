//! What both binaries share. Errors never name a path, because it can be private.

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;

use wrpl_reconstruct::RecordingError;
use wrpl_reconstruct::wrpl::{Limits, ecs::EntityId, recording::Recording};

/// A full ECS ID: decimal, `0x` hex or `INDEX:GENERATION`.
pub fn parse_entity(value: &str) -> Option<EntityId> {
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

pub fn value(
    args: &mut dyn Iterator<Item = OsString>,
    what: &'static str,
) -> Result<String, &'static str> {
    args.next().and_then(|v| v.into_string().ok()).ok_or(what)
}

/// Opens the parts of a recording. An input that fails alike alone is named by its
/// position.
pub fn open(paths: &[PathBuf]) -> Result<Recording<PathBuf>, ExitCode> {
    Recording::from_paths(paths, Limits::default()).map_err(|error| {
        let kind = std::mem::discriminant(&error);
        let faulty = |path| {
            let alone = Recording::from_paths([path], Limits::default());
            alone.is_err_and(|e| std::mem::discriminant(&e) == kind)
        };
        let stage = match paths.iter().position(faulty) {
            Some(i) => format!("opening input {} of {}", i + 1, paths.len()),
            None => "opening recording".to_owned(),
        };
        replay_error(&stage, &error.into())
    })
}

pub fn replay_error(stage: &str, error: &RecordingError) -> ExitCode {
    eprintln!("{}: {stage}: {error}", env!("CARGO_BIN_NAME"));
    ExitCode::FAILURE
}
