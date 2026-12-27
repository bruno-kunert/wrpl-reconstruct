# Validation

The recordings are private and not distributed. This page states what was checked and what was not.

## Recordings

| Format | Server | Client |
|---|---:|---:|
| `0x18C2D` | 34 | 26 |
| `0x18C37` | 52 | 15 |

The 127 recordings have 1,009 files and 1.44 GB. They cover ground, air and naval battles and a few simulator battles. In 14 of them parts are missing. Two client recordings have a packet clock that goes backwards. No client recording is of a naval battle or has several parts, and no recording leaves out a part in the middle.

Version 0.1.0 was checked with 65 recordings, most of them the same. Counts marked with 65 recordings are from then.

## Checks on real recordings

Separate programs walked the packets themselves and kept their own tables of entities, unit indices, owners, accounts and objectives. They share the WRPL decoders with this crate, so they do not detect errors in WRPL itself.

| Compared | Values | Different |
|---|---:|---:|
| Movement samples | 25,965,186 | 0 |
| Records in player histories, with player, vehicle and kind | 2,543,653 | 0 |
| Mission events | 102,321 | 0 |
| Mission state at packets and times | 98,583 | 0 |
| Projectile samples, with a second decoder | 2,491,410 | 0 |

Projectile positions may differ by 2 mm and velocities by 0.1 mm/s in the last check, because the second decoder rounds differently.

Some checks compare records that the game wrote independently of each other:

- Hits by projectiles: the hit and the creation of the projectile name the same ammunition in all 1,149.
- Turret angles: bullets of tanks leave within a median 1.1° of slot 0 in 5,057 shots.
- Captures: 384 of 386 rises of a capture counter are in the packet of a change of owner. In 300 of the 303 with a known position, the player's vehicle is inside the area.
- Winners: the other team has no tickets left in all 81 recordings that name one.
- Final statistics equal the stored results in 41,891 of 41,892 values.

The output of the CLI and the HTML report is the same as in 0.1.0 for all 127 recordings.

Checks of 0.1.0 on five recordings also covered the world state at 279 times, reversed order of the parts and the totals of the HTML report.

## Synthetic tests

`cargo test` needs no recordings. The tests build recordings for both formats and cover

- ID reuse, pending references, deaths, respawns and account changes at a slot,
- missing parts at the end and in the middle, files cut off at many positions, clock regressions and seek entry,
- missing, ambiguous and incomplete launch links, disagreeing hits and turret slots,
- objectives that are redefined, values before a definition, ambiguous captures and contradicting results,
- 1,000 recordings with randomly damaged clocks and payloads,
- output limits, the size limit of the HTML page and hostile text in it.

## Performance

| 127 recordings | Mean time | Longest | Peak memory |
|---|---:|---:|---:|
| Default report | 0.53 s | 3.9 s | 12 MiB |
| Timeline | 0.54 s | 3.8 s | 18 MiB |
| Timeline, weapons, projectiles and mission, with player histories | 0.75 s | 5.2 s | 214 MiB |
| CLI with `--gameplay` | 0.53 s | 3.7 s | 19 MiB |
| HTML report with names | 0.65 s | 4.5 s | 106 MiB |

Wall time and peak resident memory of the whole process. Release build with Rust 1.100 on Linux, AMD Ryzen 5 3600X, warm file cache, one run per recording. The recordings with the longest times are naval battles. The HTML example keeps every movement sample, which dominates its memory. The largest page has 11.8 MB.

## Limits on input and output

Recordings are untrusted input. `wrpl::Limits` bounds what the parser allocates. `Options` bounds what the reconstruction keeps.

| Bound | Default | When exceeded |
|---|---:|---|
| `max_entities` | 65,536 | Error. Further entries of `Report::vehicles` are counted, not kept. |
| `max_snapshot_states` | 262,144 | Error |
| `max_events` | 65,536 | Later events are counted, not kept |
| `max_track_points` | 0 | Later points are counted, not kept |
| `max_timeline_events` | 0 | Later entries are counted, not kept |
| `max_weapon_observations` | 0 | All lists of weapon observations end there. Each turret slot of a record counts |
| `max_projectile_samples` | 0 | Later projectiles, samples and explosions are counted, not kept |
| `max_mission_events` | 0 | The events and objectives end there |
| Names, keys and chat text | 16 MiB | The timeline ends there |
| Model path | 256 bytes | The model is dropped and counted |
| Results rows | 4,096 | Later rows are counted, not kept |

World state and totals continue after an output cap. `Combat` and `Players` have no limit of their own. They hold an entry of 96 bytes for each record of the lists.

In the largest recordings, naval battles from servers, 10,000,000 weapon observations are not enough for the whole match in 6 of the 127. No recording needs more than 404,000 projectile observations or 4,000 mission events.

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
- Memory is bounded by the limits above, but not low. At the limits, crafted recordings needed 0.5 GB for movement samples and 1.3 GB for a state every second.
- Browser time has no limit either. Crafted pages of 40 to 64 MiB took Firefox and Chromium 1 to 10 s to open. With 60,000 vehicles each change of the world state took 4 s.

Run the tools with a time and memory limit of the system on files from unknown sources.

The crate contains no `unsafe` code.

## Not covered

- Other formats. They are rejected.
- What the game displays. Recorded positions, angles and times were not compared with a replay in the game. North and handedness of the world are therefore not established.
- One match recorded by both a client and the server. None was available, so client and server recordings were only compared as groups.
- Missing parts in the middle, reuse of a whole projectile ID and redefined objectives. They occur in synthetic tests only.
- Client recordings of naval battles.
- Fuzzing of this crate. It has no fuzz target.
