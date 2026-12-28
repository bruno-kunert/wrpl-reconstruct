# Player histories

What `Combat::players` assigns to a player, and with what evidence. Numbers refer to the [127 recordings](validation.md#recordings).

```rust
let options = Options {
    max_timeline_events: 1_000_000,       // required
    max_weapon_observations: 10_000_000,  // firing
    max_projectile_samples: 2_000_000,    // projectiles
    ..Options::default()
};
let report = reconstruct(&recording, options)?;
let combat = report.combat();
let players = combat.players().expect("timeline requested");
for player in players.of_slot(PlayerSlot(2)) {
    for entry in &player.history {
        // entry.event, entry.vehicle, entry.current, entry.source
    }
}
```

[`player_timeline`](../examples/player_timeline.rs) is a complete example.

| Question | Call |
|---|---|
| Players, the accounts of a slot, its holder at a packet or time | `Players::list`, `of_slot`, `at` |
| Everything about a player in packet order | `Player::history` |
| Vehicles in turn, and the one at a packet or time | `Player::vehicles`, `vehicle_at` |
| A statistic over time, with its packets | `Player::statistic`, `statistic_at` |
| Final results | `Players::results` |
| What the histories can lack | `Players::sources` |
| Records that lead to no player | `Players::unassigned` |

## Assignment

- A player is one account at one slot. If another account takes the slot, a second player begins with the packet that names it. The time of the change itself is not recorded.
- Lookups return a `HistoryGap` where the value is not known: in a missing part and after it until the account or value is recorded again, after the timeline ended, at times over which the clock goes back, or if a packet without a clock leaves the order open. A packet index avoids the last two cases.
- A record belongs to a player if it names the slot, a vehicle whose owner claim names the slot, or a projectile that such a vehicle launched.
- `PlayerEntry::vehicle` is the vehicle of the record and `current` the one established for the player at that packet. They differ for wrecks and missiles in flight.
- `current` needs the player's reference and the vehicle's owner claim. Otherwise `VehicleGap` gives the reason.
- Only earlier records are used. The exception is the projectile of a launch message, which comes from its creation.
- An owner claim says whose vehicle it is. It does not prove who aimed or fired.
- After a [missing part](reconstruction.md#missing-parts-in-the-middle), entries of an account that was not recorded again are marked with `PlayerEntry::unconfirmed`. `Player::statistic` leaves their values out.

## Kinds of evidence

| `Basis` | Meaning | Examples |
|---|---|---|
| `Action` | A message that the player's vehicle did something. Not proof of an input | respawn, firing, launch |
| `Report` | A message about something that happened or was credited | hit, kill message, award |
| `State` | A recorded state | first vehicle state |
| `Transition` | Two states, or a reference and a claim | vehicle established, death |
| `Statistic` | A counter changed | score, deaths, captures |

A kill message, the death of a vehicle and a change of a counter are separate entries. A kill message names no projectile or hit as its cause.

## Not covered

- Joining, leaving and choosing a vehicle or weapon. The recording has no message for them that is understood.
- Repairs, reloads, remaining ammunition, scouting and crew. The parser decodes several of these messages, but this crate does not assign them.
- Who took part in a capture, beyond the [recorded credit](mission.md#captures).
- Chat, which holds a display name and no player reference.
- Hits that the recording leaves out. Client recordings hold only what the server sent to the recorder.
- 387 hits in six tank battles name a player's tank as offender but a bomb or rocket of an aircraft without an owner. They are `HitProjectile::Other`, and the launch is in no history.

A complete history of a recording is therefore not a complete list of a player's actions.
