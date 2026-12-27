# wrpl-reconstruct

[![CI](https://github.com/bruno-kunert/wrpl-reconstruct/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/bruno-kunert/wrpl-reconstruct/actions/workflows/ci.yml)

Offline state reconstruction for War Thunder WRPL recordings. One pass over a local recording gives the world at requested times, vehicle lifecycles, player and vehicle associations, movement, a gameplay timeline, statistics and results. Only recorded observations are applied, and gaps are reported.

## Relationship to WRPL

[WRPL](https://github.com/bruno-kunert/wrpl) specifies the replay format and provides the parser. This crate uses the WRPL 0.2.0 parser to decode packets and adds the state across them. It supports client and server recordings of the formats `0x18C2D` and `0x18C37`.

Parser types appear in this API. Use them through `wrpl_reconstruct::wrpl`. A separate `wrpl` dependency has other types, even at the same version.

## Installation

Rust 1.89 or newer is required. The crate is [not on crates.io](docs/publishing.md). Install the CLI from GitHub:

```sh
cargo install --locked --git https://github.com/bruno-kunert/wrpl-reconstruct --tag v0.1.0
```

Add the library to `Cargo.toml`:

```toml
[dependencies]
wrpl-reconstruct = { git = "https://github.com/bruno-kunert/wrpl-reconstruct", tag = "v0.1.0" }
```

## Library

```rust
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Options, RecordingError, reconstruct};

fn main() -> Result<(), RecordingError> {
    let recording = Recording::from_paths(["0000.wrpl", "0001.wrpl"], Limits::default())?;
    let options = Options {
        snapshot_times_ms: vec![60_000],
        ..Options::default()
    };
    let report = reconstruct(&recording, options)?;
    if let Some(state) = &report.snapshots[0].state {
        println!("{} live vehicles", state.summary.live_vehicles);
    }
    println!("reached the end: {}", report.reached_end());
    Ok(())
}
```

Pass all available parts of one recording, in any order. Times are packet-clock milliseconds. End an `Options` literal with `..Options::default()`, because fields can be added.

| Data | Request in `Options` | Result |
|---|---|---|
| World at a time | `snapshot_times_ms` | `Report::snapshots` |
| World at a packet boundary | `boundaries` | `Report::boundaries` |
| Counts at a time | `summary_times_ms` | `Report::summaries` |
| World at the end | none | `Report::final_state` |
| Vehicle model, type and owner | none | `Report::vehicles` |
| Lifecycle events | `max_events` (default 65,536) | `Report::events`, `entity_history` |
| Player and vehicle associations | none | `WorldState::player`, `Report::player_history` |
| Movement tracks | `max_track_points`, `track_entities` | `Report::tracks` |
| Gameplay, damage, statistics, names and chat | `max_timeline_events` | `Report::timeline` |
| Final results | none | `Report::final_results` |
| Gaps and omitted output | none | `Report::coverage`, `Timeline::issues` |

Tracks and the timeline are off by default. Read [what the values mean](docs/reconstruction.md) before comparing counts. Run `cargo doc --open` for the API reference.

## Try it without a replay

In a checkout, `demo_recording` writes a small synthetic recording with invented players and vehicles:

```sh
cargo run --release --example demo_recording -- demo
cargo run --release -- --gameplay demo/0000.wrpl demo/0001.wrpl
cargo run --release --example html_report -- --names demo.html demo/0000.wrpl demo/0001.wrpl
```

Open `demo.html` in a browser. This is the page with one player selected and all categories shown:

![HTML report of the synthetic recording](docs/images/html-report.png)

The page is one file and loads nothing from the network. Names and chat text appear only with `--names`. See [how to read the report](docs/html-report.md).

## Command line

```sh
wrpl-reconstruct replay.wrpl
wrpl-reconstruct --world-at 300000 0000.wrpl 0001.wrpl
wrpl-reconstruct --player 4 replay.wrpl
wrpl-reconstruct --timeline replay.wrpl
wrpl-reconstruct --track-csv motion.csv replay.wrpl
```

The output contains slots and entity IDs, but no player names, account IDs or chat text. An existing CSV file is never replaced. Run `wrpl-reconstruct --help` for all options.

| Exit status | Meaning |
|---|---|
| 0 | Complete recording without stream anomalies. Undecodable payloads are listed as issues. |
| 1 | Processing error. The message names a damaged part or input. |
| 2 | Usage error |
| 3 | Incomplete or anomalous recording or unreadable last results section, partial report printed. Results of earlier parts are not checked. |
| 4 | Seek entry without anomalies, partial by design |

## Examples

Run them with `cargo run --release --example NAME -- ARGUMENTS`.

| Example | Arguments | Output |
|---|---|---|
| [`demo_recording`](examples/demo_recording.rs) | `OUT_DIR` | A synthetic recording |
| [`world_at`](examples/world_at.rs) | `TIME_MS PART...` | Vehicles, positions and associations at a time |
| [`vehicle_track`](examples/vehicle_track.rs) | `INDEX:GENERATION PART...` | Events and recorded movement of one vehicle |
| [`player_timeline`](examples/player_timeline.rs) | `SLOT PART...` | Vehicles, kills and statistics of one player slot |
| [`reconstruction_summary`](examples/reconstruction_summary.rs) | `PART...` | Totals, results and diagnostics |
| [`html_report`](examples/html_report/main.rs) | `[--names] [--every SECONDS] OUT.html PART...` | An offline HTML page |

`world_at 70000` on the synthetic recording prints:

```text
70000 ms: ObservedPrefix
vehicle 20:0 demo/fighter Alive (260, 1200, -1477) Absolute AtCutoff
vehicle 21:0 demo/bomber Alive (-978, 1200, 1266) Absolute AtCutoff
vehicle 22:0 demo/fighter Dead (1572, 1200, 486) Absolute LastKnown { age_ms: 8000 }
vehicle 23:0 demo/bomber Alive (129, 1200, 359) Absolute AtCutoff
vehicle 24:0 demo/truck Alive
player slot 0 in vehicle 20:0
player slot 1 in vehicle 21:0
player slot 2 in vehicle 22:0
player slot 3 in vehicle 23:0
```

## Validation and performance

Five private recordings of both formats were checked with a separate packet walk that shares the WRPL decoders. All 1,028,750 movement samples matched. State counts derived from the events matched at 279 times and full states at 17. All 2,560 final statistics equal the last stored results.

| 65 recordings | Mean time | Longest | Peak memory |
|---|---:|---:|---:|
| Default report | 0.19 s | 0.82 s | 11.9 MiB |
| HTML report with names | 0.25 s | 1.05 s | 94.3 MiB |

[Validation](docs/validation.md) gives the scope, the measurement conditions and the limits for untrusted files.

## Limitations

- The report is not a complete world. An entity that was not recorded is absent.
- No kill attribution, assist or damage cause is inferred. A Kill message, a death and a counter change stay separate.
- Counts of different kinds are not expected to agree. Some [differences are unexplained](docs/reconstruction.md#unexplained-differences).
- A dead vehicle is not evidence of a player's death. A vehicle without an owner is not necessarily AI.
- Player slots belong to one recording. They are not persons or accounts.
- Vehicle models and award keys are native names. Readable names need game assets.
- Movement is what was recorded. Packed ground positions lack the height of the level.
- Server recordings give health after a hit as grades, not exact values. Not every hit is recorded.
- A missing part ends the pass, or every identity if the recording continues after it. A file cut off inside its packets gives no report but an error that names the part or the input. See [incomplete recordings](docs/reconstruction.md#incomplete-recordings).
- One report needs one full pass. There is no checkpointing or incremental API.
- The API can change before 1.0.

## Privacy

Recordings contain player names, account IDs and chat. The library returns them. The CLI prints none of them, and the HTML report shows names and chat only with `--names`. Vehicle positions and slots are always shown. Review output before sharing it.

## License

wrpl-reconstruct is an independent project and is not affiliated with Gaijin Entertainment. Original material is licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. See [third-party notices](THIRD-PARTY-NOTICES.md).
