//! Synthetic integration tests for client camera (`0x5803 / 0xD043`, `0xD044`,
//! `0xD045`) and aircraft cockpit telemetry (`0x5803 / 0xD04A`) reconstruction.

use wrpl::ecs::EntityId;
use wrpl::mpi::float_bank::{FloatChannel, channel};
use wrpl::mpi::{REPLAY_OBJECT, id};
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType};
use wrpl_reconstruct::client_camera::{CameraGap, CameraReference};
use wrpl_reconstruct::telemetry::TelemetryGap;
use wrpl_reconstruct::{
    Moment, Options, PlayerSlot, UnitState, reconstruct, reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const HERO: EntityId = EntityId(20 << 10);
const HERO_2: EntityId = EntityId(21 << 10);
const MISSILE: EntityId = EntityId(30 << 10);

fn replay_obj() -> [u8; 2] {
    REPLAY_OBJECT.to_le_bytes()
}

fn local_player_pkt(player_no: i32, unit_index: i32) -> Vec<u8> {
    let body = table(&[(1, i32f(player_no)), (2, i32f(unit_index))]);
    mpi_to(&replay_obj(), id::REPLAY_LOCAL_PLAYER, &body)
}

fn mode_pkt(mode: u32) -> Vec<u8> {
    let body = table(&[(1, Bits::of(&mode.to_le_bytes()))]);
    mpi_to(&replay_obj(), id::REPLAY_STATE_WORD, &body)
}

fn f3_bits(v: [f32; 3]) -> Bits {
    let mut b = Bits::default();
    for x in v {
        b.bytes(&x.to_le_bytes());
    }
    b
}

fn f4_bits(v: [f32; 4]) -> Bits {
    let mut b = Bits::default();
    for x in v {
        b.bytes(&x.to_le_bytes());
    }
    b
}

fn camera_pkt(
    rot: [f32; 4],
    v2: [f32; 3],
    s3: f32,
    v4: [f32; 3],
    v5: [f32; 3],
    flag_6: bool,
    entity: EntityId,
) -> Vec<u8> {
    let mut f6 = Bits::default();
    f6.put(u32::from(flag_6), 1);
    let ent_bytes = wire_entity(entity);
    let body = table(&[
        (1, f4_bits(rot)),
        (2, f3_bits(v2)),
        (3, Bits::of(&s3.to_le_bytes())),
        (4, f3_bits(v4)),
        (5, f3_bits(v5)),
        (6, f6),
        (7, Bits::of(&ent_bytes)),
    ]);
    mpi_to(&replay_obj(), id::REPLAY_CAMERA_STATE, &body)
}

fn float_bank_pkt(pairs: &[(u16, f32)]) -> Vec<u8> {
    let mut inner = Vec::with_capacity(2 + pairs.len() * 6);
    inner.extend_from_slice(&(pairs.len() as u16).to_le_bytes());
    for &(idx, val) in pairs {
        inner.extend_from_slice(&idx.to_le_bytes());
        inner.extend_from_slice(&val.to_le_bytes());
    }
    let body = [leb((inner.len() * 8) as u32), inner].concat();
    mpi_to(&replay_obj(), id::REPLAY_FLOAT_BANK, &body)
}

fn open_parts(parts: Vec<Vec<u8>>) -> Recording<Vec<u8>> {
    Recording::open(parts, Limits::default()).unwrap()
}

#[test]
fn disabled_by_default_preserves_existing_report() {
    for format in FORMATS {
        let packets = vec![
            (PacketType::Ecs, Some(100), create(HERO, true, 7, 3, 0)),
            (PacketType::Mpi, Some(110), owned(3, HERO)),
            (PacketType::Mpi, Some(120), local_player_pkt(3, 7)),
            (PacketType::Mpi, Some(130), mode_pkt(0)),
            (
                PacketType::Mpi,
                Some(140),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -19.0],
                    1.0,
                    [-19.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            (
                PacketType::Mpi,
                Some(150),
                float_bank_pkt(&[
                    (channel::INDICATED_AIRSPEED, 210.0),
                    (channel::ENGINE_THROTTLE_0, 1.1),
                ]),
            ),
            end(200),
        ];
        let rec = open_parts(vec![part(format, 0, 3, packets)]);

        let base = reconstruct(&rec, Options::default()).unwrap();
        assert!(base.client_camera.is_none());
        assert!(base.telemetry.is_none());
        assert_eq!(
            base.client_camera_at(Moment::Time(150)),
            Err(CameraGap::NotRequested)
        );
        assert_eq!(
            base.telemetry_at(Moment::Time(150)),
            Err(TelemetryGap::NotRequested)
        );

        let full = reconstruct(
            &rec,
            Options {
                max_client_camera_samples: 100,
                max_telemetry_samples: 100,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(base.final_state, full.final_state);
        assert_eq!(base.events, full.events);
        assert_eq!(base.coverage, full.coverage);
        assert_eq!(full.client_camera.as_ref().unwrap().samples.len(), 1);
        assert_eq!(full.telemetry.as_ref().unwrap().samples.len(), 1);
    }
}

#[test]
fn camera_reference_handles_death_spectator_projectile_and_reused_entity_id() {
    for format in FORMATS {
        let packets = vec![
            // Camera before hero spawn -> Unavailable
            (PacketType::Mpi, Some(50), mode_pkt(26)),
            (
                PacketType::Mpi,
                Some(60),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [100.0, 20.0, 50.0],
                    1.191_753_6,
                    [0.0; 3],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            // Spawn HERO alive
            (PacketType::Ecs, Some(100), create(HERO, true, 7, 3, 0)),
            (PacketType::Mpi, Some(110), owned(3, HERO)),
            (PacketType::Mpi, Some(115), status(HERO, 0)),
            (PacketType::Mpi, Some(120), local_player_pkt(3, 7)),
            (PacketType::Mpi, Some(130), mode_pkt(0)),
            (
                PacketType::Mpi,
                Some(140),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [1.0, 3.0, -19.0],
                    1.0,
                    [-19.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            // Guided projectile follow-cam (resolved)
            (
                PacketType::Ecs,
                Some(200),
                create_projectile(MISSILE, true, b"demo_missile"),
            ),
            (PacketType::Mpi, Some(210), mode_pkt(56)),
            (
                PacketType::Mpi,
                Some(220),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.0, -50.0],
                    3.732_051,
                    [-50.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0],
                    true,
                    MISSILE,
                ),
            ),
            // Expiring projectile: flag_6=true, entity=0 -> AttachedUnresolved(None)
            (
                PacketType::Mpi,
                Some(250),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.0, -50.0],
                    3.732_051,
                    [-50.0, 0.0, 0.0],
                    [0.0, 0.0, 1.0],
                    true,
                    EntityId(0),
                ),
            ),
            // HERO dies (UnitState::Dead) -> HeroNonAlive; world_position must refuse
            (PacketType::Mpi, Some(270), status(HERO, 2)),
            (PacketType::Mpi, Some(275), mode_pkt(10)),
            (
                PacketType::Mpi,
                Some(280),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [1500.0, 20.0, -800.0],
                    3.732_051,
                    [0.0; 3],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            // Destroy HERO -> Unavailable during removal gap
            (PacketType::Ecs, Some(290), destroy(HERO)),
            (
                PacketType::Mpi,
                Some(295),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [5000.0, 50.0, 0.0],
                    1.191_753_6,
                    [0.0; 3],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            // Reuse exact same wire EntityId HERO for a new spawn episode!
            (PacketType::Ecs, Some(300), create(HERO, false, 8, 3, 3)),
            (PacketType::Mpi, Some(310), owned(3, HERO)),
            (PacketType::Mpi, Some(315), status(HERO, 0)),
            (PacketType::Mpi, Some(320), mode_pkt(32)),
            (
                PacketType::Mpi,
                Some(330),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 4.0, -9.0],
                    1.191_753_6,
                    [-9.0, 4.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            // Switch to distinct HERO_2
            (PacketType::Ecs, Some(350), create(HERO_2, false, 9, 3, 3)),
            (PacketType::Mpi, Some(360), owned(3, HERO_2)),
            (
                PacketType::Mpi,
                Some(370),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -8.0],
                    1.191_753_6,
                    [-8.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            end(400),
        ];
        let rec = open_parts(vec![part(format, 0, 3, packets)]);
        let rep = reconstruct(
            &rec,
            Options {
                max_projectile_samples: 100,
                max_client_camera_samples: 100,
                ..Options::default()
            },
        )
        .unwrap();

        let cam = rep.client_camera.as_ref().unwrap();
        assert_eq!(cam.local_players.len(), 1);
        assert_eq!(cam.local_players[0].value.player_slot, Some(PlayerSlot(3)));
        assert_eq!(cam.decode_errors, 0);

        // Pre-spawn: Unavailable
        let pre = rep.client_camera_at(Moment::Time(60)).unwrap();
        assert_eq!(pre.value.reference, CameraReference::Unavailable);
        assert_eq!(pre.value.reference_episode(), None);

        // Alive HERO (first episode)
        let s_hero1 = rep.client_camera_at(Moment::Time(150)).unwrap();
        let ep_hero1 = s_hero1.value.reference_episode().unwrap();
        assert_eq!(ep_hero1.entity, HERO);
        assert_eq!(s_hero1.value.reference, CameraReference::Hero(ep_hero1));
        assert_eq!(s_hero1.value.camera_index, Some(0));
        assert!((s_hero1.value.fov_degrees().unwrap() - 90.0).abs() < 1e-3);
        assert_eq!(
            s_hero1
                .value
                .world_position(ep_hero1, [100.0, 500.0, 200.0]),
            Some([101.0, 503.0, 181.0])
        );

        // Projectile follow-cam (resolved)
        let s_msl = rep.client_camera_at(Moment::Time(220)).unwrap();
        let ep_msl = s_msl.value.reference_episode().unwrap();
        assert_eq!(ep_msl.entity, MISSILE);
        assert_eq!(s_msl.value.reference, CameraReference::Attached(ep_msl));
        // Wrong episode (HERO instead of MISSILE) MUST return None
        assert_eq!(
            s_msl.value.world_position(ep_hero1, [100.0, 500.0, 200.0]),
            None
        );
        assert_eq!(
            s_msl.value.world_position(ep_msl, [1000.0, 600.0, 500.0]),
            Some([1000.0, 600.0, 450.0])
        );

        // Expiring projectile: flag_6=true, entity=0 -> AttachedUnresolved(None)
        let s_unres = rep.client_camera_at(Moment::Time(250)).unwrap();
        assert_eq!(
            s_unres.value.reference,
            CameraReference::AttachedUnresolved(None)
        );
        assert_eq!(s_unres.value.world_position(ep_hero1, [0.0; 3]), None);
        assert_eq!(s_unres.value.world_position(ep_msl, [0.0; 3]), None);

        // Dead hero -> HeroNonAlive; world_position refuses even with matching episode
        let s_dead = rep.client_camera_at(Moment::Time(280)).unwrap();
        assert_eq!(
            s_dead.value.reference,
            CameraReference::HeroNonAlive {
                episode: ep_hero1,
                state: UnitState::Dead,
            }
        );
        assert_eq!(s_dead.value.reference_episode(), None);
        assert_eq!(
            s_dead.value.world_position(ep_hero1, [100.0, 500.0, 200.0]),
            None
        );

        // Removed hero -> Unavailable
        let s_gone = rep.client_camera_at(Moment::Time(295)).unwrap();
        assert_eq!(s_gone.value.reference, CameraReference::Unavailable);

        // Reused wire EntityId HERO: distinct Episode; old episode MUST NOT match!
        let s_reused = rep.client_camera_at(Moment::Time(330)).unwrap();
        let ep_hero_reused = s_reused.value.reference_episode().unwrap();
        assert_eq!(ep_hero_reused.entity, HERO);
        assert_ne!(ep_hero_reused, ep_hero1);
        assert_eq!(s_reused.value.world_position(ep_hero1, [0.0; 3]), None);
        assert_eq!(
            s_reused
                .value
                .world_position(ep_hero_reused, [10.0, 20.0, 30.0]),
            Some([10.0, 24.0, 21.0])
        );

        // Distinct HERO_2
        let s_hero2 = rep.client_camera_at(Moment::Time(370)).unwrap();
        assert_eq!(
            s_hero2.value.reference_episode().map(|e| e.entity),
            Some(HERO_2)
        );

        // Past highest clock -> AfterEnd
        assert_eq!(
            rep.client_camera_at(Moment::Time(500)),
            Err(CameraGap::AfterEnd)
        );
    }
}

#[test]
fn telemetry_accessors_omitted_zero_and_unknown_channels() {
    for format in FORMATS {
        let packets = vec![
            (PacketType::Ecs, Some(100), create(HERO, true, 7, 3, 0)),
            (PacketType::Mpi, Some(110), owned(3, HERO)),
            (
                PacketType::Mpi,
                Some(200),
                float_bank_pkt(&[
                    (channel::INDICATED_AIRSPEED, 195.0),
                    (channel::MACH, 0.72),
                    (channel::VERTICAL_SPEED, 12.5),
                    (channel::ALTIMETER, 9840.0),
                    (channel::COMPASS_HEADING, 270.0),
                    (channel::HORIZON_PITCH, -8.5),
                    (channel::HORIZON_ROLL, 15.0),
                    (channel::NORMAL_LOAD_FACTOR_G, 4.2),
                    (channel::ANGLE_OF_ATTACK_DEG, 6.1),
                    (channel::ENGINE_THROTTLE_0, 1.1),
                    (channel::ENGINE_RPM_0, 12400.0),
                    (channel::ENGINE_COOLANT_OR_EXHAUST_TEMP_C_0, 780.0),
                    (channel::FUEL_MASS_KG, 1450.0),
                    (channel::LANDING_GEAR, 1.0),
                    (channel::FLAPS, 0.5),
                    (channel::AIRBRAKE_INDICATOR, 0.8),
                    (channel::WING_SWEEP_INDICATOR, 0.25),
                    (channel::WEAPON_AMMO_COUNTER_0, 180.0),
                    (777, 42.0), // unknown out-of-range channel preserved verbatim
                ]),
            ),
            // Next snapshot omits gear/flaps/airbrake (|value| <= 1e-5)
            (
                PacketType::Mpi,
                Some(450),
                float_bank_pkt(&[
                    (channel::INDICATED_AIRSPEED, 220.0),
                    (channel::ENGINE_THROTTLE_0, 1.0),
                ]),
            ),
            end(500),
        ];
        let rec = open_parts(vec![part(format, 0, 3, packets)]);
        let rep = reconstruct(
            &rec,
            Options {
                max_telemetry_samples: 100,
                ..Options::default()
            },
        )
        .unwrap();

        let tel = rep.telemetry.as_ref().unwrap();
        assert_eq!(tel.samples.len(), 2);
        assert_eq!(tel.decode_errors, 0);
        assert_eq!(
            rep.telemetry_at(Moment::Time(150)),
            Err(TelemetryGap::NotObserved)
        );

        let t0 = &rep.telemetry_at(Moment::Time(300)).unwrap().value;
        let ep = t0.episode.unwrap();
        assert_eq!(ep.entity, HERO);
        assert_eq!(t0.ias_mps(), Some(195.0));
        assert_eq!(t0.mach(), Some(0.72));
        assert_eq!(t0.vertical_speed_mps(), Some(12.5));
        assert_eq!(t0.cockpit_altimeter(), Some(9840.0));
        assert_eq!(t0.compass_degrees(), Some(270.0));
        assert_eq!(t0.horizon_pitch_degrees(), Some(-8.5));
        assert_eq!(t0.horizon_roll_degrees(), Some(15.0));
        assert_eq!(t0.normal_g(), Some(4.2));
        assert_eq!(t0.aoa_degrees(), Some(6.1));
        assert_eq!(t0.throttle(0), Some(1.1));
        assert_eq!(t0.throttle(6), None);
        assert_eq!(t0.rpm(0), Some(12400.0));
        assert_eq!(t0.coolant_or_exhaust_temperature_c(0), Some(780.0));
        assert_eq!(t0.fuel_kg(), Some(1450.0));
        assert_eq!(t0.gear(), Some(1.0));
        assert_eq!(t0.flaps(), Some(0.5));
        assert_eq!(t0.airbrake(), Some(0.8));
        assert_eq!(t0.wing_sweep(), Some(0.25));
        assert_eq!(t0.ammo_counter(0), Some(180.0));
        assert_eq!(t0.get(777), Some(42.0));
        assert_eq!(
            wrpl_reconstruct::telemetry::TelemetrySample::channel(channel::INDICATED_AIRSPEED),
            Some(FloatChannel::IndicatedAirspeed)
        );
        assert_eq!(
            wrpl_reconstruct::telemetry::TelemetrySample::channel(777),
            None
        );

        // Second snapshot: omitted gear returns None (no fabricated 0.0)
        let t1 = &rep.telemetry_at(Moment::Time(480)).unwrap().value;
        assert_eq!(t1.ias_mps(), Some(220.0));
        assert_eq!(t1.gear(), None);
        assert!(tel.observed_channels().contains(&channel::LANDING_GEAR));
        assert!(
            tel.observed_channels_for_episode(ep)
                .contains(&channel::LANDING_GEAR)
        );
        assert!(tel.observed_channels().contains(&777));
        assert_eq!(tel.for_episode(ep).count(), 2);

        assert_eq!(
            rep.telemetry_at(Moment::Time(600)),
            Err(TelemetryGap::AfterEnd)
        );
    }
}

#[test]
fn clock_regression_refuses_ambiguous_time_but_allows_packet_lookup() {
    let packets = vec![
        (
            PacketType::Mpi,
            Some(100),
            camera_pkt(
                [0.0, 0.0, 0.0, 1.0],
                [0.0, 3.0, -10.0],
                1.0,
                [-10.0, 3.0, 0.0],
                [0.0, 0.0, 1.0],
                false,
                EntityId(0),
            ),
        ),
        (
            PacketType::Mpi,
            Some(100),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 100.0)]),
        ),
        (
            PacketType::Mpi,
            Some(200),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 200.0)]),
        ),
        // Clock steps backwards to 150 ms -> [150, 200) is regressed/ambiguous
        (
            PacketType::Mpi,
            Some(150),
            camera_pkt(
                [0.0, 0.0, 0.0, 1.0],
                [0.0, 3.0, -20.0],
                2.0,
                [-20.0, 3.0, 0.0],
                [0.0, 0.0, 1.0],
                false,
                EntityId(0),
            ),
        ),
        (
            PacketType::Mpi,
            Some(150),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 150.0)]),
        ),
        (
            PacketType::Mpi,
            Some(250),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 250.0)]),
        ),
        end(300),
    ];
    let rec = open_parts(vec![part(FORMAT_18C37, 0, 3, packets)]);
    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 100,
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();

    assert_eq!(rep.regressed_times(), std::slice::from_ref(&(150..200)));
    assert_eq!(
        rep.client_camera_at(Moment::Time(150)),
        Err(CameraGap::Untimed)
    );
    assert_eq!(
        rep.client_camera_at(Moment::Time(180)),
        Err(CameraGap::Untimed)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(150)),
        Err(TelemetryGap::Untimed)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(199)),
        Err(TelemetryGap::Untimed)
    );

    assert_eq!(
        rep.telemetry_at(Moment::Time(120)).unwrap().value.ias_mps(),
        Some(100.0)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(250)).unwrap().value.ias_mps(),
        Some(250.0)
    );

    let cam = rep.client_camera.as_ref().unwrap();
    let pkt_idx = cam.samples[1].at.stream_packet_index;
    assert_eq!(
        rep.client_camera_at(Moment::Packet(pkt_idx))
            .unwrap()
            .value
            .projection_scale,
        Some(2.0)
    );
}

