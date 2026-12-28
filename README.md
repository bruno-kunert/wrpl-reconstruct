# wrpl-reconstruct

[![CI](https://github.com/bruno-kunert/wrpl-reconstruct/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/bruno-kunert/wrpl-reconstruct/actions/workflows/ci.yml)

Offline state reconstruction for War Thunder WRPL recordings. One pass over a local recording gives the world at requested times, vehicle lifecycles, player and vehicle associations, movement, a gameplay timeline, weapons and projectiles, player histories, mission state, statistics and results. Only recorded observations are applied, and gaps are reported.

## Relationship to WRPL

[WRPL](https://github.com/bruno-kunert/wrpl) specifies the replay format and provides the parser. This crate uses the WRPL 0.2.1 parser to decode packets and adds the state across them. It supports client and server recordings of the formats `0x18C2D` and `0x18C37`.

Parser types appear in this API. Use them through `wrpl_reconstruct::wrpl`. A separate `wrpl` dependency has other types, even at the same version.

## Installation

Rust 1.89 or newer is required. The crate is [not on crates.io](docs/publishing.md). Install the CLI from GitHub:

```sh
cargo install --locked --git https://github.com/bruno-kunert/wrpl-reconstruct --tag v0.2.0
```

Add the library to `Cargo.toml`:

```toml
[dependencies]
wrpl-reconstruct = { git = "https://github.com/bruno-kunert/wrpl-reconstruct", tag = "v0.2.0" }
```

Version 0.2.0 has breaking changes. See [migration from 0.1.0](CHANGELOG.md#migration-from-010).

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
| Turret angles, firing, camera and sensor targets | `max_weapon_observations` | `Report::weapons` |
| Projectiles, trajectories and explosions | `max_projectile_samples` | `Report::projectiles` |
| Launches and hits with vehicle, weapon and projectile | the three options above | `Report::combat` |
| History and statistics of one player over time | `max_timeline_events`, others optional | `Combat::players` |
| Tickets, zones, objectives and phases at any time | `max_mission_events` | `Report::mission` |
| Captures with credited players, records of the result | `max_mission_events`, `max_timeline_events` | `Players::captures`, `Players::outcome` |
| Final results | none | `Report::final_results` |
| Gaps and omitted output | none | `Report::part_gaps`, `Report::coverage`, `Timeline::issues` |

Lists with an option that is 0 by default are not built unless requested. No option changes the output of another. Each list ends at its limit and says where.

Read what the values mean before using them: [world state and timeline](docs/reconstruction.md), [weapons and projectiles](docs/combat.md), [player histories](docs/player-history.md) and [mission](docs/mission.md). Run `cargo doc --open` for the API reference.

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
| [`player_timeline`](examples/player_timeline.rs) | `SLOT PART...` | History of the players of one slot |
| [`combat`](examples/combat.rs) | `PART...` | Guided missiles with launcher, launch message, hits and end |
| [`mission_timeline`](examples/mission_timeline.rs) | `PART...` | Capture zones, tickets, owners, captures and the result |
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

The library was compared with a second reading of the packets in 127 private recordings of both formats, 86 from servers and 41 from clients. The two share the WRPL decoders. All 25,965,186 movement samples, 2,543,653 records of player histories and 102,321 mission events that both sides hold are equal.

| 127 recordings | Mean time | Longest | Peak memory |
|---|---:|---:|---:|
| Default report | 0.53 s | 3.9 s | 12 MiB |
| All options except tracks, with player histories | 0.75 s | 5.2 s | 214 MiB |
| HTML report with names | 0.65 s | 4.5 s | 106 MiB |

[Validation](docs/validation.md) gives the scope, the measurement conditions, what was not checked and the limits for untrusted files.

## Limitations

- The report is not a complete world. An entity that was not recorded is absent.
- No kill attribution, assist or damage cause is inferred. A Kill message, a death and a counter change stay separate, and no message names a projectile as the cause.
- Trajectories exist for guided projectiles, mines and operated bombs only. The target of a missile is an estimated place, never a vehicle.
- A player history holds what was recorded about the player, not every action. Inputs are not recorded.
- Only a few recorded messages name a turret slot. Shots are not assigned to slots, and names of weapons and slots need game assets.
- Camera and aim exist in server recordings only, and not for every vehicle.
- Contested zones and participants of a capture without a credit are not recorded. Not every recording names a winner.
- Counts of different kinds are not expected to agree. Some [differences are unexplained](docs/reconstruction.md#unexplained-differences).
- A dead vehicle is not evidence of a player's death. A vehicle without an owner is not necessarily AI.
- Player slots belong to one recording. They are not persons or accounts.
- Vehicle models and award keys are native names. Readable names need game assets.
- Movement is what was recorded. It was not compared with the picture that the game shows. Packed ground positions lack the height of the level.
- Server recordings give health after a hit as grades, not exact values. Not every hit is recorded.
- A missing part ends the pass, or every identity if the recording continues after it. A file cut off inside its packets gives no report but an error that names the part or the input. See [incomplete recordings](docs/reconstruction.md#incomplete-recordings).
- One report needs one full pass. There is no checkpointing or incremental API.
- The API can change before 1.0.

## Privacy

Recordings contain player names, account IDs and chat. The library returns them. The CLI prints none of them, and the HTML report shows names and chat only with `--names`. Vehicle positions and slots are always shown. Review output before sharing it.

## License

wrpl-reconstruct is an independent project and is not affiliated with Gaijin Entertainment. Original material is licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. See [third-party notices](THIRD-PARTY-NOTICES.md).
