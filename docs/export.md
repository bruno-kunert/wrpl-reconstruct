# Structured export

`wrpl-export` and the module `wrpl_reconstruct::export` write a reconstruction as files for other tools. The files hold what the library returns and nothing more. What a value means is described in [world state and timeline](reconstruction.md), [weapons and projectiles](combat.md), [vehicle state](vehicle-state.md), [player histories](player-history.md) and [mission](mission.md).

Both need the feature `export`, which is off by default and adds `serde`, `serde_json` and `csv`.

```sh
cargo install --locked --features export --git https://github.com/bruno-kunert/wrpl-reconstruct --tag v0.6.0
wrpl-export OUT_DIR PART.wrpl...                          # players, vehicles, events, mission, results
wrpl-export --all --csv OUT_DIR PART.wrpl...              # also all observations, tables as CSV
wrpl-export --only movement,vehicles OUT_DIR PART.wrpl...
wrpl-export --only events,players --player 4 OUT_DIR PART.wrpl...
wrpl-export --at 60000 --at 90000 OUT_DIR PART.wrpl...    # also the state at two times
wrpl-export --only sampled_vehicles,sample_times --every 1000 --from 60000 --to 120000 OUT_DIR PART.wrpl...
```

In Rust, with the feature in `Cargo.toml`:

```toml
wrpl-reconstruct = { git = "https://github.com/bruno-kunert/wrpl-reconstruct", tag = "v0.6.0", features = ["export"] }
```

```rust
let options = ExportOptions { csv: true, ..ExportOptions::default() };
let report = reconstruct(&recording, options.reconstruction())?;
let combat = report.combat();
let exporter = Exporter::new(&recording, &combat, &options)?;
exporter.write_dir("out")?;                                       // a directory, or
exporter.write(Collection::Vehicles, Format::Csv, &mut writer)?;  // one collection
```

`write` needs a collection for which the report was made, otherwise it fails with `NotReconstructed`.

