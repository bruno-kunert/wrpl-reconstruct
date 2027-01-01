# Client camera and aircraft cockpit telemetry

Client camera data (`0xD043`, `0xD045`) and aircraft cockpit telemetry (`0xD04A`) are available **only in client recordings** (0 occurrences in observed server recordings). Exception: server recordings can emit `0x5803 / 0xD044` with the `0xFFFFFFFF` (`-1`, no-camera) clear sentinel, which is recorded as `None` in `ClientCamera::mode_changes` rather than an active camera pose or mode.

- **Client camera** (`0xD043`, `0xD045`, `0xD044`), enabled with `Options::max_client_camera_samples` and returned in `Report::client_camera`.
- **Aircraft cockpit telemetry** (`0xD04A`), enabled with `Options::max_telemetry_samples` and returned in `Report::telemetry`.

Both options default to `0` (disabled). When disabled, neither stream is decoded or retained, and the rest of the `Report` is unchanged. Both histories count against `Options::max_retained_bytes`.

## Client camera

`client_camera::ClientCamera` is a separate data source from server-only `weapons::View` (`0xF0CC`) with different semantics: server `View` appears only in server recordings and carries per-vehicle client-sent controller aim and camera vectors (not necessarily what the player saw); `ClientCamera` appears only in client recordings and carries the recording player's client camera pose at ~24 Hz.

### Coordinate conventions

- `CameraSample::rotation` is a world-space unit quaternion `[x, y, z, w]` with `+Z` forward, `+Y` up, and `+X` side (`dot(right × up, forward) = +1`). `forward()`, `up()`, and `right()` compute the orthonormal basis vectors and return `None` for non-finite or degenerate inputs.
- `CameraSample::world_offset` is the world-axis offset `cam_world_pos - ref_world_pos` in metres.
- `CameraSample::local_offset` is the camera arm offset in the reference vehicle's local body frame in metres (`[0, 0, 0]` in fixed optic/sight modes).
- `CameraSample::aim_direction` is the recorded world-space aim/look direction (or `[1, 0, 0]` when inactive).
- `CameraSample::projection_scale` is `wk = 1 / tan(angle / 2)`, exposed in degrees via `CameraSample::fov_degrees()`. **Whether this angle is horizontal, vertical, or aspect-normalized reference FOV across different display aspect ratios is unresolved.**

### Safe reference resolution

`world_offset` is only meaningful relative to the entity that the recorder used as its reference at that packet. `CameraSample::reference` (`CameraReference`) preserves the reference state explicitly:

| Variant | Meaning | `reference_episode()` / `world_position(...)` |
|---|---|---|
| `Hero(ep)` | `flag_6 == false`, live owned local hero episode not known dead | `Some(ep)` |
| `HeroNonAlive { episode, state }` | `flag_6 == false`, local hero still exists in ECS with `state.is_dead()` | `None` (refuses world position: camera may already be in death/killcam/spectator transition) |
| `Attached(ep)` | `flag_6 == Some(true)`, non-zero tracked entity resolved to a live ECS episode (vehicle, projectile, or other live entity, independent of `Options::max_projectile_samples`) | `Some(ep)` |
| `AttachedUnresolved(id)` | `flag_6 == Some(true)`, zero, not live, or already-removed entity | `None` |
| `Unavailable` | `flag_6` omitted (`None`), or `flag_6 == Some(false)` with no established live local hero episode (pre-spawn, removed, respawn gap, or post-missing-part) | `None` |

`CameraSample::world_position(reference_episode, reference_position)` returns `None` unless `self.reference_episode() == Some(reference_episode)` and all coordinates are finite. Because `Episode` pairs the wire `EntityId` with its creation packet, reused wire entity IDs cannot match an earlier vehicle or projectile.

## Aircraft cockpit telemetry

`telemetry::AircraftTelemetry` records sparse `0xD04A` snapshots (~4 Hz) emitted in **client recordings only**, and only for the **recording player's** active aircraft when it has a cockpit object — never for other aircraft in the battle, ground vehicles, or cockpit-less vehicles (such as micro-drones). Each `TelemetrySample` carries the raw `(u16, f32)` entries and the `Option<Episode>` of the active local hero vehicle at that packet.

### Cockpit-dependent channels and zero-suppression (missing ≠ zero)

Available channels depend on the active aircraft's cockpit instrumentation. Analog-cockpit aircraft emit flight, engine, fuel, and control gauges; modern glass-cockpit aircraft can omit analog flight instruments (such as airspeed, Mach, altitude, vertical speed, artificial horizon, compass, fuel, G-load, and AoA) and emit mainly controls, throttle, RPM, gear, airbrake, and canopy channels.

In addition, the recorder iterates only mounted gauges and omits any channel whose `|value| <= 1e-5` in a given snapshot, zeroing its bank before applying each packet on playback. Therefore:

- **Missing channels must not be interpreted as zero.** `TelemetrySample::get(index) == None` means either that the gauge is not mounted on this cockpit or that `|value| <= 1e-5` at this sample.
- A channel absent from `AircraftTelemetry::observed_channels()` or `observed_channels_for_episode(ep)` remains **ambiguous** between "unmounted on this aircraft" and "mounted, but within `|value| <= 1e-5` for the entire recording or life".
- The library never fabricates `0.0` for omitted channels.

### Recorded cockpit telemetry vs. derived vehicle movement

Recorded cockpit telemetry must remain distinct from derived `Track` vehicle movement:

- `ias_mps()` (`FloatChannel::IndicatedAirspeed`) is the recorded cockpit indicated airspeed in m/s, distinct from `Track` world velocity magnitude `|vel|` (world ground speed, not true airspeed).
- `cockpit_altimeter()`, `cockpit_altimeter_mod_10k()`, and `cockpit_radio_altimeter()` are in **cockpit-calibrated units** (metres on metric cockpits or feet on imperial cockpits, offset by an unrecorded map datum). Do not equate them with confirmed MSL altitude or with `Track` world Y elevation (`pos[1]`).
- `horizon_roll_degrees()`, `horizon_pitch_degrees()`, and `turn_rate_rad_s()` are smoothed cockpit instruments with negated signs relative to aircraft bank/nose-up/body-yaw.
- `get(channel::HOST_CLOCK_HOUR)` / `HOST_CLOCK_MINUTE` / `HOST_CLOCK_SECOND` carry the recorder host's local wall-clock time, not replay time.
- Unconfirmed channels are not given typed accessors and remain accessible via `TelemetrySample::get(index)` and `TelemetrySample::entries`.

## Time lookups, gaps and limits

`Report::client_camera_at` and `Report::telemetry_at` follow the same temporal rules as `VehicleStates`:

- Times inside `Report::regressed_times` return `Untimed` (`CameraGap::Untimed` / `TelemetryGap::Untimed`).
- Times after `Report::highest_ms` (or in recordings without any packet clock) return `AfterEnd` (`CameraGap::AfterEnd` / `TelemetryGap::AfterEnd`).
- Times after a missing part or before/after a seek entry with no intervening sample return `MissingPart`.
- Times beyond the retention limit (`max_client_camera_samples`, `max_telemetry_samples`, or `max_retained_bytes`) return `Ended`.
- Lookups by `Moment::Packet` always resolve cleanly in wire order.

## Synthetic example

Run the offline SVG flight report example without any replay file to render a deterministic synthetic flight:

```sh
cargo run --release --example telemetry_report -- demo-telemetry.html
```

Passing one or more local client replay paths renders that recording instead. The generated HTML is self-contained, uses inline SVG graphics only, and never overwrites an existing output file.
