//! Offline Flight Data Recorder and client camera report for a single local
//! browser page (self-contained HTML with original inline SVG charts).
//!
//! Usage:
//! - `telemetry_report OUT.html` — builds a reproducible synthetic flight
//!   recording in memory and renders it to `OUT.html`
//! - `telemetry_report OUT.html PART.wrpl...` — renders a local recording
//!
//! Distinguishes recorded cockpit channels (`0x5803 / 0xD04A`) and recorded
//! client camera poses (`0x5803 / 0xD043`, `0xD044`) from movement values
//! derived from aircraft motion tracks (`PacketType::AircraftSmall`). An
//! existing output file is never overwritten. Keep reports generated from
//! private recordings private.

#[path = "../tests/support/mod.rs"]
mod support;

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fmt::Write as FmtWrite;
use std::fs::File;
use std::io::{BufWriter, Write};

use wrpl_reconstruct::client_camera::CameraReference;
use wrpl_reconstruct::wrpl::ecs::EntityId;
use wrpl_reconstruct::wrpl::mpi::float_bank::{FloatChannel, channel};
use wrpl_reconstruct::wrpl::mpi::{REPLAY_OBJECT, id};
use wrpl_reconstruct::wrpl::recording::{PartSource, Recording};
use wrpl_reconstruct::wrpl::{Limits, PacketType, version};
use wrpl_reconstruct::{Motion, Options, RecordingError, Report, reconstruct, replay_time};

const USAGE: &str = "usage: telemetry_report OUT.html [PART.wrpl...]";

struct Series {
    label: String,
    color: &'static str,
    dashed: bool,
    points: Vec<(f64, f64)>,
}

struct AircraftTrackSample {
    track_id: usize,
    time_s: f64,
    pos: [f32; 3],
    vel: [f32; 3],
    quat: [f32; 4],
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args: Vec<OsString> = std::env::args_os().skip(1).collect();
    if args.is_empty() {
        return Err(USAGE.into());
    }
    let out_path = args.remove(0);
    let html = if args.is_empty() {
        let bytes = synthetic_flight();
        let recording = Recording::open([&bytes[..]], Limits::default())
            .map_err(|e| RecordingError::from(e).to_string())?;
        let report = run_reconstruct(&recording)?;
        render_html(&recording, &report, true)
    } else {
        let recording = Recording::from_paths(&args, Limits::default())
            .map_err(|e| RecordingError::from(e).to_string())?;
        let report = run_reconstruct(&recording)?;
        render_html(&recording, &report, false)
    };

    let file = File::create_new(&out_path)
        .map_err(|e| format!("cannot create {}: {e}", out_path.to_string_lossy()))?;
    let mut out = BufWriter::new(file);
    if let Err(err) = out.write_all(html.as_bytes()).and_then(|()| out.flush()) {
        drop(out);
        let _ = std::fs::remove_file(&out_path);
        return Err(err.into());
    }
    println!("wrote {}", out_path.to_string_lossy());
    Ok(())
}

fn run_reconstruct<S: PartSource>(recording: &Recording<S>) -> Result<Report, String> {
    let options = Options {
        max_events: 100_000,
        max_track_points: 500_000,
        max_projectile_samples: 100_000,
        max_client_camera_samples: 200_000,
        max_telemetry_samples: 100_000,
        ..Options::default()
    };
    reconstruct(recording, options).map_err(|e| e.to_string())
}