#[test]
fn missing_part_never_carries_stale_camera_mode_or_telemetry() {
    let p0 = part(
        FORMAT_18C37,
        0,
        3,
        vec![
            (PacketType::Mpi, Some(100), mode_pkt(7)),
            (
                PacketType::Mpi,
                Some(120),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -15.0],
                    1.0,
                    [-15.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            (
                PacketType::Mpi,
                Some(120),
                float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 180.0)]),
            ),
            next(2),
        ],
    );
    let p2 = part(
        FORMAT_18C37,
        2,
        3,
        vec![
            (PacketType::Mpi, Some(500), local_player_pkt(3, 7)),
            (
                PacketType::Mpi,
                Some(600),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -18.0],
                    1.5,
                    [-18.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            (
                PacketType::Mpi,
                Some(600),
                float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 240.0)]),
            ),
            end(700),
        ],
    );
    let rec = open_parts(vec![p0, p2]);
    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 100,
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();

    assert_eq!(
        rep.client_camera_at(Moment::Time(120))
            .unwrap()
            .value
            .camera_index,
        Some(7)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(120)).unwrap().value.ias_mps(),
        Some(180.0)
    );
    assert_eq!(
        rep.client_camera_at(Moment::Time(300)),
        Err(CameraGap::MissingPart)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(300)),
        Err(TelemetryGap::MissingPart)
    );
    assert_eq!(
        rep.client_camera_at(Moment::Time(500)),
        Err(CameraGap::MissingPart)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(500)),
        Err(TelemetryGap::MissingPart)
    );

    let post_cam = rep.client_camera_at(Moment::Time(600)).unwrap();
    assert_eq!(post_cam.value.camera_index, None);
    assert_eq!(post_cam.value.projection_scale, Some(1.5));
    assert_eq!(
        rep.telemetry_at(Moment::Time(600)).unwrap().value.ias_mps(),
        Some(240.0)
    );
}

