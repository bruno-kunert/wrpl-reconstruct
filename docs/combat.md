# Weapons and projectiles

What `Report::weapons`, `Report::projectiles` and `Report::combat` hold, and what each relation rests on. Numbers refer to the [127 recordings](validation.md#recordings).

```rust
let options = Options {
    max_timeline_events: 1_000_000,
    max_weapon_observations: 10_000_000,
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

**Camera and aim.** `View` is no input event, no direction of a barrel and no target. Some vehicles of players and all client recordings have none.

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
