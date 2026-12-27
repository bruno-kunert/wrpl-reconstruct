# Validation

The recordings are private and not distributed. This page states what was checked and what was not.

## Recordings

| Format | Server | Client |
|---|---:|---:|
| `0x18C2D` | 12 | 26 |
| `0x18C37` | 12 | 15 |

The 65 recordings have 241 files and 0.36 GB. They cover air and ground battles. Two client recordings have a packet clock that goes backwards.

## Checks on real recordings

On five recordings, one server and one client recording per format and one more `0x18C37` client recording, a separate harness

- walked the packets itself and decoded every aircraft and ground movement record with the WRPL decoders. All 1,028,750 equal one track point.
- derived the live entities, vehicle states and associations from the events. Their counts equal the summary at all 279 checked times. Full states were compared at 17 times.
- supplied the parts in reversed order. The output was the same.
- compared the final statistics with the last stored results. All 2,560 values are equal.

The harness shares the decoders with this crate, so it does not detect errors in WRPL itself.

On all 65 recordings the report totals were recounted from the timeline entries, and the HTML page was generated with and without names.

## Synthetic tests

`cargo test` needs no recordings. The tests build recordings for both formats and cover

- ID reuse, pending references, deaths, respawns and account changes at a slot,
- missing parts, files cut off at many positions, clock regressions and seek entry,
- 1,000 recordings with randomly damaged clocks and payloads,
- output limits, the size limit of the HTML page and hostile text in it.

## Performance

| 65 recordings | Mean time | Longest | Peak memory |
|---|---:|---:|---:|
| Default report | 0.19 s | 0.82 s | 11.9 MiB |
| `--gameplay` | 0.20 s | 0.81 s | 12.9 MiB |
| `--gameplay` and a world state every 30 s | 0.20 s | 0.83 s | 16.3 MiB |
| HTML report with names | 0.25 s | 1.05 s | 94.3 MiB |

Wall time and peak resident memory of the whole process. Release build with Rust 1.100 on Linux, AMD Ryzen 5 3600X, warm file cache, two runs per recording. The HTML example keeps every movement sample, which dominates its memory. The largest page has 4.5 MB.

## Limits on input and output

Recordings are untrusted input. `wrpl::Limits` bounds what the parser allocates. `Options` bounds what the reconstruction keeps.

| Bound | Default | When exceeded |
|---|---:|---|
| `max_entities` | 65,536 | Error. Further entries of `Report::vehicles` are counted, not kept. |
| `max_snapshot_states` | 262,144 | Error |
| `max_events` | 65,536 | Later events are counted, not kept |
| `max_track_points` | 0 | Later points are counted, not kept |
| `max_timeline_events` | 0 | Later entries are counted, not kept |
| Names, keys and chat text | 16 MiB | The timeline ends there |
| Model path | 256 bytes | The model is dropped and counted |
| Results rows | 4,096 | Later rows are counted, not kept |

World state and totals continue after an output cap. The tools set these limits:

| Limit | CLI | HTML report | Largest of 65 recordings |
|---|---:|---:|---:|
| Lifecycle events with `--events`, `--entity` or `--player` | 500,000 | not used | 7,444 |
| Timeline entries | 500,000 | 100,000 | 13,521 |
| Movement samples | 5,000,000 | 3,000,000 | 632,333 |
| States, one every 30 s | 262,144 | 250,000 | 53,332 |
| States, one every second | 262,144 | 2,000,000 | 1,596,264 |
| Page size, one state every 30 s | none | 64 MiB | 4.5 MB |
| Page size, one state every second | none | 64 MiB | 18.2 MB |

Both state what they omit. The page also keeps at most 4,096 player records, but always the current ones and those with a results row.

Too many states are an error. So is a page that would exceed its size, whatever fills it. The HTML report then leaves no file. Nothing is cut out of the page to make it fit.

### What is not bounded

- Processing time has no limit. It grows with the decompressed size, which can be far larger than the file, and with the number and size of the requested states. The whole recording is processed before the page size is known.
- Memory is bounded by the limits above, but not low. At the limits, crafted recordings needed 0.5 GB for movement samples and 1.3 GB for a state every second.
- Browser time has no limit either. Crafted pages of 40 to 64 MiB took Firefox and Chromium 1 to 10 s to open. With 60,000 vehicles each change of the world state took 4 s.

Run the tools with a time and memory limit of the system on files from unknown sources.

The crate contains no `unsafe` code.

## Not covered

- Other formats. They are rejected.
- Naval battles. Ships occur in five recordings, but none belongs to a player.
- What the game displayed. Only recorded data is compared.
- Fuzzing of this crate. It has no fuzz target.
