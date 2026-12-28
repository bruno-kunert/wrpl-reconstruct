# Changelog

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
