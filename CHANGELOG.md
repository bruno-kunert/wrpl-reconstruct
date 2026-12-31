# Changelog

## 0.5.0

Better lookups by time where the packet clock goes back. Lookups by packet work as in 0.4.0, and the parser is the same.

### Fixed

Lookups of the mission by time (`match_at`, `team_at`, `objective_at`) could give a value that was not certain, in 0.2.0 to 0.4.0:

- For a time over which the clock goes back, they gave one of several states.
- Before the next clock after a packet without a clock, they gave the value from before that packet, even if the packet changed it.

Both are now `MissionGap::Untimed`.

With several missing parts before a vehicle, its states gave `StateGap::NotObserved` for a time in an earlier one. It is now `MissingPart`, as in the other lookups.

### Improved

In 0.4.0 these lookups refused more than necessary, but gave no wrong state:

- Snapshots, summaries, `resolve`, `world_at`, `vehicle_at` and the sampled export had no state at any time if the clock went back anywhere. Now only the [times that it goes back over](docs/reconstruction.md#times-over-which-the-clock-goes-back) have none.
- If the clock went back more than once, lookups of players, camera, aim, turrets and vehicle states also refused the times between the steps.
- Regular samples of the export go on to the highest clock, not only to the last one.

### Added

- `Report::regressed_times`, the times over which the clock goes back.
- `Report::highest_ms`, the highest packet clock. Which lookups give a state [after it](docs/reconstruction.md#times-after-the-recording) is as before, and now documented.
- `MissionGap::Untimed`.

### Changed

- `MissionGap` is `non_exhaustive`.
- A time in a missing part is `MissionGap::MissingPart`, also if the list of the mission ended before it. It was `Ended`.
- Requested snapshots after the clock went back count against `max_snapshot_states` as all others. Beyond it, the reconstruction fails.
- `==` of `Weapons` and `Mission` also compares the clock of the recording.
- Mission events and vehicles count slightly differently against `max_retained_bytes`. Lists that reach this limit can end at another packet. None of the 127 [recordings](docs/validation.md#recordings) reaches the default.

### Migration from 0.4.0

| 0.4.0 | 0.5.0 |
|---|---|
| Exhaustive `match` on `MissionGap` | Add a wildcard arm. It has the new value `Untimed` and is `non_exhaustive` |
| `CutoffStatus::ClockRegression` for the whole recording | It is only for the times in `Report::regressed_times` |
| `MissionGap::Ended` for a time in a missing part | `MissionGap::MissingPart` |
| Snapshots after the clock went back do not count against `max_snapshot_states` | They count. Raise it for many times |
| `final_state.summary.through_ms` as the end of the time range | `Report::highest_ms` |

## 0.4.0

### Added

- [Vehicle state](docs/vehicle-state.md) over time, only with the new `Options::max_vehicle_states`: remaining rounds, loading, repairs, replenishment, crew, healing, fires, extinguishers and stowages. `Report::vehicle_states` holds a `VehicleHistory` for each vehicle with lookups at a packet or time. What is not known is a `StateGap`.
- The collection `vehicle_states` of the [export](docs/export.md#collections). It is large, so it is only written with `--all` or `--only`.
- Example `vehicle_state`.

### Changed

- `Collection::ALL` and `wrpl-export --all` include `vehicle_states`. All other files and the default export are the same as in 0.3.0, apart from the version in the manifest.
- The parser is now WRPL 0.2.3. A crate that also depends on it directly needs the same `rev`.

### Migration from 0.3.0

| 0.3.0 | 0.4.0 |
|---|---|
| `Options` literal with all fields | End it with `..Options::default()` |

## 0.3.0

### Added

- [States at any time](docs/reconstruction.md#states-at-any-time) after one pass: `Options::max_world_changes`, `Report::world_at`, `Report::vehicle_at`, and `Report::resolve` for one packet that all lookups share.
- [Structured export](docs/export.md) as JSON Lines and CSV with a manifest: the feature `export` with the module `export` and the binary `wrpl-export`. Without the feature there is no new dependency.
- `Options::max_retained_bytes`, a limit that all lists share, and `Report::retained`.
- `Options::weapon_records` selects turret angles, firing, views and sensor targets.
- The game's [bot flag](docs/player-history.md#bot-flag) over time: `Player::bot_flag`, `Player::bot_flag_at`, `GameplayKind::BotFlag` and `PlayerEvent::BotFlag`.
- Camera and aim at a packet or time: `Report::view_at` and `Player::view_at`, with the reason if there is none.
- [The flight of a hit](docs/combat.md#the-flight-of-a-hit): direction, speed, distance from the launch and the start of a gun's round in `HitDetail::flight` and `ClientHitDetail::flight`.
- Examples `playback`, `players_at` and `read_export.py`.

### Changed

- All lists of a report together end at 1 GiB by default. None of the 127 [recordings](docs/validation.md#recordings) reaches it, but a higher limit for one list no longer suffices for more. Raise `max_retained_bytes` too. `wrpl-export` has `--retain-mib` for it, the CLI no option.
- The parser is now WRPL 0.2.2, which only corrects descriptions. A crate that also depends on it directly needs the same `rev`.
- The CLI prints `BotFlag` entries with `--timeline` and `--player` and counts them with `--gameplay`. The HTML report shows them too. They count against `max_timeline_events`.

### Corrected

- `HitDetail::position` and `ClientHitDetail::position` were described as the impact. They hold the place of an explosion or, for a direct hit, the last simulated place of the projectile before it. The values are the same.

### Migration from 0.2.1

| 0.2.1 | 0.3.0 |
|---|---|
| Exhaustive `match` on `HistoryGap` | Add a wildcard arm. It has the new value `Replaced` and is `non_exhaustive` |
| `Options` literal with all fields | End it with `..Options::default()` |
| Lists above 1 GiB | Set `max_retained_bytes` |

## 0.2.1

### Fixed

Lookups at a time or packet without one known state could give one, or the wrong reason:

- `Players::at` gave the first account of a slot for times before its first record. It is now `HistoryGap::NotObserved`, `MissingPart` after a missing part or a seek entry, or `TimelineEnded` if a limit left out the record.
- `Player::statistic_at` gave `NotObserved` for values that a limit had left out, for times before a seek entry, and after a missing part. It is now `TimelineEnded` or `MissingPart`.
- For times over which the clock goes back, `Players`, `Player` and `VehicleWeapons` could give outdated values. They now give `HistoryGap::Untimed` or `None`.
- For a time that packets on both sides of a missing part have, `VehicleWeapons` could give turrets, and if the clock goes back, `Players`, `Player` and `Mission` a state. They now give `None` or `MissingPart`.
- For times before a seek entry, `Player::vehicle_at` gave no vehicle and `Mission` gave `NotObserved`. Both now give `MissingPart`.
- `PlayerEntry::current` could give `VehicleGap::MissingPart` for a player without any earlier reference. It is now `NoReference`.
- After `reconstruct_from_seek`, a cutoff before the seek entry had the status `MissingPart` instead of `BeforeEntry` if a part is missing and the clock goes back below the entry. It had no state in either case.

The API is the same as in 0.2.0. For complete recordings read from the start whose clock does not go back, only `Players::at` and `Player::statistic_at` change, and the output of the CLI is the same.

## 0.2.0

### Fixed

- Entities, vehicles, references and tracks continued across parts that the recording leaves out. They now end there. `Report::part_gaps` lists such places, and `reached_end` is false, which was true before.
- A `PlayerRecord` could mix the values of two accounts across a missing part.
- `FinalResults::join` could join a row to a wrong record if another record was not kept.

These errors need a recording with a part missing in the middle or a very low `max_timeline_events`. The output for ordinary recordings is the same as in 0.1.0.

### Added

- [Weapons and projectiles](docs/combat.md): `Options::max_weapon_observations`, `Options::max_projectile_samples` and `Report::combat`.
- [Player histories](docs/player-history.md): `Combat::players`, with statistics over time.
- [Mission](docs/mission.md): `Options::max_mission_events`, `Players::captures` and `Players::outcome`.
- `Timeline::ended`, `Report::recorder`, `FinalResults::status`, and ammunition, weapon and position in `HitDetail`.
- Examples `combat` and `mission_timeline`.

### Migration from 0.1.0

| 0.1.0 | 0.2.0 |
|---|---|
| `results.join(&timeline.players)` | `results.join(&timeline)` |
| `Options` literal with all fields | End it with `..Options::default()` |
| Exhaustive `match` on `CutoffStatus` or `StateScope` | Add a wildcard arm. Both have a new value for missing parts and are `non_exhaustive` |
| Destructuring or building `Report`, `HitDetail` or `ClientHitDetail` | Read the fields. They are `non_exhaustive` |
| Literals of `PlayerRecord` or `FinalResults` | Set the new fields `observed`, `since`, `occupancy` and `status` |
| Literals of `Timeline` | End them with `..Timeline::default()`. The field `ended` is new |
| Low `max_timeline_events` | Records of replaced accounts now count with each of their statistics. More of them can be omitted |

The parser is now WRPL 0.2.1. A crate that also depends on it directly needs the same `rev`. The `player_timeline` example now uses the player histories and prints another format. The CLI has no new options.

## 0.1.0

First release.