/// Builds a deterministic synthetic client flight recording exercising
/// aircraft movement, `0xD04A` cockpit telemetry (climb, WEP/afterburner,
/// turn G-load/AoA, gear/flaps retraction and zero-suppression), `0xD043`
/// camera orientation vs free-look aim divergence, `0xD044` mode changes,
/// and guided-projectile camera attachment.
fn synthetic_flight() -> Vec<u8> {
    use support::*;
    let format = version::FORMAT_18C37;
    let aircraft_id = EntityId(20 << 10);
    let missile_id = EntityId(30 << 10);
    let replay_obj = REPLAY_OBJECT.to_le_bytes();

    let f3_bits = |v: [f32; 3]| {
        let mut b = Bits::default();
        for x in v {
            b.bytes(&x.to_le_bytes());
        }
        b
    };
    let f4_bits = |v: [f32; 4]| {
        let mut b = Bits::default();
        for x in v {
            b.bytes(&x.to_le_bytes());
        }
        b
    };
    let camera_pkt = |rot: [f32; 4],
                      v2: [f32; 3],
                      s3: f32,
                      v4: [f32; 3],
                      v5: [f32; 3],
                      attached: bool,
                      ent: EntityId| {
        let mut f6 = Bits::default();
        f6.put(u32::from(attached), 1);
        let body = table(&[
            (1, f4_bits(rot)),
            (2, f3_bits(v2)),
            (3, Bits::of(&s3.to_le_bytes())),
            (4, f3_bits(v4)),
            (5, f3_bits(v5)),
            (6, f6),
            (7, Bits::of(&wire_entity(ent))),
        ]);
        mpi_to(&replay_obj, id::REPLAY_CAMERA_STATE, &body)
    };
    let float_bank_pkt = |pairs: &[(u16, f32)]| {
        let mut inner = Vec::with_capacity(2 + pairs.len() * 6);
        inner.extend_from_slice(&(pairs.len() as u16).to_le_bytes());
        for &(idx, val) in pairs {
            inner.extend_from_slice(&idx.to_le_bytes());
            inner.extend_from_slice(&val.to_le_bytes());
        }
        let body = [leb((inner.len() * 8) as u32), inner].concat();
        mpi_to(&replay_obj, id::REPLAY_FLOAT_BANK, &body)
    };
    let mode_pkt = |mode: u32| {
        let body = table(&[(1, Bits::of(&mode.to_le_bytes()))]);
        mpi_to(&replay_obj, id::REPLAY_STATE_WORD, &body)
    };
    let local_player_pkt = || {
        let body = table(&[(1, i32f(0)), (2, i32f(7))]);
        mpi_to(&replay_obj, id::REPLAY_LOCAL_PLAYER, &body)
    };

    let mut packets: Vec<Packet> = vec![
        (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
        (
            PacketType::Ecs,
            Some(100),
            create_model(aircraft_id, true, 7, 0, 0, Some(b"synthetic_jet_demo")),
        ),
        (PacketType::Mpi, Some(100), owned(0, aircraft_id)),
        (PacketType::Mpi, Some(100), status(aircraft_id, 0)),
        (PacketType::Mpi, Some(100), local_player_pkt()),
        (PacketType::Mpi, Some(100), mode_pkt(0)),
    ];

    // 40-second synthetic flight: climb -> high-G right turn with free-look -> zoom & missile cam
    let mut x = 0.0_f32;
    let mut y = 800.0_f32;
    let mut z = 0.0_f32;
    let mut heading = 0.0_f32; // radians, 0 = +Z, +pi/2 = +X
    let dt = 0.25_f32;
    for step in 0..160u32 {
        let t_s = step as f32 * dt;
        let t_ms = 1_000 + step * 250;
        let turning = (12.0..26.0).contains(&t_s);
        let missile_cam = (30.0..35.0).contains(&t_s);
        if step == 120 {
            packets.push((
                PacketType::Ecs,
                Some(t_ms),
                create_projectile(missile_id, true, b"synthetic_missile"),
            ));
            packets.push((PacketType::Mpi, Some(t_ms), mode_pkt(56)));
        } else if step == 140 {
            packets.push((PacketType::Mpi, Some(t_ms), mode_pkt(0)));
        }

        let speed = 180.0 + 70.0 * (t_s / 40.0);
        let turn_rate = if turning { 0.09 } else { 0.0 };
        heading += turn_rate * dt;
        let climb = if t_s < 12.0 {
            28.0
        } else if turning {
            -6.0
        } else {
            5.0
        };
        let horiz = (speed * speed - climb * climb).max(1.0).sqrt();
        let vx = horiz * heading.sin();
        let vy = climb;
        let vz = horiz * heading.cos();
        x += vx * dt;
        y += vy * dt;
        z += vz * dt;

        // Aircraft motion sample (world position & velocity)
        let pitch_rad = (vy / speed).clamp(-0.9, 0.9).asin();
        let bank_rad: f32 = if turning { 0.95 } else { 0.0 };
        // Pack aircraft orientation: heading about +Y turning +X toward -Z -> yaw = pi/2 - heading
        let engine_yaw = std::f32::consts::FRAC_PI_2 - heading;
        let _ = (pitch_rad, bank_rad, engine_yaw);
        packets.push((
            PacketType::AircraftSmall,
            Some(t_ms),
            aircraft_at(format, 7, [x, y, z]),
        ));

        // Cockpit telemetry (4 Hz): omit retracted gear/flaps/airbrake after 6 s (zero suppression)
        let ias = speed * (1.0 - y * 0.00003);
        let mach = speed / 335.0;
        let g_load = if turning { 5.4 } else { 1.05 };
        let aoa = if turning { 10.5 } else { 2.2 };
        let throttle = if t_s < 28.0 { 1.1 } else { 0.85 };
        let rpm = 10_500.0 + throttle * 3_200.0;
        let temp_c = 620.0 + throttle * 210.0;
        let fuel = 1_800.0 - t_s * 6.5;
        let mut hdg_deg = heading.to_degrees() % 360.0;
        if hdg_deg < 0.0 {
            hdg_deg += 360.0;
        }
        let mut bank_entries = vec![
            (channel::INDICATED_AIRSPEED, ias),
            (channel::VERTICAL_SPEED, vy),
            (channel::ALTIMETER, y),
            (channel::COMPASS_HEADING, hdg_deg),
            (channel::HORIZON_PITCH, -pitch_rad.to_degrees()),
            (channel::HORIZON_ROLL, -bank_rad.to_degrees()),
            (channel::NORMAL_LOAD_FACTOR_G, g_load),
            (channel::ANGLE_OF_ATTACK_DEG, aoa),
            (channel::ENGINE_THROTTLE_0, throttle),
            (channel::ENGINE_RPM_0, rpm),
            (channel::ENGINE_COOLANT_OR_EXHAUST_TEMP_C_0, temp_c),
            (channel::FUEL_MASS_KG, fuel),
            (channel::ELEVATOR_STICK, if turning { 0.65 } else { 0.12 }),
            (channel::AILERON_STICK, if turning { 0.35 } else { 0.02 }),
            (channel::MACH, mach),
        ];
        if t_s < 5.0 {
            let deploy = (1.0 - t_s / 5.0).max(0.05);
            bank_entries.push((channel::LANDING_GEAR, deploy));
            bank_entries.push((channel::FLAPS, deploy * 0.5));
        }
        if (26.0..30.0).contains(&t_s) {
            bank_entries.push((channel::AIRBRAKE_INDICATOR, 0.8));
        }
        packets.push((PacketType::Mpi, Some(t_ms), float_bank_pkt(&bank_entries)));

        // Camera sample: free-look sideways during 16..22s, zoomed in during 26..30s, missile cam 30..35s
        let look_offset = if (16.0..22.0).contains(&t_s) {
            0.9
        } else {
            0.0
        };
        let cam_yaw = heading + look_offset;
        let half = cam_yaw * 0.5;
        let cam_q = [0.0, half.sin(), 0.0, half.cos()]; // rotates +Z toward (sin(cam_yaw), 0, cos(cam_yaw))
        let arm_dist = if missile_cam { 45.0 } else { 19.0 };
        let v2 = [-arm_dist * cam_yaw.sin(), 3.2, -arm_dist * cam_yaw.cos()];
        let v4 = [-arm_dist, 3.2, 0.0];
        let aim = [heading.sin(), 0.05, heading.cos()];
        let wk = if missile_cam {
            3.732_051 // 30 deg
        } else if (26.0..30.0).contains(&t_s) {
            1.920_982 // 55 deg
        } else {
            1.0 // 90 deg
        };
        packets.push((
            PacketType::Mpi,
            Some(t_ms),
            camera_pkt(
                cam_q,
                v2,
                wk,
                v4,
                aim,
                missile_cam,
                if missile_cam { missile_id } else { EntityId(0) },
            ),
        ));
    }

    packets.push(end(41_500));
    part(format, 0, 0, packets)
}

fn render_html<S: PartSource>(recording: &Recording<S>, report: &Report, is_demo: bool) -> String {
    let header = recording.parts().next().map(|p| p.header());
    let version_hex = header.map_or_else(|| "?".to_string(), |h| format!("0x{:x}", h.version()));
    let recorder_slot = report.recorder;

    // Local player's non-placeholder aircraft tracks, ordered chronologically by first timed point
    let mut local_aircraft_models: Vec<String> = Vec::new();
    let mut local_ac_tracks: Vec<(u32, usize)> = Vec::new();
    for (idx, track) in report.tracks.iter().enumerate() {
        let Some(info) = report.vehicles.iter().find(|v| v.episode == track.episode) else {
            continue;
        };
        let is_local = recorder_slot.is_some_and(|slot| info.owner_slot == Some(i32::from(slot.0)));
        if !is_local {
            continue;
        }
        let model = info
            .model
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        if model == "dummy_plane" {
            continue;
        }
        if !track
            .points
            .iter()
            .any(|p| matches!(p.motion, Motion::Aircraft(_)))
        {
            continue;
        }
        if !model.is_empty() && !local_aircraft_models.contains(&model) {
            local_aircraft_models.push(model);
        }
        let first_ms = track
            .points
            .iter()
            .find_map(|p| p.time_ms())
            .unwrap_or(u32::MAX);
        local_ac_tracks.push((first_ms, idx));
    }
    local_ac_tracks.sort_by_key(|&(ms, idx)| (ms, idx));
    let mut ac_points: Vec<AircraftTrackSample> = Vec::new();
    for (track_id, &(_, idx)) in local_ac_tracks.iter().enumerate() {
        for pt in &report.tracks[idx].points {
            if let Some(ms) = pt.time_ms() {
                let pose = pt.motion.pose();
                ac_points.push(AircraftTrackSample {
                    track_id,
                    time_s: f64::from(ms) / 1000.0,
                    pos: pose.position,
                    vel: pose.velocity,
                    quat: pose.orientation,
                });
            }
        }
    }

    let telemetry = report.telemetry.as_ref();
    let camera = report.client_camera.as_ref();
    let tel_samples = telemetry.map(|t| t.samples.as_slice()).unwrap_or_default();
    let cam_samples = camera.map(|c| c.samples.as_slice()).unwrap_or_default();
    let mode_changes = camera
        .map(|c| c.mode_changes.as_slice())
        .unwrap_or_default();

    let observed_channels: BTreeSet<u16> =
        telemetry.map(|t| t.observed_channels()).unwrap_or_default();

    // Time bounds (seconds) across aircraft tracks, telemetry, and camera
    let mut t_min = f64::INFINITY;
    let mut t_max = f64::NEG_INFINITY;
    for sample in &ac_points {
        t_min = t_min.min(sample.time_s);
        t_max = t_max.max(sample.time_s);
    }
    for obs in tel_samples {
        if let Some(ms) = obs.time_ms() {
            let t = f64::from(ms) / 1000.0;
            t_min = t_min.min(t);
            t_max = t_max.max(t);
        }
    }
    for obs in cam_samples {
        if let Some(ms) = obs.time_ms() {
            let t = f64::from(ms) / 1000.0;
            t_min = t_min.min(t);
            t_max = t_max.max(t);
        }
    }
    if !t_min.is_finite() || !t_max.is_finite() || t_max <= t_min {
        t_min = 0.0;
        t_max = 1.0;
    }

    // Derived aircraft movement series from Track (distinct from recorded cockpit gauges)
    let mut s_world_speed_kmh = Vec::new();
    let mut s_world_y_m = Vec::new();
    let mut s_ac_heading = Vec::new();
    let mut s_ac_pitch = Vec::new();
    for sample in &ac_points {
        let (t, pos, vel, q) = (sample.time_s, sample.pos, sample.vel, sample.quat);
        let spd = (vel[0] * vel[0] + vel[1] * vel[1] + vel[2] * vel[2]).sqrt();
        if spd.is_finite() {
            s_world_speed_kmh.push((t, f64::from(spd) * 3.6));
        }
        if pos[1].is_finite() {
            s_world_y_m.push((t, f64::from(pos[1])));
        }
        let bx = quat_rot(q, [1.0, 0.0, 0.0]);
        if bx.iter().all(|v| v.is_finite()) {
            let mut hdg = bx[0].atan2(bx[2]).to_degrees();
            if hdg < 0.0 {
                hdg += 360.0;
            }
            let pitch = bx[1].clamp(-1.0, 1.0).asin().to_degrees();
            s_ac_heading.push((t, f64::from(hdg)));
            s_ac_pitch.push((t, f64::from(pitch)));
        }
    }

    // Recorded 0xD04A series (no fabricated 0.0 for omitted channels)
    let mut s_ias_kmh = Vec::new();
    let mut s_mach_x1000 = Vec::new();
    let mut s_vario = Vec::new();
    let mut s_g = Vec::new();
    let mut s_aoa = Vec::new();
    let mut s_thr0 = Vec::new();
    let mut s_thr1 = Vec::new();
    let mut s_rpm0 = Vec::new();
    let mut s_temp0 = Vec::new();
    let mut s_fuel = Vec::new();
    let mut s_elev = Vec::new();
    let mut s_ail = Vec::new();
    let mut s_ped = Vec::new();
    let mut s_gear = Vec::new();
    let mut s_flaps = Vec::new();
    let mut s_airbrake = Vec::new();
    let mut s_sweep = Vec::new();

    for obs in tel_samples {
        let Some(ms) = obs.time_ms() else { continue };
        let t = f64::from(ms) / 1000.0;
        let v = &obs.value;
        if let Some(ias) = v.ias_mps() {
            s_ias_kmh.push((t, f64::from(ias) * 3.6));
        }
        if let Some(m) = v.mach() {
            s_mach_x1000.push((t, f64::from(m) * 1000.0));
        }
        if let Some(vs) = v.vertical_speed_mps() {
            s_vario.push((t, f64::from(vs)));
        }
        if let Some(g) = v.normal_g() {
            s_g.push((t, f64::from(g)));
        }
        if let Some(aoa) = v.aoa_degrees()
            && aoa.abs() <= 60.0
        {
            s_aoa.push((t, f64::from(aoa)));
        }
        if let Some(th) = v.throttle(0) {
            s_thr0.push((t, f64::from(th) * 100.0));
        }
        if let Some(th) = v.throttle(1) {
            s_thr1.push((t, f64::from(th) * 100.0));
        }
        if let Some(rpm) = v.rpm(0) {
            s_rpm0.push((t, f64::from(rpm)));
        }
        if let Some(tc) = v.coolant_or_exhaust_temperature_c(0) {
            s_temp0.push((t, f64::from(tc)));
        }
        if let Some(fuel) = v.fuel_kg() {
            s_fuel.push((t, f64::from(fuel)));
        }
        if let Some(e) = v.stick_elevator() {
            s_elev.push((t, f64::from(e)));
        }
        if let Some(a) = v.stick_ailerons() {
            s_ail.push((t, f64::from(a)));
        }
        if let Some(p) = v.pedals() {
            s_ped.push((t, f64::from(p)));
        }
        if let Some(g) = v.gear() {
            s_gear.push((t, f64::from(g)));
        }
        if let Some(f) = v.flaps() {
            s_flaps.push((t, f64::from(f)));
        }
        if let Some(ab) = v.airbrake() {
            s_airbrake.push((t, f64::from(ab)));
        }
        if let Some(sw) = v.wing_sweep() {
            s_sweep.push((t, f64::from(sw)));
        }
    }

    // Recorded 0xD043 camera series
    let mut s_cam_yaw = Vec::new();
    let mut s_cam_pitch = Vec::new();
    let mut s_aim_yaw = Vec::new();
    let mut s_fov = Vec::new();
    let mut s_cam_dist = Vec::new();
    let mut attached_count = 0usize;
    for obs in cam_samples {
        let Some(ms) = obs.time_ms() else { continue };
        let t = f64::from(ms) / 1000.0;
        let c = &obs.value;
        if matches!(
            c.reference,
            CameraReference::Attached(_) | CameraReference::AttachedUnresolved(_)
        ) {
            attached_count += 1;
        }
        if let Some(fwd) = c.forward() {
            let mut yaw = fwd[0].atan2(fwd[2]).to_degrees();
            if yaw < 0.0 {
                yaw += 360.0;
            }
            let pitch = fwd[1].clamp(-1.0, 1.0).asin().to_degrees();
            s_cam_yaw.push((t, f64::from(yaw)));
            s_cam_pitch.push((t, f64::from(pitch)));
        }
        if let Some(aim) = c.aim_direction {
            let n = (aim[0] * aim[0] + aim[1] * aim[1] + aim[2] * aim[2]).sqrt();
            if n.is_finite() && n > 0.5 {
                let mut yaw = aim[0].atan2(aim[2]).to_degrees();
                if yaw < 0.0 {
                    yaw += 360.0;
                }
                s_aim_yaw.push((t, f64::from(yaw)));
            }
        }
        if let Some(fov) = c.fov_degrees() {
            s_fov.push((t, f64::from(fov)));
        }
        if let Some(off) = c.world_offset {
            let d = (off[0] * off[0] + off[1] * off[1] + off[2] * off[2]).sqrt();
            if d.is_finite() {
                s_cam_dist.push((t, f64::from(d.min(200.0))));
            }
        }
    }

    let mode_markers: Vec<(f64, String)> = mode_changes
        .iter()
        .filter_map(|obs| {
            let mode = obs.value?;
            let t = f64::from(replay_time(obs.at)?) / 1000.0;
            Some((t, format!("m{mode}")))
        })
        .collect();

    let cam_hz = median_hz(cam_samples.iter().filter_map(|o| o.time_ms()));
    let tel_hz = median_hz(tel_samples.iter().filter_map(|o| o.time_ms()));

    let mut html = String::with_capacity(64 * 1024);
    html.push_str(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>WRPL Offline Flight Data &amp; Camera Report</title>\
         <style>\
         body{font-family:system-ui,-apple-system,sans-serif;background:#0e1218;color:#e4e9f0;margin:0;padding:24px;line-height:1.45}\
         h1,h2,h3{margin:0 0 8px;font-weight:600}\
         h1{font-size:22px;color:#fff} h2{font-size:15px;color:#9cc2ff;margin-top:4px}\
         .meta{display:grid;grid-template-columns:repeat(auto-fit,minmax(175px,1fr));gap:10px;margin:16px 0 22px}\
         .card{background:#161c26;border:1px solid #263143;border-radius:8px;padding:10px 12px}\
         .k{font-size:11px;text-transform:uppercase;letter-spacing:.05em;color:#8a99b0}\
         .v{font-size:16px;font-weight:600;color:#f4f7fb;margin-top:2px}\
         .panel{background:#161c26;border:1px solid #263143;border-radius:8px;padding:14px 16px;margin-bottom:18px}\
         .note{font-size:12px;color:#9aa8bd;margin:4px 0 10px}\
         .badge{display:inline-block;font-size:11px;padding:2px 7px;border-radius:4px;margin-right:6px}\
         .rec{background:#16382b;color:#6be6ad;border:1px solid #235943}\
         .der{background:#2d2542;color:#c3a6ff;border:1px solid #483a6b}\
         .warn{background:#3d2914;color:#ffbd66;border:1px solid #6b461f}\
         svg{width:100%;height:auto;display:block;background:#0b0f15;border-radius:6px;border:1px solid #1f2836}\
         .chs{font-family:ui-monospace,monospace;font-size:11px;color:#a8b6cc;word-break:break-word;margin-top:6px}\
         </style></head><body>",
    );

    let ac_title = if local_aircraft_models.is_empty() {
        "none (ground / no aircraft track)".to_string()
    } else {
        local_aircraft_models.join(", ")
    };
    let source_badge = if is_demo {
        "<span class=\"badge warn\">Synthetic demo recording</span>"
    } else {
        ""
    };

    let _ = writeln!(
        html,
        "<h1>WRPL Offline Flight Data &amp; Client Camera Report</h1>\
         <div class=\"note\">{source_badge}\
           <span class=\"badge rec\">Recorded wire</span> <code>0xD04A</code> cockpit bank &amp; <code>0xD043</code>/<code>0xD044</code> client camera\
           <span class=\"badge der\">Derived movement</span> <code>PacketType::AircraftSmall</code> world track\
         </div>\
         <div class=\"meta\">\
           <div class=\"card\"><div class=\"k\">Local Aircraft</div><div class=\"v\">{}</div></div>\
           <div class=\"card\"><div class=\"k\">WRPL Format</div><div class=\"v\">{}</div></div>\
           <div class=\"card\"><div class=\"k\">Duration</div><div class=\"v\">{:.1} s</div></div>\
           <div class=\"card\"><div class=\"k\">0xD043 Camera</div><div class=\"v\">{} ({:.1} Hz)</div></div>\
           <div class=\"card\"><div class=\"k\">0xD04A Telemetry</div><div class=\"v\">{} ({:.1} Hz)</div></div>\
           <div class=\"card\"><div class=\"k\">Observed 0xD04A Ch.</div><div class=\"v\">{}</div></div>\
           <div class=\"card\"><div class=\"k\">Camera Mode Changes</div><div class=\"v\">{} (attached: {})</div></div>\
           <div class=\"card\"><div class=\"k\">Temporal Integrity</div><div class=\"v\">{} reg., {} gaps</div></div>\
         </div>",
        esc(&ac_title),
        esc(&version_hex),
        t_max - t_min,
        cam_samples.len(),
        cam_hz,
        tel_samples.len(),
        tel_hz,
        observed_channels.len(),
        mode_changes.len(),
        attached_count,
        report.regressed_times().len(),
        report.part_gaps.len(),
    );

    // Panel 1: Airspeed (recorded) & World Speed (derived)
    let mut p1_series = Vec::new();
    if !s_ias_kmh.is_empty() {
        p1_series.push(Series {
            label: "Recorded IAS (0xD04A, km/h)".into(),
            color: "#4cc9f0",
            dashed: false,
            points: s_ias_kmh,
        });
    }
    if !s_world_speed_kmh.is_empty() {
        p1_series.push(Series {
            label: "Derived world speed (Track |vel|, km/h)".into(),
            color: "#b58cff",
            dashed: true,
            points: s_world_speed_kmh,
        });
    }
    if !s_mach_x1000.is_empty() {
        p1_series.push(Series {
            label: "Recorded Mach x 1000 (0xD04A)".into(),
            color: "#f72585",
            dashed: false,
            points: s_mach_x1000,
        });
    }
    write_chart_panel(
        &mut html,
        "1. Recorded Airspeed &amp; Mach vs Derived World Speed",
        "Recorded cockpit IAS and Mach (0xD04A) kept separate from world-frame ground velocity magnitude |vel| derived from Track (not true airspeed when wind is non-zero).",
        &p1_series,
        t_min,
        t_max,
        None,
        &[],
    );

    // Panel 2: World Y Elevation (derived) & Vertical Speed (recorded)
    let mut p2_series = Vec::new();
    if !s_world_y_m.is_empty() {
        p2_series.push(Series {
            label: "Derived world elevation (Track y, m)".into(),
            color: "#52b788",
            dashed: false,
            points: s_world_y_m,
        });
    }
    if !s_vario.is_empty() {
        p2_series.push(Series {
            label: "Recorded vertical speed x10 (0xD04A, dm/s)".into(),
            color: "#ffd166",
            dashed: true,
            points: s_vario.into_iter().map(|(t, v)| (t, v * 10.0)).collect(),
        });
    }
    write_chart_panel(
        &mut html,
        "2. World Elevation (y) &amp; Recorded Vertical Speed",
        "World-frame Y elevation from Track (not confirmed MSL altitude because map datum is unrecorded). Cockpit 0xD04A altimeters use cockpit-calibrated meters or feet.",
        &p2_series,
        t_min,
        t_max,
        None,
        &[],
    );

    // Panel 3: G-load & AoA
    let mut p3_series = Vec::new();
    if !s_g.is_empty() {
        p3_series.push(Series {
            label: "Recorded normal load factor (0xD04A, g)".into(),
            color: "#ff6b6b",
            dashed: false,
            points: s_g,
        });
    }
    if !s_aoa.is_empty() {
        p3_series.push(Series {
            label: "Recorded angle of attack (0xD04A, deg)".into(),
            color: "#4ecdc4",
            dashed: true,
            points: s_aoa,
        });
    }
    write_chart_panel(
        &mut html,
        "3. Recorded Normal Load Factor (G) &amp; Angle of Attack",
        "Recorded cockpit load factor (g) and angle of attack (deg, clipped to |AoA| <= 60° to exclude post-stall/ground spikes).",
        &p3_series,
        t_min,
        t_max,
        None,
        &[],
    );

    // Panel 4: Propulsion & Fuel
    let mut p4_series = Vec::new();
    if !s_thr0.is_empty() {
        p4_series.push(Series {
            label: "Throttle Eng 0 (%, >100=WEP)".into(),
            color: "#ff9f1c",
            dashed: false,
            points: s_thr0,
        });
    }
    if !s_thr1.is_empty() {
        p4_series.push(Series {
            label: "Throttle Eng 1 (%)".into(),
            color: "#ffbf69",
            dashed: true,
            points: s_thr1,
        });
    }
    if !s_temp0.is_empty() {
        p4_series.push(Series {
            label: "Eng 0 Temp (coolant/EGT, °C)".into(),
            color: "#ef476f",
            dashed: false,
            points: s_temp0,
        });
    }
    if !s_fuel.is_empty() {
        p4_series.push(Series {
            label: "Fuel mass (kg)".into(),
            color: "#06d6a0",
            dashed: false,
            points: s_fuel,
        });
    }
    if !s_rpm0.is_empty() {
        p4_series.push(Series {
            label: "Eng 0 RPM / 10".into(),
            color: "#8ecae6",
            dashed: true,
            points: s_rpm0.into_iter().map(|(t, r)| (t, r / 10.0)).collect(),
        });
    }
    write_chart_panel(
        &mut html,
        "4. Recorded Propulsion, Temperature &amp; Fuel (0xD04A)",
        "Throttle > 100% indicates WEP/afterburner; channel 141 reports coolant °C on piston aircraft and exhaust/jet-pipe °C on jets.",
        &p4_series,
        t_min,
        t_max,
        None,
        &[],
    );

    // Panel 5: Controls & Configuration (only plotted where explicitly emitted; gaps stay gaps)
    let mut p5_series = Vec::new();
    if !s_elev.is_empty() {
        p5_series.push(Series {
            label: "Stick Elevator [-1, 1]".into(),
            color: "#4cc9f0",
            dashed: false,
            points: s_elev,
        });
    }
    if !s_ail.is_empty() {
        p5_series.push(Series {
            label: "Stick Ailerons [-1, 1]".into(),
            color: "#b58cff",
            dashed: false,
            points: s_ail,
        });
    }
    if !s_ped.is_empty() {
        p5_series.push(Series {
            label: "Pedals [-1, 1]".into(),
            color: "#ffd166",
            dashed: true,
            points: s_ped,
        });
    }
    if !s_sweep.is_empty() {
        p5_series.push(Series {
            label: "Wing Sweep [0, 1]".into(),
            color: "#06d6a0",
            dashed: false,
            points: s_sweep,
        });
    }
    if !s_gear.is_empty() {
        p5_series.push(Series {
            label: "Landing Gear [0, 1] (recorded only)".into(),
            color: "#ff6b6b",
            dashed: true,
            points: s_gear,
        });
    }
    if !s_flaps.is_empty() {
        p5_series.push(Series {
            label: "Flaps [0, 1] (recorded only)".into(),
            color: "#90be6d",
            dashed: true,
            points: s_flaps,
        });
    }
    if !s_airbrake.is_empty() {
        p5_series.push(Series {
            label: "Airbrake [0, 1] (recorded only)".into(),
            color: "#f94144",
            dashed: false,
            points: s_airbrake,
        });
    }
    write_chart_panel(
        &mut html,
        "5. Recorded Flight Controls &amp; Airframe Configuration (0xD04A)",
        "Only explicitly recorded samples are plotted (no 0.0 is fabricated for omitted channels, since absence may reflect either zero suppression or an unmounted gauge).",
        &p5_series,
        t_min,
        t_max,
        Some((-1.05, 1.05)),
        &[],
    );

    // Panel 6: Camera Orientation vs Aircraft Heading & Aim + Mode transitions
    let mut p6_series = Vec::new();
    if !s_cam_yaw.is_empty() {
        p6_series.push(Series {
            label: "Camera Forward Yaw (0xD043 +Z, deg)".into(),
            color: "#4cc9f0",
            dashed: false,
            points: s_cam_yaw,
        });
    }
    if !s_aim_yaw.is_empty() {
        p6_series.push(Series {
            label: "Aim/Look Yaw (0xD043 vector_5, deg)".into(),
            color: "#ffd166",
            dashed: true,
            points: s_aim_yaw,
        });
    }
    if !s_ac_heading.is_empty() {
        p6_series.push(Series {
            label: "Derived Aircraft Heading (Track +X, deg)".into(),
            color: "#b58cff",
            dashed: false,
            points: s_ac_heading,
        });
    }
    write_chart_panel(
        &mut html,
        "6. Client Camera Yaw vs Aim Direction &amp; Aircraft Heading",
        "Camera orientation (0xD043 +Z), aim/look direction (0xD043 vector_5), and aircraft heading (Track +X) are kept distinct. Vertical markers show 0xD044 camera-list transitions.",
        &p6_series,
        t_min,
        t_max,
        Some((0.0, 360.0)),
        &mode_markers,
    );

    let mut p7_series = Vec::new();
    if !s_fov.is_empty() {
        p7_series.push(Series {
            label: "Camera angle (2*atan(1/wk), deg; axis unresolved)".into(),
            color: "#06d6a0",
            dashed: false,
            points: s_fov,
        });
    }
    if !s_cam_pitch.is_empty() {
        p7_series.push(Series {
            label: "Camera Pitch (0xD043 +Z, deg)".into(),
            color: "#4cc9f0",
            dashed: true,
            points: s_cam_pitch,
        });
    }
    if !s_ac_pitch.is_empty() {
        p7_series.push(Series {
            label: "Derived Aircraft Pitch (Track +X, deg)".into(),
            color: "#b58cff",
            dashed: true,
            points: s_ac_pitch,
        });
    }
    if !s_cam_dist.is_empty() {
        p7_series.push(Series {
            label: "Camera |world_offset| (m, capped 200)".into(),
            color: "#ff9f1c",
            dashed: false,
            points: s_cam_dist,
        });
    }
    write_chart_panel(
        &mut html,
        "7. Camera Angle, Pitch &amp; Reference Offset Distance (0xD043 / 0xD044)",
        "Angle derived from recorded projection scale scalar_3 (horizontal vs vertical FOV axis unresolved); offset distance is |vector_2| from the reference entity.",
        &p7_series,
        t_min,
        t_max,
        None,
        &mode_markers,
    );

    // Panel 8: Top-Down 2D Flight Path with sampled Camera Forward vectors
    write_flight_path_panel(&mut html, &ac_points, cam_samples);

    // Panel 9: Observed 0xD04A channel inventory (confirmed descriptive labels + raw numeric IDs)
    let ch_list: Vec<String> = observed_channels
        .iter()
        .map(|&idx| match FloatChannel::from_index(idx) {
            Some(ch) => format!("{idx}:{ch:?}"),
            None => format!("{idx}:unclassified"),
        })
        .collect();
    let _ = writeln!(
        html,
        "<div class=\"panel\"><h2>9. Observed 0xD04A Channel Inventory ({} channels)</h2>\
         <div class=\"note\">Channels emitted at least once in this recording. Absence does not distinguish an unmounted gauge from one that remained within |value| &lt;= 1e-5 throughout.</div>\
         <div class=\"chs\">{}</div></div></body></html>",
        ch_list.len(),
        if ch_list.is_empty() {
            "(none)".to_string()
        } else {
            esc(&ch_list.join(", "))
        }
    );

    html
}

#[allow(clippy::too_many_arguments)]
fn write_chart_panel(
    html: &mut String,
    title: &str,
    note: &str,
    series: &[Series],
    t_min: f64,
    t_max: f64,
    fixed_y: Option<(f64, f64)>,
    markers: &[(f64, String)],
) {
    let _ = writeln!(
        html,
        "<div class=\"panel\"><h2>{title}</h2><div class=\"note\">{note}</div>"
    );
    if series.is_empty() {
        html.push_str(
            "<div class=\"note\"><span class=\"badge warn\">No samples recorded</span></div></div>",
        );
        return;
    }

    let (w, h) = (960.0_f64, 240.0_f64);
    let (ml, mr, mt, mb) = (56.0, 16.0, 18.0, 28.0);
    let pw = w - ml - mr;
    let ph = h - mt - mb;

    let (y_min, y_max) = fixed_y.unwrap_or_else(|| {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for s in series {
            for &(_, y) in &s.points {
                if y.is_finite() {
                    lo = lo.min(y);
                    hi = hi.max(y);
                }
            }
        }
        if !lo.is_finite() || !hi.is_finite() {
            return (0.0, 1.0);
        }
        if (hi - lo).abs() < 1e-6 {
            return (lo - 1.0, hi + 1.0);
        }
        let pad = (hi - lo) * 0.08;
        (lo - pad, hi + pad)
    });

    let sx = |t: f64| ml + ((t - t_min) / (t_max - t_min).max(1e-6)).clamp(0.0, 1.0) * pw;
    let sy = |y: f64| mt + (1.0 - ((y - y_min) / (y_max - y_min).max(1e-6)).clamp(0.0, 1.0)) * ph;

    let _ = write!(
        html,
        "<svg viewBox=\"0 0 {w:.0} {h:.0}\" xmlns=\"http://www.w3.org/2000/svg\">"
    );
    for i in 0..=4 {
        let frac = f64::from(i) / 4.0;
        let yv = y_min + (y_max - y_min) * frac;
        let yp = sy(yv);
        let _ = write!(
            html,
            "<line x1=\"{ml:.1}\" y1=\"{yp:.1}\" x2=\"{:.1}\" y2=\"{yp:.1}\" stroke=\"#1e2736\" stroke-width=\"1\"/>\
             <text x=\"{:.1}\" y=\"{:.1}\" fill=\"#7f8fa6\" font-size=\"10\" text-anchor=\"end\">{yv:.1}</text>",
            w - mr,
            ml - 6.0,
            yp + 3.0
        );
    }
    for i in 0..=6 {
        let frac = f64::from(i) / 6.0;
        let tv = t_min + (t_max - t_min) * frac;
        let xp = sx(tv);
        let _ = write!(
            html,
            "<line x1=\"{xp:.1}\" y1=\"{mt:.1}\" x2=\"{xp:.1}\" y2=\"{:.1}\" stroke=\"#1e2736\" stroke-width=\"1\"/>\
             <text x=\"{xp:.1}\" y=\"{:.1}\" fill=\"#7f8fa6\" font-size=\"10\" text-anchor=\"middle\">{tv:.0}s</text>",
            h - mb,
            h - 9.0
        );
    }
    for (idx, (tm, label)) in markers.iter().take(24).enumerate() {
        let xp = sx(*tm);
        let ly = mt + 10.0 + f64::from((idx % 2) as u8) * 11.0;
        let _ = write!(
            html,
            "<line x1=\"{xp:.1}\" y1=\"{mt:.1}\" x2=\"{xp:.1}\" y2=\"{:.1}\" stroke=\"#ffbd66\" stroke-opacity=\"0.45\" stroke-dasharray=\"2,3\"/>\
             <text x=\"{:.1}\" y=\"{ly:.1}\" fill=\"#ffbd66\" font-size=\"9\">{}</text>",
            h - mb,
            xp + 2.0,
            esc(label)
        );
    }
    for s in series {
        let stride = (s.points.len() / 900).max(1);
        let mut d = String::new();
        let mut prev: Option<(f64, f64)> = None;
        for &(t, y) in s.points.iter().step_by(stride) {
            if !y.is_finite() {
                prev = None;
                continue;
            }
            let x = sx(t);
            let yp = sy(y);
            let break_line = prev.is_some_and(|(pt, py)| {
                t < pt
                    || (t - pt) > 5.0
                    || (fixed_y == Some((0.0, 360.0)) && (y - py).abs() > 180.0)
            });
            if prev.is_none() || break_line {
                let _ = write!(d, "M{x:.1},{yp:.1}");
            } else {
                let _ = write!(d, "L{x:.1},{yp:.1}");
            }
            prev = Some((t, y));
        }
        let dash = if s.dashed {
            " stroke-dasharray=\"5,3\""
        } else {
            ""
        };
        let _ = write!(
            html,
            "<path d=\"{d}\" fill=\"none\" stroke=\"{}\" stroke-width=\"1.5\"{dash}/>",
            s.color
        );
    }
    html.push_str("</svg><div class=\"note\" style=\"margin-top:8px\">");
    for s in series {
        let style = if s.dashed {
            "border-bottom:2px dashed"
        } else {
            "border-bottom:2px solid"
        };
        let _ = write!(
            html,
            "<span style=\"margin-right:14px\"><span style=\"display:inline-block;width:14px;height:4px;vertical-align:middle;margin-right:5px;{style} {}\"></span>{}</span>",
            s.color,
            esc(&s.label)
        );
    }
    html.push_str("</div></div>");
}

fn write_flight_path_panel(
    html: &mut String,
    ac_points: &[AircraftTrackSample],
    cam_samples: &[wrpl_reconstruct::Observation<wrpl_reconstruct::client_camera::CameraSample>],
) {
    html.push_str(
        "<div class=\"panel\"><h2>8. Top-Down Flight Path (X–Z) &amp; Sampled Camera Look Vectors</h2>\
         <div class=\"note\">Aircraft horizontal trajectory (Track, meters) with cyan arrows showing recorded 0xD043 camera forward direction (+Z) every ~10 seconds.</div>",
    );
    if ac_points.len() < 2 {
        html.push_str(
            "<div class=\"note\"><span class=\"badge warn\">No aircraft track available</span></div></div>",
        );
        return;
    }
    let (mut min_x, mut max_x, mut min_z, mut max_z) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    let mut finite_count = 0usize;
    for sample in ac_points {
        let p = sample.pos;
        if p[0].is_finite() && p[2].is_finite() {
            min_x = min_x.min(f64::from(p[0]));
            max_x = max_x.max(f64::from(p[0]));
            min_z = min_z.min(f64::from(p[2]));
            max_z = max_z.max(f64::from(p[2]));
            finite_count += 1;
        }
    }
    if finite_count < 2 {
        html.push_str("<div class=\"note\"><span class=\"badge warn\">No finite aircraft coordinates available</span></div></div>");
        return;
    }
    let span = (max_x - min_x).max(max_z - min_z).max(100.0);
    let pad = span * 0.08;
    let cx = (min_x + max_x) * 0.5;
    let cz = (min_z + max_z) * 0.5;
    let half = span * 0.5 + pad;
    let (w, h) = (960.0_f64, 340.0_f64);
    let scale = (h - 36.0) / (2.0 * half);
    let map_x = |x: f64| w * 0.5 + (x - cx) * scale;
    let map_z = |z: f64| h * 0.5 - (z - cz) * scale;

    let _ = write!(
        html,
        "<svg viewBox=\"0 0 {w:.0} {h:.0}\" xmlns=\"http://www.w3.org/2000/svg\">"
    );
    let stride = (ac_points.len() / 800).max(1);
    let mut d = String::new();
    let mut prev_track: Option<usize> = None;
    for sample in ac_points.iter().step_by(stride) {
        let p = sample.pos;
        if !p[0].is_finite() || !p[2].is_finite() {
            prev_track = None;
            continue;
        }
        let cmd = if prev_track == Some(sample.track_id) {
            'L'
        } else {
            'M'
        };
        let _ = write!(
            d,
            "{cmd}{:.1},{:.1}",
            map_x(f64::from(p[0])),
            map_z(f64::from(p[2]))
        );
        prev_track = Some(sample.track_id);
    }
    let _ = write!(
        html,
        "<path d=\"{d}\" fill=\"none\" stroke=\"#b58cff\" stroke-width=\"1.8\"/>"
    );

    let mut timed_cams: Vec<(u32, [f32; 3])> = cam_samples
        .iter()
        .filter_map(|c| Some((c.time_ms()?, c.value.forward()?)))
        .collect();
    timed_cams.sort_by_key(|&(ms, _)| ms);

    let mut next_t = f64::NEG_INFINITY;
    let mut arrow_track: Option<usize> = None;
    for sample in ac_points {
        let (t, p) = (sample.time_s, sample.pos);
        if !p[0].is_finite() || !p[2].is_finite() {
            continue;
        }
        if arrow_track != Some(sample.track_id) || t < next_t - 10.0 {
            next_t = t;
            arrow_track = Some(sample.track_id);
        }
        if t < next_t {
            continue;
        }
        next_t = t + 10.0;
        let t_ms = (t * 1000.0) as u32;
        let idx = timed_cams.partition_point(|&(ct, _)| ct < t_ms);
        let nearest = [idx.checked_sub(1), Some(idx)]
            .into_iter()
            .flatten()
            .filter_map(|i| timed_cams.get(i))
            .min_by_key(|&&(ct, _)| ct.abs_diff(t_ms))
            .filter(|&&(ct, _)| ct.abs_diff(t_ms) <= 200);
        if let Some(&(_, fwd)) = nearest {
            let x0 = map_x(f64::from(p[0]));
            let y0 = map_z(f64::from(p[2]));
            let hlen = (fwd[0] * fwd[0] + fwd[2] * fwd[2]).sqrt().max(1e-4);
            let x1 = x0 + f64::from(fwd[0] / hlen) * 20.0;
            let y1 = y0 - f64::from(fwd[2] / hlen) * 20.0;
            let _ = write!(
                html,
                "<circle cx=\"{x0:.1}\" cy=\"{y0:.1}\" r=\"2.2\" fill=\"#4cc9f0\"/>\
                 <line x1=\"{x0:.1}\" y1=\"{y0:.1}\" x2=\"{x1:.1}\" y2=\"{y1:.1}\" stroke=\"#4cc9f0\" stroke-width=\"1.4\"/>"
            );
        }
    }
    let _ = write!(
        html,
        "<text x=\"12\" y=\"20\" fill=\"#8a99b0\" font-size=\"11\">+Z up (0° compass), +X right (90° compass), span {:.1} km</text></svg></div>",
        span / 1000.0
    );
}

fn quat_rot(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let [qx, qy, qz, qw] = q;
    let tx = 2.0 * (qy * v[2] - qz * v[1]);
    let ty = 2.0 * (qz * v[0] - qx * v[2]);
    let tz = 2.0 * (qx * v[1] - qy * v[0]);
    [
        v[0] + qw * tx + (qy * tz - qz * ty),
        v[1] + qw * ty + (qz * tx - qx * tz),
        v[2] + qw * tz + (qx * ty - qy * tx),
    ]
}

fn median_hz(times: impl Iterator<Item = u32>) -> f64 {
    let mut prev: Option<u32> = None;
    let mut dts: Vec<u32> = Vec::new();
    for t in times {
        if let Some(p) = prev
            && t > p
        {
            dts.push(t - p);
        }
        prev = Some(t);
    }
    if dts.is_empty() {
        return 0.0;
    }
    dts.sort_unstable();
    let med = dts[dts.len() / 2];
    if med == 0 {
        0.0
    } else {
        1000.0 / f64::from(med)
    }
}

fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}
