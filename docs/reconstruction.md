# Reconstruction semantics

This page defines what the reported values mean. The wire format itself is described in the [WRPL specification](https://github.com/bruno-kunert/wrpl/tree/v0.3.0/docs/format). Measured statements refer to the recordings listed in [validation](validation.md).

## Principles

- A recording is read once, from part 0 along its continuation links.
- Only recorded observations change the state. Nothing is interpolated, extrapolated or guessed.
- Every state value, event, track point and timeline entry names its source packet.
- `Provenance::Observed` means decoded from one complete record. `Provenance::Reconstructed` means recovered from a delta, a join or two recorded values.
- A missing value is `None`. Gaps are counted in `Coverage` and `Timeline::issues`.

## Time

Times are packet-clock milliseconds. Packets without a clock are marked, not placed at zero. A cutoff includes every packet at that time.

`CutoffStatus` tells whether a requested time could be located. A time beyond the end, in an incomplete tail or [over which the clock goes back](#times-over-which-the-clock-goes-back) gives no state. `Observation::freshness` separates a value recorded at the cutoff from a last known one and gives its age.

## States at any time

`Options::snapshot_times_ms` gives states at times that are known before the pass. For any other time, `Options::max_world_changes` keeps the changes of the world. Movement comes from the tracks, so `max_track_points` has to hold them for all vehicles.

| Question | Call |
|---|---|
| World at a time or after a packet | `Report::world_at` |
| One vehicle | `Report::vehicle_at` |
| One packet for several lookups | `Report::resolve` |

- `resolve` gives the last packet up to a time. Pass it to `Players::at`, `Player::vehicle_at`, `VehicleWeapons::at`, `Mission::team_at` and the others. They then show the same moment, and lookups by packet are faster.
- By time, the state is the one of `snapshot_times_ms`, or there is none for the same `CutoffStatus`. Nothing is interpolated.
- The history ends at the first change or motion sample that is not kept. From there on the answer is `CutoffStatus::NotRetained`, never an older state.
- `world_at` puts a state together for each call, in 40 to 400 µs in ten recordings. `vehicle_at` takes less than 1 µs.

[`playback`](../examples/playback.rs) is a complete example.

### Times over which the clock goes back

A time names a state if one cut through the packets has every clock up to the time before it and every later one after it. Packets are never sorted by their clock.

```text
packet   0   1   2   3   4   5
clock   10  30  20  25  40  50
```

At 25 ms, packets 0, 2 and 3 are past, but not packet 1 between them. No cut exists from 20 to 29 ms. From 30 ms on, there is one again for each time.

- `Report::regressed_times` gives these ranges, here `20..30`. It is usually empty. The end of a range is the first time after it that the clock does not go back over.
- Every lookup by time refuses the same times: snapshots and summaries, `resolve`, `world_at` and `vehicle_at` with `CutoffStatus::ClockRegression`, the lookups of players, statistics, camera, aim, client camera, aircraft telemetry, vehicle states and the mission with `Untimed`, and `VehicleWeapons::at` with `None`.
- Other reasons come first: `BeforeEntry` or `MissingPart` before a [seek entry](#seek-entry), and `MissingPart` in a [missing part](#missing-parts-in-the-middle) or on both sides of it.
- A lookup by packet always names one state. To play a recording, resolve each time once and pass the packet on. In a range, keep the last resolved packet or go on at the end of the range.
- Of more than 1,024 ranges, the last one covers all others and the times between them. This only refuses more.

A packet without a clock can also leave a time open. `resolve`, `world_at` and snapshots include such packets before the next clock, and `resolve` and snapshots say so. The mission is `Untimed` between the clocks around the packet if it holds a value of the same subject. Lookups of players, camera, aim and vehicle states are `Untimed`, and turrets `None`, while the next value in their list has no clock. This can be longer than necessary.

### Times after the recording

`Report::highest_ms` is the highest clock. If the recording ends after the clock went back, `Summary::through_ms` of the final state is lower.

| Lookup by time | After the highest clock |
|---|---|
| Snapshots, summaries, `resolve`, `world_at`, `vehicle_at`, sampled export | `CutoffStatus::BeyondObservedTime` |
| Vehicle states, client camera, aircraft telemetry | `StateGap::AfterEnd` / `CameraGap::AfterEnd` / `TelemetryGap::AfterEnd` |
| Players, statistics, bot flag, camera, aim, turrets and mission | The last recorded value |

Other reasons for a gap stay the same after it, such as a removed vehicle, a replaced account, a list that ended, a missing part or a packet without a clock. If the recording ends without its end marker, the first group has no state from the highest clock on (`IncompleteTail` at that clock), while the others give the last value.

Use `resolve` to tell a time after the recording from one in it.

## Identity

| Identity | Meaning |
|---|---|
| `Episode` | A full ECS entity ID and the packet that created it. IDs can be reused, so the ID alone is not enough. |
| `PlayerSlot` | A slot of this recording. Not a person or an account. Another account can take the slot later. |
| `UnitIndex` | An index in the unit table. Messages and motion records use it. It is resolved against the live bindings at the packet. |

An entity episode is a period of visibility. Its start and end are not necessarily a spawn and a death. A reference that names no single live episode keeps the reason, such as `Unbound`, `Ambiguous` or `NotObserved`.

## Vehicles and players

UnitStorage identifies an entity as a vehicle and gives its model, type and owner claim. Models are recorded native paths. Some vehicles are placeholders with the model `dummy_plane`.

`Association::Resolved` needs three agreeing records:

- the player's reference names the live episode,
- the vehicle's owner claim names the slot,
- the vehicle claims to be its owner's current one.

A reference can arrive before its vehicle. It then stays pending and binds to the first creation of exactly that ID.

An owner claim is not proof of control. A missing owner does not mean that a vehicle is AI.

## Lifecycle

`UnitState` holds the recorded state. Values of 2 or more count as dead.

| Event | Meaning |
|---|---|
| `VehicleIdentified` | A vehicle entity appeared in the recording. |
| `UnitStatusObserved` | The first or a changed state. |
| `VehicleDied` | The state changed from alive to dead. |
| `VehicleRevived` | The state changed from dead to alive in the same entity. |
| `VehicleRemoved` | The entity left the recording. Not a death. |

A vehicle whose first recorded state is dead has no `VehicleDied`. This is common in client recordings. `Metric::VehicleFirstObservedDead` counts it.

A dead vehicle can stay in the world and keep moving. Its owner can still refer to it.

## Movement

Tracks hold recorded samples of three carriers. These are the aircraft record and the ground messages `0xF074` and `0xF073`. Their histories are never merged.

Packed ground positions lack the height datum of the level. `PositionFrame::DatumRelativeHeight` marks them. A sample is what the recording holds, not what the game displayed. The optional pose block of a ground record is left to the parser, in `wrpl::ground_sync::Motion::poses`.

## Gameplay timeline

Entries are recorded messages, lifecycle and reference changes, or differences between two snapshots. They are in packet order and not linked to each other here. A kill, a death and a counter change stay separate entries. [Weapons and projectiles](combat.md) and [player histories](player-history.md) describe the links that records support.

`GameplayEvent::repeat_of` marks an identical message at the same packet clock. Repeats are kept.

Server recordings give post-hit health as a 4-bit grade. Exact values come only from `ClientHit` in client recordings. A change inside one grade is not visible.

### Comparing counts

Each kind counts something different, so totals are not expected to agree. Below, a *life* is one vehicle between two respawn messages or revivals.

| Count | What it is |
|---|---|
| `VehicleIdentified` | Vehicle entities, including placeholders and mission units |
| `UnitStatusObserved` | First and changed states, including those also listed as died or revived |
| `VehicleDied` | Lives that ended while a living state was known |
| `UnitRespawned` | Spawns of any unit. The message can precede the creation of its entity. |
| `Kill` | Kill messages. The victim can be a mission unit or a projectile. |
| `UnitDead` | Death notices. Aircraft can receive several per death. |
| `Hit` | Hit contexts. Not every hit is recorded. |
| `DamageChanged` | Differing health snapshots, not hits |

Measured on 65 recordings:

- 2,678 of 2,695 dead lives of owned vehicles have exactly one Kill. The other 17 have none.
- 320 of 678 dead lives of vehicles without an owner have no Kill.
- Server recordings usually hold two identical copies of a hit context. A copy of a hit that lowered a part describes the same hit, because its exact health before the hit is unchanged.
- `deaths` rose within 1 s for 2,620 of 2,674 Kills of owned vehicles, where one account held the slot. 28 others happened in the last 15 s. The remaining 26 victims were drones, launchers and radars that no player reference named. A dead owned vehicle is therefore not evidence of a player's death.

### Unexplained differences

- Why many mission units die without a Kill. In one recording most of these deaths come in pairs from both teams about 5 s apart.
- Why a kill counter rose 40 times without a Kill credited to that slot. Another Kill was recorded at most 100 ms earlier each time.
- Why 26 credited Kills of mission ground units did not raise the credited counter.
- Why 17 owned vehicles died without a Kill.
- Why aircraft receive further death notices.

Use the final statistics for scores and player deaths. No count gives a complete number of hits or shots.

## Statistics and results

`PlayerRecord` holds the latest recorded counters of one account at one slot, with the first and latest packet of each. [`Player::statistic`](player-history.md) gives the values over time. `Report::final_results` reads the results section of the last visited part that has one. Results of earlier parts are neither read nor checked. `FinalResults::join` finds the record of each row, only by a unique positive account ID. If a replaced record was not kept (`TimelineIssue::PlayerRecordOmitted`), no account is known to be unique and no row is joined.

`FinalResults::is_final` is false when the results come from an earlier part or the recording is incomplete. They are then an earlier snapshot. `FinalResults::status` is the result of the recorder's team in client recordings. In server recordings it says nothing about the teams. See [the result of a match](mission.md#result).

## Incomplete recordings

| Case | Behavior |
|---|---|
| The part that the last link names is missing | The pass stops before the gap. `Report::reached_end` is false. `Report::completion` names the missing part in its outcome and lists later parts as unvisited. |
| A link leaves out parts | The pass goes on, but [nothing from before the gap is live after it](#missing-parts-in-the-middle). `Report::part_gaps` lists the gap and `Report::reached_end` is false. |
| Part 0 is missing | The pass visits no part and the state is empty. |
| A file is cut off inside its packets | There is no report. If the header places results beyond the end of the file, `Recording::from_paths` already fails, and the CLI names the input by its position. Otherwise the pass fails, and `RecordingError` names the part and the last packet read. Leave the damaged last part out to get the state before it. |
| A file is cut off inside its results | The state is complete. If no later visited part has a results section, `Report::final_results` fails and the CLI exits with status 3. Otherwise the damage is not reported. |
| The packet clock goes back | [The times that it goes back over](#times-over-which-the-clock-goes-back) have no state. All others and the final state remain. |
| A payload does not decode | It is counted as an issue. The pass continues. |

`Report::is_clean` is false for a missing part and for a clock that goes back. It ignores payloads that do not decode, and the CLI still exits with status 0 for them. Check `Coverage::issues` and `Timeline::issues`.

`RecordingError::is_truncated` tells that data ended before a recorded length. A damaged length in a complete file looks the same.

### Missing parts in the middle

The successor of a server's part 0 is 1, and of an odd part the next odd one. A client's successor is taken to be the next number, because no client recording with several parts was available. If clients number like servers, a complete one is reported with gaps, but no gap is overlooked.

Entities can be removed, IDs reused and owners changed in a missing part, so everything known ends there:

- States after a gap have `StateScope::SinceMissingPart` and hold what was recorded since. References to older entities give `EntityGap::BeforeEntry`.
- A time between the last clock before the gap and the first one after it has no state (`CutoffStatus::MissingPart`). A time that packets on both sides have has none either. A lookup by packet tells the sides apart.
- No track or health comparison continues, and ground deltas need a new base.
- The account of a slot is unknown until it is recorded again. A `PlayerRecord` keeps only values from times when its account is known. A name, team or statistic recorded in between belongs to no record. Statistics that change in between are timeline entries that name the slot.

No available recording has such a gap. Synthetic tests cover it for both formats and recorders.

### Seek entry

Server recordings contain seek snapshots. `reconstruct_from_seek` starts at one of them. The snapshot holds player references, reflected unit states and the state of the mission, but no entities, vehicles or motion. Weapon observations and projectiles therefore belong to no vehicle. The report is always partial and each summary carries `StateScope::SinceSeekEntry`. Use it to inspect a snapshot, not to get a world state.
