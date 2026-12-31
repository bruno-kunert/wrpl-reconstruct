# Validation

The recordings are private and not distributed. This page states what was checked and what was not.

## Recordings

| Format | Server | Client |
|---|---:|---:|
| `0x18C2D` | 34 | 26 |
| `0x18C37` | 52 | 15 |

The 127 recordings have 1,009 files and 1.44 GB. They cover ground, air and naval battles and a few simulator battles. In 14 of them parts are missing. Two client recordings have a packet clock that goes backwards. No client recording is of a naval battle or has several parts, and no recording leaves out a part in the middle.

Version 0.1.0 was checked with 65 recordings, most of them the same. Counts marked with 65 recordings are from then. [Vehicle state](vehicle-state.md) was also checked with 88 further recordings, 6 from servers and 82 from clients. The rules for crew, fires, replenishment and stowages were made before these were read.

## Checks on real recordings

Separate programs walked the packets themselves and kept their own tables of entities, unit indices, owners, accounts and objectives. They share the WRPL decoders with this crate, so they do not detect errors in WRPL itself.

| Compared | Values | Different |
|---|---:|---:|
| Movement samples | 25,965,186 | 0 |
| Records in player histories, with player, vehicle and kind | 2,543,653 | 0 |
| Mission events | 102,321 | 0 |
| Mission state at packets and times | 98,583 | 0 |
| Projectile samples, with a second decoder | 2,491,410 | 0 |
| World states after the pass against requested ones, at times and packets | 240,716 | 0 |
| Camera and aim at times | 2,099,198 | 0 |
| Direction, speed, distance and start of hits | 86,264 | 0 |
| Values of vehicle states: rounds, loading, repairs, crew and one countdown of replenishment | 1,430,707 | 0 |
| Values of vehicle states: all but rounds and loading, 215 recordings | 730,501 | 0 |
| Vehicle states with a part taken out, against the whole recording | 3,143,644 | 0 |

Projectile positions may differ by 2 mm and velocities by 0.1 mm/s from those of the second decoder, because it rounds differently.

A decoder in another language, written from the format documentation, read 27 of the recordings. All 19,075 hits, 1,297,792 records of camera and aim and 860 bot flags are equal to the [export](export.md). Such a decoder also read the records of vehicle states: 1,079,218 of ground units and 13,539 of aircraft in 9 recordings, and 67,110 of crew, healing, fires, extinguishers and stowages in 16. All are equal.

Some checks compare records that the game wrote independently of each other:

- Hits by projectiles: the hit and the creation of the projectile name the same ammunition in all 1,149.
- Turret angles: bullets of tanks leave within a median 1.1° of slot 0 in 5,057 shots.
- Captures: 384 of 386 rises of a capture counter are in the packet of a change of owner. In 300 of the 303 with a known position, the player's vehicle is inside the area.
- Winners: the other team has no tickets left in all 81 recordings that name one.
- Final statistics equal the stored results in 41,891 of 41,892 values.
- Rounds: the loaded set is the one that loses rounds in all 51,975 shots of weapons of tanks and ships with several sets.
- Repairs: all 4,776 whose time ran out come with a report of a restored part.

Version 0.5.0 was compared with 0.4.0 on all 127 recordings:

- In the 125 whose clock never goes back, all 31,399,950 lookups by time, one of every kind each 5 s, are the same.
- In the other two, the clock goes back by 1 and 34 ms while the match loads. 0.4.0 has no world state at any time of them, now only these 35 ms have none. At 9,499 other times, the state is the one that the pass itself takes at the packet.
- The CLI with `--gameplay` prints the same for all. The export of every collection, with states every 10 s, differs only in the sampled collections and the manifest of these two. The bytes in `reconstruction.retained` differ slightly in most.

Version 0.4.0 changes no output of 0.3.0. For all 127 recordings, the CLI with `--gameplay` prints the same, and the export of every collection that 0.3.0 has is the same, with states every 10 s. One recording lacks its first part and so has no states to compare.

Version 0.3.0 adds the bot flag to the timeline, the totals of the CLI and the HTML report. In 0.2.1, the output of both was the same as in 0.1.0 for all 127 recordings.

Checks of 0.1.0 on five recordings also covered the world state at 279 times, reversed order of the parts and the totals of the HTML report.

## Synthetic tests

`cargo test` needs no recordings. The tests build recordings for both formats and cover

- ID reuse, pending references, deaths, respawns and account changes at a slot,
- missing parts at the end and in the middle, files cut off at many positions, clock regressions and seek entry,
- missing, ambiguous and incomplete launch links, disagreeing hits and turret slots,
- objectives that are redefined, values before a definition, ambiguous captures and contradicting results,
- 1,000 recordings with randomly damaged clocks and payloads,
- output limits, the size limit of the HTML page and hostile text in it,
- states at any time against requested ones, also in random recordings,
- all lookups by time against a model that tries every cut through the packets, with steps of the clock, packets without one, missing parts, seek entry and limits,
- vehicle states: reused IDs, missing parts, seek entry, limits, paused and rising countdowns, late ends, numbers that mean nothing and truncated messages,
- the export: missing values, references between files, truncation, hostile text, failing writers and both formats read with Python.

