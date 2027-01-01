# Vehicle state

What `Report::vehicle_states` holds, how well each meaning is supported, and what the recording does not say. Without `Options::max_vehicle_states` nothing of it is decoded or kept.

```rust
let options = Options { max_vehicle_states: 1_000_000, ..Options::default() };
let report = reconstruct(&recording, options)?;
let states = report.vehicle_states.as_ref().expect("requested above");
if let Some(vehicle) = states.vehicle(episode) {
    let at = Moment::Time(154_000);
    for weapon in &vehicle.weapons {
        match vehicle.load_at(weapon.weapon, at) {
            Ok(load) => println!("{:?}, {:?} ms old", load.value.rounds, load.age_ms(154_000)),
            Err(gap) => println!("not known: {gap:?}"),
        }
    }
    for repair in vehicle.repairs() {
        println!("{:?}", repair.is_completed());
    }
}
```

[`vehicle_state`](../examples/vehicle_state.rs) is a complete example. Without arguments it reads a synthetic recording.

## What is recorded

**Confirmed** has static evidence from the game client and evidence from recordings. **Supported** has one strong source. "Tank" is unit type 3, "ship" is type 5. The wire format is in the [WRPL specification](https://github.com/bruno-kunert/wrpl/tree/v0.3.0/docs/format).

| Value | Meaning | Confidence |
|---|---|---|
| `Load::rounds`, `by_set` | Remaining rounds with the loaded one, absolute | Confirmed. `None` for no limit is supported |
| `Loading::bullet_set`, `next_bullet_set` | The set that the next shot takes, and the one selected for loading next | Confirmed |
| `Loading::start_seconds`, `ready_seconds` | Start of loading, and when the weapon can fire again | Confirmed |
| `repair`, `Repair` | Countdown of a repair, its end and the parts restored with it | Confirmed |
| `replenishment` | Countdown until the vehicle gets more rounds, for nine groups of weapons | Supported |
| `Crew::alive`, `members` | Crew left, and the positions with their occupants | Confirmed |
| `CrewMember::replacement_seconds` | Time until another member takes the position | Supported |
| `healing`, `healing_part`, `Crew::healing_ready_seconds` | Healing of a crew part, and when it can be used again | Confirmed |
| `regenerating` | The health of any crew part of a tank rises on its own | Confirmed |
| `fire` | The burning parts | Confirmed |
| `extinguisher` | Extinguishers left, the time until extinguishing ends and from when on the next one can be used | Confirmed. `crew_busy_seconds` is supported |
| `stowage` | Places with rounds or boxes, and timers | Places confirmed. That a timer belongs to a transfer between places is supported |
| `restored` | Reports of restored parts, by whatever cause | Confirmed |

### Where it is available

| | Server recordings | Client recordings |
|---|---|---|
| Rounds and loading of tanks and ships | All with a weapon of their own | Only the recorder's vehicle |
| Rounds of aircraft | All, also by set | All, without sets. The recorded sets are out of date |
| Loading of aircraft | No | No |
| Crew, repairs, replenishment, healing, fires, extinguishers, stowages of tanks | Yes | Yes, for all vehicles |
| The same of ships | Yes | Fires and extinguishers were not found. No client recording of a naval battle was available |

## Reading a state

- A value that repeats is one `Span` with its first and last packet. `Span::age_ms` is the time since the last record. An old value is the latest one recorded, not necessarily the present one.
- The `_at` lookups take a packet or a time. For several lookups at one time, use the packet of [`Report::resolve`](reconstruction.md#states-at-any-time).
- Without a known value the answer is a `StateGap`, never a default: `NotObserved`, `Removed`, `MissingPart`, `AfterEnd`, `Ended` (a limit) or `Untimed`.
- States belong to an [episode](reconstruction.md#identity). A new vehicle with the same ID or unit index begins without any. A respawn in the same entity keeps the episode. Then the last record before it stays the latest until the next one. In the recordings, no repair, countdown, fire or lost crew position of the earlier life stayed the latest for more than 0.1 s. Counts of rounds and idle values did.
- The death of a vehicle clears nothing. A destroyed vehicle can keep a fire or a countdown as its last record.
- Nothing crosses a missing part. After `reconstruct_from_seek` no vehicle is known, so there are no states.
- Records that name no live vehicle are counted in `unresolved`, and those that do not decode or hold an impossible number in `decode_errors`.

## Countdowns

A countdown does not prove by itself that something happened. The end tells more:

| | Completed | Otherwise |
|---|---|---|
| `Repair::is_completed` | The time ran out and parts were restored with the end | `false` if it ended with time left or without a part, `None` if the end is not recorded, or late and without a part |
| `Extinguishing::is_completed` | It ended at its time. Other parts can still burn | `false` if it ended with time left, `None` if the end is not recorded or late |
| `Replenishment::ends` | `RanOut`. New rounds nearly always came with it, but only `Load` shows them | `Paused`, `Stopped`, `Changed`, or `None` if the records end first |
| Healing | `healing_ready_seconds` is set at the same time | The countdown ends without it |

- If the clock goes back before the end, the first three are `None`.
- In the 127 [recordings](validation.md#recordings), all 4,776 repairs whose time ran out restored parts. A restored part belongs to at most one repair. Parts that are restored one by one while a repair runs are only in `restored`, because regeneration and healing restore parts too.
- A replenishment can stand still. No record comes meanwhile, so the clock does not tell how far it came. `Countdown::last_seconds` does.
- A time left that rises, by however little, begins another span. A small rise is `Changed`, not the end of one countdown and the start of the next.
- Smoke grenades, torpedoes and bombs have countdowns, but mostly no count of rounds.

## Limits of the meaning

- **Rounds.** For tanks and ships, the first count is what the vehicle brought, and no later one was higher. The capacity is not recorded. Not every loss is a shot, and one record can hold several shots. The recording names neither ammunition nor weapon. `WeaponPlace` is a turret slot or a place in the vehicle's list, no weapon type.
- **Loading.** `start_seconds` moves on while loading is held up, and it can go back, so a new start alone is no shot. No `ready_seconds` does not mean ready. That the time has passed does not mean that a round is left or that the gun works.
- **Crew.** The roles of the positions are not recorded. Positions of ships are groups, and `alive` counts all crew.
- **`CrewMember::regenerating()`** is a flag of one position in the last crew layout. A change of it alone usually sends no layout, so it is often out of date: in 45 of 156 cases it was still set after the regeneration had ended. Use `VehicleHistory::regenerating`, which has its own records.
- **Fires.** The cause is not recorded. Fires also end by themselves, so the end of a fire does not mean that it was put out. Whether the player or the game began to extinguish is not recorded either.
- **Extinguishers.** Ships put out fires without a count, which is always 0.
- **Stowages.** When a timer was due within 0.12 s of the next record, one place was filled and another one emptied in 17,486 of 18,021 cases. When it was overdue, that was rare (104 of 2,778). Which places are a ready rack, where they are and how much they hold is not recorded. The order of the places is only an order. After the loss of a crew member, a timer can begin again without a record here.
- **Repairs.** The request of a repair, the reason why one stopped and the cause of other restored parts are not recorded. Part numbers have no names without game assets.

## Cost

Times of a default report and of one with `max_vehicle_states`, medians of 7 runs under the [conditions of the other measurements](validation.md#performance), with a development version of this release:

| Recording, size of its files | Without | With states | Values | Memory of the states |
|---|---:|---:|---:|---:|
| Client, ground, 4.5 MB | 0.199 s | 0.208 s | 6,118 | 1.6 MiB |
| Server, ground, 15.5 MB | 0.750 s | 0.920 s | 10,384 | 2.4 MiB |
| Server, ground, 21.5 MB | 0.217 s | 0.286 s | 4,983 | 1.1 MiB |
| Server, naval, 19.7 MB | 0.948 s | 1.243 s | 43,942 | 8.7 MiB |
| Server, naval, 12.2 MB | 0.568 s | 0.682 s | 62,640 | 11.9 MiB |

None of the 127 recordings has more than 67,591 values. The peak memory of the process rose from 12 to 24 MiB. In a separate run over all of them, with other programs active, the mean time rose from 0.64 to 0.89 s. Without the option, the CLI took the same time as that of 0.3.0 within 0.03 s in four recordings, run in turns.

`max_vehicle_states` counts values, not records that repeat one. All states count against `max_retained_bytes` as well, with the lists inside them. If either limit is reached, all lists of states end together. `VehicleStates::ended` names the packet, and later lookups give `StateGap::Ended`.