#[test]
fn truncation_limits_and_malformed_payloads() {
    let packets = vec![
        (
            PacketType::Mpi,
            Some(100),
            mpi_to(&replay_obj(), id::REPLAY_CAMERA_STATE, &[0xFF, 0xFF]),
        ),
        (
            PacketType::Mpi,
            Some(100),
            mpi_to(&replay_obj(), id::REPLAY_FLOAT_BANK, &[0x10, 0x05, 0x00]),
        ),
        (
            PacketType::Mpi,
            Some(200),
            camera_pkt(
                [0.0, 0.0, 0.0, 1.0],
                [0.0, 3.0, -10.0],
                1.0,
                [-10.0, 3.0, 0.0],
                [0.0, 0.0, 1.0],
                false,
                EntityId(0),
            ),
        ),
        (
            PacketType::Mpi,
            Some(200),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 110.0)]),
        ),
        (
            PacketType::Mpi,
            Some(300),
            camera_pkt(
                [0.0, 0.0, 0.0, 1.0],
                [0.0, 3.0, -12.0],
                1.2,
                [-12.0, 3.0, 0.0],
                [0.0, 0.0, 1.0],
                false,
                EntityId(0),
            ),
        ),
        (
            PacketType::Mpi,
            Some(300),
            float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 120.0)]),
        ),
        end(400),
    ];
    let rec = open_parts(vec![part(FORMAT_18C37, 0, 3, packets)]);
    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 1,
            max_telemetry_samples: 1,
            ..Options::default()
        },
    )
    .unwrap();

    let cam = rep.client_camera.as_ref().unwrap();
    assert_eq!(cam.decode_errors, 1);
    assert_eq!(cam.samples.len(), 1);
    assert_eq!(cam.omitted, 1);
    assert!(cam.ended.is_some());
    assert!(rep.client_camera_at(Moment::Time(200)).is_ok());
    assert_eq!(
        rep.client_camera_at(Moment::Time(300)),
        Err(CameraGap::Ended)
    );

    let tel = rep.telemetry.as_ref().unwrap();
    assert_eq!(tel.decode_errors, 1);
    assert_eq!(tel.samples.len(), 1);
    assert_eq!(tel.omitted, 1);
    assert!(tel.ended.is_some());
    assert_eq!(
        rep.telemetry_at(Moment::Time(200)).unwrap().value.ias_mps(),
        Some(110.0)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(300)),
        Err(TelemetryGap::Ended)
    );
}

