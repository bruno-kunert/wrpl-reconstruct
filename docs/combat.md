# Weapons and projectiles

What `Report::weapons`, `Report::projectiles` and `Report::combat` hold, and what each relation rests on. Numbers refer to the [127 recordings](validation.md#recordings).

```rust
let options = Options {
    max_timeline_events: 1_000_000,
    max_weapon_observations: 10_000_000,
    // Turret angles are most observations of ships and not necessary here.
    weapon_records: WeaponRecords { firings: true, ..WeaponRecords::NONE },
    max_projectile_samples: 2_000_000,
    ..Options::default()
};
let report = reconstruct(&recording, options)?;
let combat = report.combat();
for vehicle in combat.vehicles() {
    for projectile in combat.projectiles_of(vehicle.info.episode) {
        let launch = combat.launch_of(projectile);
        let hits = combat.hits_of(projectile);
    }
}
```

[`combat`](../examples/combat.rs) is a complete example. `Combat` borrows the report. It decodes nothing and changes nothing. What was not requested is absent.

## Weapon observations

`Options::weapon_records` selects turret angles, firing, views and sensor targets. All are on by default. What is not selected neither counts against the limit nor needs memory.

| Observation | Recorded in | Notes |
|---|---|---|
| `TurretState` | ground and ship motion records | Current and commanded angles of each turret slot |
| `Firing::SingleShot` | server and client | Names a weapon number |
| `Firing::Trigger` | server and client | Pressed or released. Does not count shots |
| `Firing::Bullet` | server, partly client | Start position and velocity. One shot can have several bullets, see `VehicleWeapons::shots` |
| `Firing::Launch` | server and client | Launch message of a missile, rocket, bomb or similar |
| `View` | server only | Camera and aim of the client that controls the vehicle |
| `TargetTrack` | motion records | What a sensor or sight holds |

**Turret angles.** `Turret::current` is where the turret points, in steps of 1.42° truncated towards zero. `Turret::commanded` is where it is being driven to. It is not a finer value of `current`, because the two differ while the turret turns. In 5,057 shots of tanks, the bullet leaves within a median 1.1° of `current`.

Angles are relative to the mount of the slot. For slot 0 of tanks the mount is the hull of the same record, so `TurretAngles::direction` gives a world direction. Other slots can be mounted on another turret, and the recording does not say on which. Names of slots and muzzle positions are not recorded.

**Camera and aim.** `View` holds what the client of the controlling player sent and the server passed on. It is no input event, no direction of a barrel, no target and no record of what the player saw.

- `Report::view_at` gives the latest record of a vehicle at a packet or time, and [`Player::view_at`](player-history.md) that of the player's vehicle. `Observation::freshness` tells its age. Without one, `ViewGap` gives the reason.
- `View::aim` is the direction that the client sends for the gun. For tanks that fire through a sight, it is a median 0.04° from the velocity of the bullet. It was not compared for ships and aircraft.
- Client recordings have none. In server recordings, none of the 1,735 vehicles of bots that were alive for over 30 s has any.

| Value | Step | Interval, median (90th, 99th percentile) |
|---|---|---|
| Aim | 0.088° azimuth, 0.044° elevation | Tanks and ships 123 ms (143, 166), aircraft 102 ms (123, 144) |
| Camera | Up to 0.9°, place 1.5 cm | In the same record |
| Turret, current | 1.42°, cut towards zero | 41 ms (42, 61) |
| Turret, commanded | 0.0055° | In the same record |

A movement between two records is not recorded, and neither is the delay between the screen of the player and the server.

**Targets.** Most tracks name no object. The position belongs to the time of the measurement, which can be minutes old. A track does not show whom a player aims at.

## Projectiles

A projectile is an entity from its creation to its removal. IDs can be reused, so `Projectile::episode` includes the packet of the creation. Rounds of guns are no entities and have no trajectory.

| Class | Recorded trajectory |
|---|---|
| Guided missiles and bombs | Yes. In server recordings usually every 42 ms |
| Mines | Positions only |
| Unguided rockets and bombs, torpedoes, countermeasures, dropped stores | No. Only launch, explosion and removal |

- Explosions are recorded by servers only. In client recordings, removal is the only end, also after a hit.
- `ProjectileMotion::target` is the guidance's own estimate of a place. It names no vehicle and can be kilometres from every aircraft. The identity of the target is not recorded.
- `Projectile::props` identifies equal ammunition within one recording. The recording does not name it.
- A trajectory can have gaps, for which `Projectile::longest_gap_ms` gives a measure. Two server recordings stop sending some guided bombs and missiles long before the explosion.

## Relations

| Relation | Basis |
|---|---|
| Projectile and launcher | Recorded. The creation names the vehicle |
| Projectile and player | Reconstructed from the launcher's owner claim at the creation |
| Projectile and samples, explosion, removal | Recorded. The full entity ID at the packet |
| Projectile and hit | Recorded. The hit names the projectile's ID, and its ammunition has to agree |
| Projectile and launch message | Reconstructed. Same vehicle, same weapon and matching simulation time |
| Projectile and turret slot | Recorded by a few hit cameras. For other projectiles of the same weapon supported |
| Projectile and kill, damage or death | None. No message names the projectile as the cause |
| Shot and bullet, shot and turret slot, shot and hit | None |

Nothing is joined by distance or by order in time. If two launch messages fit a projectile, or two projectiles a message, the result is `Launch::Ambiguous`.

Weapons have several names in the recording: `WeaponKey`, `WeaponNumber`, `WeaponPosition`, `TurretSlot` and `Trigger`. They are different types because none can stand for another.

### Missing records

A launch link holds only because nothing else fits, so it needs every record that could.

| Relation | If a record that matters is omitted or not readable |
|---|---|
| Launch message | `Launch::Incomplete` with the one known message that fits, if any |
| Turret slot of the same weapon | `TurretLink::Incomplete` |
| Turret state before a launch | `None` after the end of the list |
| Hits of a projectile | `Combat::hits_incomplete` tells whether there can be more |

In a recording with a missing part, every launch link is `Launch::Incomplete`, wherever the part is. The time between a message and its creation has no known limit, so none is assumed.

## The flight of a hit

`HitDetail::flight` and `ClientHitDetail::flight` hold what a hit message says about its projectile. The [WRPL specification](https://github.com/bruno-kunert/wrpl/blob/v0.2.3/docs/format/damage.md) describes the fields. The checks used 63,246 hits.

| Quantity | Field | Confidence |
|---|---|---|
| Direct hit or explosion | `is_explosion` | Confirmed |
| Straight distance from the launch, m | `distance_from_launch` | Confirmed. For explosions of rounds with a recorded bullet it equals the distance from the start of the bullet to the explosion. For direct hits by rounds of tanks it ends a median 1.8 m horizontally from the centre of the vehicle that was hit. For projectile entities it begins up to 11 m before `Projectile::created` |
| Speed at the hit, m/s | `speed` | Supported. Compared with recorded speeds of missiles only |
| Direction of the flight, world axes | `direction` | Supported. In direct hits it can include a part of the victim's motion, a median 6° on aircraft |
| Start of a gun's round: horizontal and vertical speed, altitude | `start` | Confirmed for tanks and ships by 21,916 rounds with a recorded bullet |
| Place of the projectile | `HitDetail::position` | The explosion. For a direct hit the last simulated place before it, up to 0.2 s of flight short of the impact |

- **Not established:** the exact place and velocity of an impact, and the shot that a hit came from.
- **Not recorded:** the length of the flight path. The message has a field that the game calls `travelDistance`. It is counted in nominal simulation steps and can be shorter than the straight line, so it is not in this API.
- `distance_from_launch` is not the distance between the vehicles. Both move, and the launch of indirect fire is kilometres away from the vehicle that the message names.
- `start` is `None` if an entity with the number of the projectile was created before the hit, because the message does not hold the launch of every projectile entity. `Projectile::created` does. It is also `None` where such an entity could be unknown: after a missing part, after a seek entry or if entity packets do not decode.

## Counts

| | Server | Client |
|---|---:|---:|
| Guided missiles | 2,147 | 1,925 |
| with a launcher | 2,147 | 1,925 |
| with exactly one fitting launch message | 2,031 | 1,869 |
| with samples | 2,147 | 1,921 |
| without a gap above 0.25 s from launch to explosion | 2,064 | 0 |
| Hits joined to a projectile | 1,062 | 87 |
| Hits without a projectile, mostly by rounds of guns | 61,612 | 485 |

These count what was recorded. Whether a recording holds every launch of the match is not known, above all for clients.
