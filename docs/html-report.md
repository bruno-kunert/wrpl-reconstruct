# HTML report

The `html_report` example writes one page that opens from disk in Firefox and Chromium. It loads nothing from the network and an existing file is never replaced.

```sh
cargo run --release --example html_report -- [--names] [--every SECONDS] OUT.html PART.wrpl...
```

`--every` sets the interval of the world states, 30 seconds by default. `--names` adds player names and chat text. The page always contains slots, vehicle models and positions. It never contains account IDs or the session ID. Treat it like the recording itself.

## Layout

| Area | Content |
|---|---|
| Player, vehicle and search | Filters for the timeline, the movement plot and the world state |
| Categories | Which rows the timeline shows. Hover over or focus one for its meaning. |
| What the entries count | Every kind of entry with its total, identical copies, vehicles and a breakdown |
| Timeline | One row per event. Click it for the source packets and decoded values. |
| Movement | Recorded samples of the selected player or vehicle. Lines are not drawn between them. |
| World state | Vehicles and positions at the selected time, with the age of each value |
| Players | Latest statistics, compared with the stored results |

Orange marks reconstructed values. These come from comparing or joining records.

## Timeline sentences

| Sentence | Basis |
|---|---|
| `Player (vehicle)` | The owner claim of the vehicle that the entry names. For awards, statistics and chat, the vehicle established at that entry. |
| `spawned in` | A respawn message for a vehicle that its owner's current or next reference names |
| `has vehicle`, `changed vehicle` | A player reference with a matching owner claim |
| `is marked as a bot by the game` | The [bot flag](player-history.md#bot-flag) of the slot at that time. It can change |
| `hit` | A hit context. `exact HP` comes from the client's copy of the same hit, `HP grades` from the hit context. |
| `received kill credit for` | The credited slot of the Kill message. It does not say who dealt the damage. |
| `recorded offender vehicle` | The vehicle name of a message whose offender unit does not resolve |
| `Severe` or `Critical damage notice` | A message without health values. Its criteria are unknown. |
| `was destroyed` | The recorded state became dead. Not a player's death. |
| Chat sender | The only slot whose recorded name equals the sender |

Rows combine entries only by recorded keys. These are identical copies, a client's copy of a hit, a death and the state that reported it, a reference and its later binding, and consecutive records of one kind about one subject at one time.

## Limits

- The page has [limits](validation.md#limits-on-input-and-output) on its content and states what it omits. A page that would exceed 64 MiB is an error and leaves no file. World states end after 4 hours.
- A file cut off inside its packets gives an error and no page. So does an unreadable last results section. Results of earlier parts are not read, so damage in them is not reported.
- Movement plots use raw world axes, not the map grid.
- Packet times are not verified to share a start with the game's replay clock. Compare intervals.
- If the clock goes back, the [times that it goes back over](reconstruction.md#times-over-which-the-clock-goes-back) have no world state, and the final state shows no ages.