#[test]
fn untimed_packet_after_missing_part_does_not_poison_pre_gap_lookup() {
    let p0 = part(
        FORMAT_18C37,
        0,
        3,
        vec![
            (
                PacketType::Mpi,
                Some(120),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -15.0],
                    1.0,
                    [-15.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            (
                PacketType::Mpi,
                Some(120),
                float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 185.0)]),
            ),
            next(2),
        ],
    );
    let p2 = part(
        FORMAT_18C37,
        2,
        3,
        vec![
            (
                PacketType::Mpi,
                None,
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -16.0],
                    1.2,
                    [-16.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            (
                PacketType::Mpi,
                None,
                float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 190.0)]),
            ),
            end(500),
        ],
    );
    let rec = open_parts(vec![p0, p2]);
    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 1,
            max_telemetry_samples: 1,
            ..Options::default()
        },
    )
    .unwrap();

    assert_eq!(
        rep.client_camera_at(Moment::Time(120))
            .unwrap()
            .value
            .projection_scale,
        Some(1.0)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(120)).unwrap().value.ias_mps(),
        Some(185.0)
    );
}

#[test]
fn server_mode_sentinel_and_all_untimed_recording() {
    let rec = open_parts(vec![part(
        FORMAT_18C37,
        0,
        -1,
        vec![
            (PacketType::Mpi, Some(100), mode_pkt(u32::MAX)),
            (PacketType::Mpi, Some(120), mode_pkt(4)),
            (PacketType::Mpi, Some(140), mode_pkt(u32::MAX)),
            (
                PacketType::Mpi,
                Some(160),
                camera_pkt(
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 3.0, -10.0],
                    1.0,
                    [-10.0, 3.0, 0.0],
                    [0.0, 0.0, 1.0],
                    false,
                    EntityId(0),
                ),
            ),
            end(200),
        ],
    )]);
    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    let cam = rep.client_camera.as_ref().unwrap();
    assert_eq!(cam.mode_changes.len(), 3);
    assert_eq!(cam.mode_changes[0].value, None);
    assert_eq!(cam.mode_changes[1].value, Some(4));
    assert_eq!(cam.mode_changes[2].value, None);
    assert_eq!(cam.mode_at(Moment::Time(100)).unwrap().value, None);
    assert_eq!(cam.mode_at(Moment::Time(125)).unwrap().value, Some(4));
    assert_eq!(cam.mode_at(Moment::Time(150)).unwrap().value, None);
    assert_eq!(cam.samples[0].value.camera_index, None);

    let untimed = open_parts(vec![part(
        FORMAT_18C37,
        0,
        3,
        vec![(PacketType::Mpi, None, local_player_pkt(3, 7))],
    )]);
    let rep_untimed = reconstruct(
        &untimed,
        Options {
            max_client_camera_samples: 100,
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(
        rep_untimed.client_camera_at(Moment::Time(0)),
        Err(CameraGap::AfterEnd)
    );
    assert_eq!(
        rep_untimed.telemetry_at(Moment::Time(0)),
        Err(TelemetryGap::AfterEnd)
    );
}

#[test]
fn omitted_flag_6_stays_unavailable_and_malformed_local_player_counts_for_telemetry() {
    // Build a 0xD043 packet carrying rotation (field 1) and world_offset (field 2),
    // but omitting flag_6 (field 6). Even with a live hero, reference must be Unavailable.
    let partial_cam = mpi_to(
        &replay_obj(),
        id::REPLAY_CAMERA_STATE,
        &table(&[
            (1, f4_bits([0.0, 0.0, 0.0, 1.0])),
            (2, f3_bits([1.0, 2.0, 3.0])),
        ]),
    );
    let bad_lp = mpi_to(&replay_obj(), id::REPLAY_LOCAL_PLAYER, &[0xFF, 0xFF]);

    let rec = open_parts(vec![part(
        FORMAT_18C37,
        0,
        3,
        vec![
            (PacketType::Mpi, Some(100), local_player_pkt(3, 7)),
            (PacketType::Ecs, Some(120), create(HERO, true, 7, 3, 0)),
            (PacketType::Mpi, Some(125), owned(3, HERO)),
            (PacketType::Mpi, Some(150), partial_cam),
            (PacketType::Mpi, Some(160), bad_lp),
            end(200),
        ],
    )]);

    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    let cam = rep.client_camera.as_ref().unwrap();
    assert_eq!(cam.samples.len(), 1);
    assert_eq!(cam.samples[0].value.reference, CameraReference::Unavailable);
    assert_eq!(cam.samples[0].value.reference_episode(), None);
    let hero_ep = rep.vehicles[0].episode;
    assert_eq!(
        cam.samples[0]
            .value
            .world_position(hero_ep, [0.0, 100.0, 0.0]),
        None
    );

    // Telemetry-only reconstruction still counts malformed 0xD045 packets.
    let rep_tel = reconstruct(
        &rec,
        Options {
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(rep_tel.telemetry.as_ref().unwrap().decode_errors, 1);
}

#[test]
fn missing_part_and_seek_entry_with_no_prior_samples_report_missing_part() {
    // Part 0 has no camera or telemetry samples and links straight to part 2 (skipping part 1).
    let rec = open_parts(vec![
        part(
            FORMAT_18C37,
            0,
            3,
            vec![
                (PacketType::Mpi, Some(100), local_player_pkt(3, 7)),
                (
                    PacketType::NextSegment,
                    Some(150),
                    2u16.to_le_bytes().to_vec(),
                ),
            ],
        ),
        part(
            FORMAT_18C37,
            2,
            3,
            vec![
                (PacketType::Mpi, Some(500), local_player_pkt(3, 7)),
                (
                    PacketType::Mpi,
                    Some(600),
                    camera_pkt(
                        [0.0, 0.0, 0.0, 1.0],
                        [0.0, 3.0, -10.0],
                        1.0,
                        [-10.0, 3.0, 0.0],
                        [0.0, 0.0, 1.0],
                        false,
                        EntityId(0),
                    ),
                ),
                (
                    PacketType::Mpi,
                    Some(600),
                    float_bank_pkt(&[(channel::INDICATED_AIRSPEED, 150.0)]),
                ),
                end(700),
            ],
        ),
    ]);

    let rep = reconstruct(
        &rec,
        Options {
            max_client_camera_samples: 100,
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    // Before gap: genuinely NotObserved.
    assert_eq!(
        rep.client_camera_at(Moment::Time(100)),
        Err(CameraGap::NotObserved)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(100)),
        Err(TelemetryGap::NotObserved)
    );
    // After gap, before the first post-gap sample: MissingPart (not NotObserved).
    assert_eq!(
        rep.client_camera_at(Moment::Time(550)),
        Err(CameraGap::MissingPart)
    );
    assert_eq!(
        rep.telemetry_at(Moment::Time(550)),
        Err(TelemetryGap::MissingPart)
    );
    // At/after the first post-gap sample: Ok.
    assert!(rep.client_camera_at(Moment::Time(600)).is_ok());
    assert!(rep.telemetry_at(Moment::Time(600)).is_ok());

    // Seek entry on a server snapshot (even part >= 2) with no prior samples returns MissingPart.
    let seek_rec = open_parts(vec![
        part(
            FORMAT_18C37,
            2,
            i32::MIN,
            vec![(
                PacketType::NextSegment,
                Some(500),
                3u16.to_le_bytes().to_vec(),
            )],
        ),
        part(
            FORMAT_18C37,
            3,
            i32::MIN,
            vec![
                (PacketType::Mpi, Some(550), local_player_pkt(3, 7)),
                end(600),
            ],
        ),
    ]);
    let seek_rep = reconstruct_from_seek(
        &seek_rec,
        2,
        Options {
            max_client_camera_samples: 100,
            max_telemetry_samples: 100,
            ..Options::default()
        },
    )
    .unwrap();
    assert_eq!(
        seek_rep.client_camera_at(Moment::Time(550)),
        Err(CameraGap::MissingPart)
    );
    assert_eq!(
        seek_rep.telemetry_at(Moment::Time(550)),
        Err(TelemetryGap::MissingPart)
    );
}
