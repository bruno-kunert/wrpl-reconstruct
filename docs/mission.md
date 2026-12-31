# Mission

What `Report::mission` holds about tickets, objectives and the result. Numbers refer to the [127 recordings](validation.md#recordings).

```rust
let options = Options {
    max_mission_events: 1_000_000,
    max_timeline_events: 1_000_000, // for captures and the result
    ..Options::default()
};
let report = reconstruct(&recording, options)?;
let mission = report.mission.as_ref().expect("requested");
let state = mission.team_at(Team(1), Moment::Time(300_000));
```

[`mission_timeline`](../examples/mission_timeline.rs) is a complete example.

| Question | Call |
|---|---|
| Level, mission, difficulty and limits | `Mission::setup` |
| Objectives with their areas | `Mission::objectives` |
| Everything in packet order | `Mission::events` |
| Tickets and owners over time | `Mission::tickets`, `owner_changes`, `objective_events` |
| State at a packet or time, or why it is unknown | `Mission::team_at`, `objective_at`, `match_at` |
| Captures with the credited players | `Players::captures` |
| Records about the end of the match | `Players::outcome` |

An event is the first recorded value of a variable or a change between two recorded ones. The server sends changed values about once a second. Lookups never use later records.

## Tickets

- They are 0 until the match runs, then usually the `score_limit` of the header, and only decrease. A client that joins late first records a later value.
- They can fall from thousands to 0 in one step, because the game sets the tickets of a team to 0 that cannot continue.
- Why tickets changed is not recorded.

`ZoneScore` is the number of capture zones a team owns. In some modes it leaves out those owned from the start. It is not the score of the match.

## Zones

| Value | Meaning |
|---|---|
| `Progress` | -100 is complete for team 1, 100 for team 2. It does not name the owner |
| `Owner` | Changes only through neutral |
| `Capturing` | The team for which the progress grows. `None` if it stands still or falls back |
| `Integrity` | Remaining share of a bombing zone. It can rise again |
| `ZoneFlags` | With bit 0 the game does not evaluate the zone. The other bits are unknown |

Whether a zone is contested is not recorded. `Capturing` is `None` for several reasons and is no evidence for it.

Areas are spheres, boxes or cylinders. `Area::half_axes` takes into account that the recorded matrix holds the radii of a cylinder but the diameters and edges of the others. The game tests only the horizontal position. No recorded area ever moved.

Which objectives exist depends on the mode. Capture zones occur in ground, naval and some air battles. Bombing zones occur in air and simulator battles.

## Captures

`Players::captures` lists the players whose capture counter rose in the packet that changed the owner. 384 of 386 rises come with such a change. This is the game's credit, not a list of everyone in the zone. Of the captures, 46 credit nobody.

`Capture::ambiguous` means that two zones changed to the same team in one packet. `Capture::incomplete` means that credits can be missing, for example because a part is missing or the team of a player is not known.

## Result

The game's own message with the result is not recorded. `Outcome` holds the records that exist:

| Record | Meaning |
|---|---|
| `without_tickets` | The usual cause of the end. Both teams can reach 0 |
| `debriefing` | A client is sent to its results. In client recordings also when the recorder leaves early |
| `recorder` | Client recordings only: whether the recorder's team won |
| `win_awards` | How many players of each team got an award that only winners get. This rests on recordings alone |

`Outcome::winner` uses only the last two. It names a winner in 81 of the 127 recordings. In all of them the other team has no tickets left. For the others it returns `OutcomeGap`, because the recorder left early, a part is missing, or no record names a winner. A `Fail` of the recorder's team alone does not make the other team the winner.

## Missing context

- A state before the first record is `MissionGap::NotObserved`, and one after the end of the list `MissionGap::Ended`.
- A time in a [missing part](reconstruction.md#missing-parts-in-the-middle) or before a seek entry has no state. The first values after it have no `before`, and objectives get the next `occurrence`.
- If another definition takes over an index, the state of the old objective is `MissionGap::Replaced`.
- A time [over which the clock goes back](reconstruction.md#times-over-which-the-clock-goes-back) is `MissionGap::Untimed`. So is one between the clocks around a packet without a clock, if the packet holds a value of the same team, objective or the match. A lookup by packet has no such gap.
- `Mission::unresolved` counts values of objectives whose definition was not recorded yet.
- Mission units are vehicles without an owner in `Report::vehicles`. No record joins one to an objective.