The recording is read once. `ExportOptions::reconstruction` requests what the collections need, with limits above what any of the [127 recordings](validation.md#recordings) has.

`OUT_DIR` must not exist. Files are written to `OUT_DIR.partial`, which gets its name when all of them are whole. An error removes it. A process that is killed leaves it, and the next export to that place says so. All files together are limited to 8 GiB (`--max-mib`), and what is kept in memory to 1 GiB (`--retain-mib`).

| Exit status | Meaning |
|---|---|
| 0 | Whole export of a clean recording |
| 1 | Error, nothing is written |
| 2 | Wrong arguments |
| 3 | Written, but the recording is incomplete or anomalous, or a limit was reached. See the [manifest](#manifest) |

[`read_export.py`](../examples/export/read_export.py) reads both formats with Python's standard library.

## Formats

| Format | For |
|---|---|
| JSON | `manifest.json` |
| JSON Lines | Every collection |
| CSV | Collections with flat rows, with `--csv`. The others stay JSON Lines |

- Files are UTF-8. Every field is always there. A value that is not recorded or not known is `null` in JSON and an empty cell in CSV, never 0. In CSV, a name that is recorded as empty looks the same.
- Integers are below 2^53. Floats are 32 bits in the recording and written as the shortest decimal that gives the same 32-bit value.
- A number that is not finite is `null`, a vector with one as a whole. `invalid` names such fields, separated by spaces.
- Recorded text is bytes. What is not UTF-8 becomes U+FFFD and is named in `invalid`.
- A CSV cell of recorded text (`name`, `model`) that a spreadsheet could run as a formula gets a `'` in front. Removing one leading `'` restores it. This holds with the comma as separator, so choose it when you open a file. In CSV, control characters other than tab and line breaks become U+FFFD as well.

## Schema version

The manifest has `schema` = `wrpl-export` and `schema_version` = 1. The version grows if a field or value is removed or changes its meaning. New collections, fields and names of kinds do not change it, so ignore what you do not know. Before 1.0 of the crate, a new version can come with any minor release.

Names of kinds, states, gaps and issues are those of the library in snake case, such as `not_observed` for `NotObserved`.

## Identifiers

They are text and valid within one recording only. None is a display name, a person or an account.

| Field | Form | Meaning |
|---|---|---|
| `entity` | `INDEX:GENERATION` | Full ECS ID. The game can use it again for another entity |
| `vehicle` | `INDEX:GENERATION@PACKET` | Vehicle episode: the ID and the packet of its creation |
| `projectile` | Same form | Projectile episode |
| `player` | `SLOT#N` | The account that held the slot after N others |
| `slot`, `owner_slot` | Number | Player slot. `owner_slot` -1 is a recorded "no owner" |
| `objective` | `CLASS:INDEX#N` | Zone, airfield or task. `N` counts definitions of the index |
| `event` | Number | Place in the events of the recording, also in a selection |
| `weapon.key`, `weapon_number`, `weapon_position`, `turret_slot`, `trigger` | Number | [Different names](combat.md#relations) of weapons that the recording does not join |
| `props` | Number | Ammunition, equal within the recording |
| `projectile_uid` | Number | Recorded in a hit. Also set for rounds of guns, which are no entities. Use `projectile` |

Equal kinds of identifiers join: `movement.vehicle` = `vehicles.vehicle`, `events.players[].player` = `players.player`, `events.projectile` = `projectiles.projectile`. If all collections are exported, every such ID has its row. `slot` alone is no key, because another account can take it.

If `events` is `truncated`, the numbers in `event` depend on the limit.

## Time and order

- `packet` counts the packets of the visited parts in their order from 0. It is the key for "before" and "after". `part` is the number of the file.
- `time_ms` is the packet clock in milliseconds, `null` for a packet without one. Many packets have the same time, and it can go back. Rows stay in the order of the packets.
- `mission_seconds`, `seconds`, `measured_seconds` and `tick` are clocks of the messages.
- Events, mission events and captures are in packet order. `statistics` is grouped by player and statistic, the others by vehicle, player or projectile, and within a group rows are in packet order. The sampled collections are grouped by requested time, and their rows for one time are not in packet order.

`provenance` is `observed` for a decoded record and `reconstructed` for a value from a delta, a join or two records.

## Units and coordinates

Positions are metres in the axes of the level with `y` up, velocities m/s along these axes, angles degrees. Quaternions are `x, y, z, w` from body to world with `+x` forward. Only the camera of `views` looks along its `+z`. North and handedness of the level are not established.

With `frame` = `datum_relative_height`, `y` lacks a height of the level that is not recorded. Do not compare it with `absolute` heights.

## Collections

Flat ones can be CSV. Large ones need `--all` or `--only`.

| Collection | One row for | Kind |
|---|---|---|
| `players` | An account at a slot | Flat |
| `player_vehicles` | An interval in which a vehicle is established for a player. Not a spawn | Flat |
| `statistics` | The first and each changed value of a statistic | Flat |
| `results` | A row of the last results section, `player` joined by account | Nested |
| `vehicles` | A vehicle episode: model, type, owner, last state and end | Flat |
| `movement` | A recorded motion sample | Flat, large |
| `turret_angles` | A turret slot of a motion record | Flat, large |
| `views` | Camera and aim of a client. Server recordings only | Flat, large |
| `sensor_targets` | A target of sensors or sights. Not what the player aims at | Flat, large |
| `vehicle_states` | A recorded [state of a vehicle](vehicle-state.md), with the first and last packet that had it | Nested, large |
| `projectiles` | A projectile episode with launcher and launch message | Nested |
| `projectile_samples` | A sample of a trajectory | Flat, large |
| `events` | A gameplay record with the players that it concerns | Nested |
| `objectives` | Definition and area of an objective | Nested |
| `mission_events` | A new or changed value of the match, a team or an objective | Flat |
| `captures` | A zone that changed to a team, with the credited players | Nested |
| `sample_times` | A requested time, and what is known then | Flat |
| `sampled_vehicles` | A vehicle and motion carrier at a requested time | Flat |
| `sampled_players` | A slot at a requested time | Flat |
| `sampled_mission` | A value of the match, a team or an objective at a requested time | Flat |

- `players`: `is_recorder` marks the last account at the recorder's slot in a client recording. `last_bot_flag` is the last [bot flag](player-history.md#bot-flag) recorded for the account. It is no property of the account, because it can change. For one time, use `bot_flag` of `sampled_players` or the `bot_flag` events. `null` is not known, not `false`.
- `player_vehicles`: `until_*` is `null` if the vehicle was established to the last packet. If the file is `truncated`, the end can also be unknown.
- `vehicles`: `unit_type` 0 is aircraft, 1 balloon, 3 tank or rail, 4 light vehicle, 5 ship and 8 fortification. `end` is `removed`, `missing_part` (nothing is known after it), `open` (there at the last packet) or `unknown` (a limit left out events). A removal is no death. `described_*` is the record that model, type and owner come from.
- `movement`: `carrier` is `aircraft`, `f074` or `f073`. Each is a series of its own. Do not join their points to one path.
- `turret_angles`: relative to the mount. `direction_*` is the current direction in world axes, computed from the hull of the same record. Only slot 0 of tanks has it, because other mounts are not recorded.
- `sensor_targets`: `target_gap` says why `target_unit_index` or `target_entity` names no episode.
- `vehicle_states`: `kind` says what `data` holds. `part_restored`, `repair_end` and `extinguishing_end` are single records. The others are states, recorded from `first` to `last`. After that a state is the latest one until the next row of its kind, for `load` of its weapon and for `replenishment` of its `weapons`, and it can be out of date. No row says that a state is no longer known. That is the case from the `end` of the vehicle in `vehicles` on, so export that too, and from `ended_packet` of the source `vehicle_states` in the manifest on. In `load`, `null` for `rounds` or in `by_set` is no limit. `repair_end` and `extinguishing_end` have `completed`, which is `null` if that is not known. `end` of a `replenishment` is how the countdown went on. In `crew`, `occupant` is `null` for a vacant position, and `regenerating_flag` is often out of date, so use the kind `regenerating`. In `places` of a `stowage`, `null` is an empty place, and an `amount` of `null` is as many as it holds, which is not recorded.
- `projectile_samples`: `target_*` is the guidance's own estimate of a place and its velocity. It names no vehicle and can be kilometres from every aircraft.
- `projectiles`: `launch_message.status` is `matched`, `missing`, `ambiguous` or `incomplete` (a record that is left out could fit too), and `launch_message.event` its number in `events`. With `hits_incomplete`, hits can be missing. `turret.basis` is `recorded`, `same_weapon` or `incomplete`.
- `events`: `kind` says what `data` holds. `players` has the `role` of each player in the record, the `basis` of the [evidence](player-history.md#kinds-of-evidence), the player's `vehicle` in the record and `current_vehicle`, or `current_gap` if there is none. With `unconfirmed`, another account can have taken the slot since a missing part. `repeat_of_packet` names an identical message at the same time, so leave these out when you count. `projectile_incomplete` says that a projectile could be missing. HP ranges in `parts` are inclusive, 65535 is full.
- Hits in `events`: `detail.flight` has the recorded [direction, speed and distance from the launch](combat.md#the-flight-of-a-hit). `detail.position` is the place of an explosion, but not the impact of a direct hit. No record links a kill to a hit or projectile.
- `objectives`: `half_axes` of an area lead from the centre to the boundary, in metres. `axes` is the recorded matrix, with the radii of a cylinder but the diameters of a sphere and the edges of a box.
- `mission_events`: `is_first` marks a first value, which has no `before`. For `owner` and `capturing`, `null` is no team.
- `captures`: with `ambiguous`, credited players can belong to another zone. With `incomplete`, some can be missing.

### States at requested times

- `sample_ms` is the requested time. `packet` and `time_ms` are those of the record that supplied the value, and `age_ms` is the time between. Nothing is interpolated. A shorter interval repeats records and adds no information. For all recorded samples, use `movement`.
- In `sampled_players`, `packet`, `time_ms` and `age_ms` belong to `reference`, not to `bot_flag`. The `bot_flag` events have the packets of the flag. `player_gap` says why the account is not known.
- In `sampled_vehicles`, they belong to the motion. The state has `state_packet` and `state_age_ms`.
- `sample_times` has a row for every requested time, the others only where a state exists. `status` is a [`CutoffStatus`](reconstruction.md#states-at-any-time). `observed_prefix` is exact. `includes_untimed_packets` has a state that can contain later records. Without a state it is `no_replay_time` (before the first clock), `beyond_observed_time`, `missing_part`, `clock_regression`, `incomplete_tail` or `not_retained`. A report of `reconstruct_from_seek` also has `before_entry`, for times before the entry. `packet` is the last packet up to the time and `through_ms` the last clock. `clock_regression` is only for the [times over which the clock goes back](reconstruction.md#times-over-which-the-clock-goes-back).
- With `scope` = `since_missing_part`, the state holds only what was recorded since `scope_part`.
- `gap` in `sampled_players` and `sampled_mission` says why a value is not known. In a row of `sampled_mission` with the `kind` `owner` or `capturing`, a `value` of `null` is a recorded "no team".
- At most 100,000 times.

### Selections

`--vehicle` and `--player` keep the rows that concern these vehicles or the players of these slots. A player selects the vehicles that they owned or had, and a vehicle selects the players that had it. The mission is always whole. A vehicle or slot that the recording lacks is an error. The manifest repeats the selection.

## Manifest

| Field | Content |
|---|---|
| `complete` | The recording was read from start to end, no file is truncated and the results are readable |
| `recording` | Format, game version, client or server, packets, last clock, level and mission settings |
| `reconstruction` | `clean`, `reached_end`, parts, `part_gaps`, anomalies, counted `issues` and what did not decode or resolve |
| `reconstruction.sources` | For each list of the report, how many records a limit left out and from where |
| `reconstruction.retained` | Bytes that the lists share and used, and whether something did not fit |
| `options` | Names, chat, selection and number of requested times |
| `results`, `results_readable` | The last results section. Check `is_final` before you take it for the outcome |
| `outcome` | The winner if the recording names one, with the [evidence](mission.md#result), or `gap`. `null` if the mission or the timeline was not requested |
| `collections` | Name, file, format, rows, bytes and `truncated` of each file |

`truncated` means that a limit left out rows or values. `complete` does not mean that everything was decoded. `issues`, `timeline_issues`, `decode_errors` and `unresolved` count what was not.

## Privacy

- Account IDs, the session ID, wall-clock times and paths are never exported.
- Player names need `--names`, chat text needs `--chat`, and the name of a chat sender needs `--names` as well. `options` in the manifest says whether they were requested.
- Slots, vehicles, positions and times are always there. Review an export of a real recording before you share it.

An export is no lossless copy. It lacks packets and fields that the reconstruction does not keep, entities that are neither vehicles nor projectiles, and records of projectiles without a known creation, which the manifest counts.