## Performance

| 127 recordings | Mean time | Longest | Peak memory |
|---|---:|---:|---:|
| Default report | 0.48 s | 3.3 s | 13 MiB |
| Timeline | 0.49 s | 3.4 s | 20 MiB |
| Timeline, weapons, projectiles and mission, with player histories | 0.67 s | 4.6 s | 221 MiB |
| CLI with `--gameplay` | 0.48 s | 3.4 s | 20 MiB |
| HTML report with names | 0.57 s | 3.8 s | 108 MiB |
| `wrpl-export` with its default collections | 0.56 s | 4.6 s | 181 MiB |

Wall time and peak resident memory of the whole process. Release build with Rust 1.100 on Linux, AMD Ryzen 5 3600X, warm file cache, one run per recording. The recordings with the longest times are naval battles. The HTML example keeps every movement sample, which dominates its memory. The largest page has 11.8 MB.

## Limits on input and output

Recordings are untrusted input. `wrpl::Limits` bounds what the parser allocates. `Options` bounds what the reconstruction keeps.

| Bound | Default | When exceeded |
|---|---:|---|
| `max_retained_bytes` | 1 GiB | Shared by all lists below that are kept. Each ends at its first record that does not fit |
| `max_entities` | 65,536 | Error. Further entries of `Report::vehicles` are counted, not kept. |
| `max_snapshot_states` | 262,144 | Error |
| `max_events` | 65,536 | Later events are counted, not kept |
| `max_track_points` | 0 | Later points are counted, not kept |
| `max_world_changes` | 0 | The history of the world ends there. Later states are `CutoffStatus::NotRetained` |
| `max_timeline_events` | 0 | Later entries are counted, not kept |
| `max_weapon_observations` | 0 | All lists of weapon observations end there. Each turret slot of a record counts |
| `max_projectile_samples` | 0 | Later projectiles, samples and explosions are counted, not kept |
| `max_mission_events` | 0 | The events and objectives end there |
| `max_vehicle_states` | 0 | All lists of vehicle states end there. Records that repeat a value do not count |
| Names, keys and chat text | 16 MiB | The timeline ends there |
| Model path | 256 bytes | The model is dropped and counted |
| Results rows | 4,096 | Later rows are counted, not kept |
| `ExportOptions::max_bytes` | 8 GiB | Error, nothing is written |
| Requested times of an export | 100,000 | Error, nothing is written |

World state and totals continue after an output cap. Reaching one is no error, so check the counts of what was left out, `Players::sources` or the manifest of an export before you take a list for complete. `Report::is_clean` does not cover it. A lookup that depends on what was left out gives a gap, never an older value.

`max_retained_bytes` counts the capacity of the lists, their text, and what `Combat` and `Players` add for each record. `Report::retained` tells how much was used and whether something did not fit. It is an estimate for the lists and no limit on the memory of the process. Live entities, requested states, the parser's buffers and the allocator come on top. With all collections of an export, the largest naval battle uses about 700 MiB of it, and none of the 127 recordings reaches the default.

In the largest recordings, naval battles from servers, 10,000,000 weapon observations are not enough for the whole match in 6 of the 127. Nearly all are turret angles, which `Options::weapon_records` can leave out. No recording needs more than 404,000 projectile observations or 4,000 mission events.

The tools set these limits:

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
- Memory of the lists is bounded, but not low. In crafted recordings that fill them, the process took up to 113 MiB more than `max_retained_bytes`. A state every second of a crafted recording needed 1.3 GB, which `max_snapshot_states` bounds.
- Browser time has no limit either. Crafted pages of 40 to 64 MiB took Firefox and Chromium 1 to 10 s to open. With 60,000 vehicles each change of the world state took 4 s.

Run the tools with a time and memory limit of the system on files from unknown sources.

The crate contains no `unsafe` code.

## Not covered

- Other formats. They are rejected.
- What the game displays. Recorded positions, angles and times were not compared with a replay in the game. North and handedness of the world are therefore not established.
- One match recorded by both a client and the server. None was available, so client and server recordings were only compared as groups.
- Missing parts in the middle, reuse of a whole projectile ID and redefined objectives. They occur in synthetic tests only.
- Client recordings of naval battles.
- What the game shows of crew, fires, rounds and repairs. Vehicle states were compared with recorded data only.
- Fuzzing in this repository. The reconstruction, its lookups, limits and export were fuzzed during development, but the targets are not included.
