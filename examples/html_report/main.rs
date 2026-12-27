//! Self-contained HTML report of one recording for a local browser.
//!
//! Usage: `html_report [--names] [--every SECONDS] OUT.html PART.wrpl...`
//! Player names and chat text are included only with `--names`. An existing
//! file is never replaced. The report holds replay data, so keep it private.

mod page;

use std::error::Error;
use std::ffi::OsString;
use std::fs::File;
use std::io::{BufWriter, Write};

use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{RecordingError, reconstruct};

const USAGE: &str = "usage: html_report [--names] [--every SECONDS] OUT.html PART.wrpl...";

fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let (mut every_s, mut names) = (30, false);
    loop {
        match args.first().and_then(|a| a.to_str()) {
            Some("--names") => {
                names = true;
                args.remove(0);
            }
            Some("--every") => {
                let value = args.get(1).and_then(|a| a.to_str()?.parse().ok());
                every_s = value.filter(|&s| s > 0).ok_or(USAGE)?;
                args.drain(..2);
            }
            Some(option) if option.starts_with("--") => return Err(USAGE.into()),
            _ => break,
        }
    }
    if args.len() < 2 {
        return Err(USAGE.into());
    }
    let path = args.remove(0);
    let recording = Recording::from_paths(&args, Limits::default()).map_err(|error| {
        // An input that fails alike alone is named by its position. Its path
        // can be private.
        let kind = std::mem::discriminant(&error);
        let faulty = |path| {
            let alone = Recording::from_paths([path], Limits::default());
            alone.is_err_and(|e| std::mem::discriminant(&e) == kind)
        };
        let input = args.iter().position(faulty).map(|i| i + 1);
        let input = input.map_or(String::new(), |i| format!("input {i} of {}: ", args.len()));
        format!("{input}{}", RecordingError::from(error))
    })?;
    let report = reconstruct(&recording, page::options(every_s)).map_err(|e| e.to_string())?;

    let file = File::create_new(&path)
        .map_err(|e| format!("cannot create {}: {e}", path.to_string_lossy()))?;
    let mut out = BufWriter::new(file);
    let written = page::write(&mut out, &recording, &report, names, page::MAX_BYTES);
    if let Err(error) = written.and_then(|()| Ok(out.flush()?)) {
        // An incomplete page would block the next run.
        drop(out);
        let mut error = error.to_string();
        if let Err(e) = std::fs::remove_file(&path) {
            error += &format!(", and the incomplete page could not be removed: {e}");
        }
        return Err(error.into());
    }
    if !report.reached_end() {
        println!("incomplete recording: {:?}", report.completion.outcome);
    }
    println!("wrote {}", path.to_string_lossy());
    Ok(())
}
