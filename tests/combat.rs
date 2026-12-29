//! Joins of vehicles, weapons, projectiles and gameplay entries.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::combat::{Combat, CombatKind, Launch, TurretLink};
use wrpl_reconstruct::players::Source;
use wrpl_reconstruct::projectiles::{Projectile, ProjectileEnd};
use wrpl_reconstruct::timeline::{GameplayKind, HitFlight, RoundStart};
use wrpl_reconstruct::weapons::{TurretSlot, WeaponPosition, WeaponRecords};
use wrpl_reconstruct::{
    Freshness, Issue, Moment, Options, Report, reconstruct, reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(20 << 10);
const B: EntityId = EntityId(21 << 10);
const SHOT: EntityId = EntityId(30 << 10);
const OTHER: EntityId = EntityId(31 << 10);
const STEP: f32 = 1.0 / 48.0;
const PLACE: [f32; 3] = [1.0, 2.0, 3.0];

fn options() -> Options {
    Options {
        max_track_points: 1000,
        max_timeline_events: 1000,
        max_weapon_observations: 1000,
        max_projectile_samples: 1000,
        ..Options::default()
    }
}

fn run(format: u32, packets: Vec<Packet>, options: Options) -> Report {
    let mut all = vec![(PacketType::ReplayHeaderInfo, Some(0), class_sync())];
    all.extend(packets);
    all.push(end(9000));
    let part = part(format, 0, SERVER_PLAYER_NO, all);
    let recording = Recording::open([&part[..]], Limits::default()).unwrap();
    reconstruct(&recording, options).unwrap()
}

fn ecs(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Ecs, Some(time), data)
}
fn mpi(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Mpi, Some(time), data)
}
fn missile(time: u32, id: EntityId, define: bool, owner: EntityId, seconds: f32) -> Packet {
    let descriptor = rocket(owner, 19, true, PLACE, seconds);
    ecs(time, create_projectile(id, define, &descriptor))
}
fn sample(time: u32, id: EntityId, tick: i32) -> Packet {
    let shot = Shot {
        entity: id,
        tick,
        position: PLACE,
        velocity: 0,
        heading: 0.0,
        target: None,
    };
    mpi(time, projectile_sync(&[shot]))
}
/// The vehicles A of player 3 with index 7 and B of player 4 with index 8.
fn vehicles() -> Vec<Packet> {
    vec![
        ecs(10, create(A, true, 7, 3, 3)),
        ecs(10, create(B, false, 8, 4, 3)),
    ]
}
fn turrets(format: u32, time: u32, seq: u16) -> Packet {
    let state = ground_state([0; 3], &[Some(([100, 0], [1, 0]))], &[]);
    let record = ground_slots(format, id::GROUND_SYNC, seq, 0, 1, &state);
    mpi(time, record)
}

fn list(report: &Report) -> &[Projectile] {
    &report.projectiles.as_ref().unwrap().list
}
fn hits(combat: &Combat<'_>, p: &Projectile) -> Vec<u64> {
    let hits = combat.hits_of(p);
    hits.map(|(e, _)| e.at.stream_packet_index).collect()
}
/// The packet of the launch message.
fn message(combat: &Combat<'_>, p: &Projectile) -> Option<u64> {
    match combat.launch_of(p).unwrap() {
        Launch::Message(m) => Some(m.at.stream_packet_index),
        _ => None,
    }
}

#[test]
fn a_launch_leads_from_the_vehicle_to_the_end_of_the_projectile() {
    for format in FORMATS {
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            turrets(format, 100, 1),                                     // 3
            ecs(1500, launch_shell(A, 19, 0, 1.5)),                      // 4
            missile(1520, SHOT, true, A, 1.5 + STEP),                    // 5
            sample(1560, SHOT, 75),                                      // 6
            sample(1900, SHOT, 91),                                      // 7
            ecs(2000, explosion(A, SHOT, PLACE)),                        // 8
            mpi(2000, hit_with(B, 7, 7, 2.0, (SHOT.0, 9), &[Hp::Zero])), // 9
            mpi(2000, hit_with(B, 7, 7, 2.0, (SHOT.0, 9), &[Hp::Zero])), // 10, a copy
            mpi(2000, hit_camera(B, 7, (SHOT, 8), 0)),                   // 11
            mpi(2000, kill_with(3, 8, 7, b"weapon")),                    // 12
            ecs(2020, destroy(SHOT)),                                    // 13
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        let vehicle = combat.vehicles().next().unwrap();
        let a = vehicle.info.episode;
        assert_eq!(a.entity, A);
        assert_eq!(vehicle.weapons.unwrap().firings.len(), 1);
        let p = combat.projectiles_of(a).next().unwrap();
        assert_eq!(
            (p.launcher_slot, p.end()),
            (Some(3), ProjectileEnd::Explosion)
        );
        assert_eq!(p.longest_gap_ms(), Some(340));
        assert_eq!(message(&combat, p), Some(4));
        let (state, age) = combat.turrets_before_launch(p).unwrap();
        assert_eq!(state.time_ms(), Some(100));
        assert_eq!(age, Freshness::LastKnown { age_ms: 1420 });
        let Some(TurretLink::Recorded(slot)) = combat.turret_of(p) else {
            panic!("a hit camera names the slot");
        };
        assert_eq!(
            (slot.value, slot.at.stream_packet_index),
            (TurretSlot(0), 11)
        );

        // The copy is no second hit, and the kill message names no projectile.
        let found: Vec<_> = combat.hits_of(p).collect();
        let [(event, hit)] = found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(event.at.stream_packet_index, 9);
        assert_eq!(hit.victim.entity, B);
        let detail = hit.detail.unwrap();
        assert_eq!((detail.props, detail.weapon), (9, WeaponPosition(3)));
        assert_eq!(detail.position, [4.0, 5.0, 6.0]);
        let packets: Vec<_> = combat
            .projectile_entries(p)
            .map(|e| e.at.stream_packet_index)
            .collect();
        assert_eq!(packets, [4, 5, 8, 9, 10, 13]);
        // The victim's entries hold the hit and the kill, but no launch.
        let b = report.vehicles[1].episode;
        let of_b = combat.vehicle_entries(b).map(|e| match e.kind {
            CombatKind::Gameplay(e) => match e.kind {
                GameplayKind::Hit(_) => "hit",
                GameplayKind::Kill(_) => "kill",
                _ => "other",
            },
            _ => "another list",
        });
        let of_b: Vec<_> = of_b.filter(|&k| k != "other").collect();
        assert_eq!(of_b, ["hit", "hit", "kill"]);
        assert_eq!(combat.projectiles_of(b).count(), 0);
        assert!(
            combat
                .vehicle_entries(a)
                .any(|e| matches!(e.kind, CombatKind::Exploded(_)))
        );
    }
}

#[test]
fn entries_are_in_packet_order_and_keep_the_timeline() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            mpi(200, byte_fields(B, id::UNIT_SINGLE_SHOT, &[4, 0, 0])),
            mpi(210, byte_fields(A, id::UNIT_SINGLE_SHOT, &[1, 0, 0])),
            ecs(220, launch_shell(A, 19, 0, 0.22)),
            missile(240, SHOT, true, A, 0.22 + STEP),
            mpi(300, status(B, 2)),
            ecs(400, destroy(SHOT)),
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        let packets = combat.entries().iter().map(|e| e.at.stream_packet_index);
        assert!(packets.is_sorted());
        let kept: Vec<_> = combat
            .entries()
            .iter()
            .filter_map(|e| match e.kind {
                CombatKind::Gameplay(e) => Some(e),
                _ => None,
            })
            .collect();
        let events: Vec<_> = report.timeline.as_ref().unwrap().events.iter().collect();
        assert_eq!(kept, events);
    }
}

#[test]
fn reused_ids_keep_launches_and_hits_apart() {
    for format in FORMATS {
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            ecs(1500, launch_shell(A, 19, 0, 1.5)),              // 3
            missile(1520, SHOT, true, A, 1.5 + STEP),            // 4
            mpi(1600, hit_with(B, 7, 7, 1.6, (SHOT.0, 9), &[])), // 5
            ecs(1700, destroy(SHOT)),                            // 6
            mpi(1800, hit_with(B, 7, 7, 1.8, (SHOT.0, 9), &[])), // 7, no projectile
            // The vehicle's ID and unit index return with another owner.
            ecs(2000, destroy(A)),                               // 8
            ecs(2100, create(A, false, 7, 5, 3)),                // 9
            missile(2500, SHOT, false, A, 1.5 + STEP),           // 10
            mpi(2600, hit_with(B, 7, 7, 2.6, (SHOT.0, 9), &[])), // 11
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        let [first, second] = list(&report) else {
            panic!("two projectiles");
        };
        assert_eq!(
            (hits(&combat, first), hits(&combat, second)),
            (vec![5], vec![11])
        );
        assert_eq!(
            (first.launcher_slot, second.launcher_slot),
            (Some(3), Some(5))
        );
        assert_ne!(first.launcher_episode, second.launcher_episode);
        // The message is to the earlier vehicle with this ID.
        assert_eq!(message(&combat, first), Some(3));
        assert_eq!(combat.launch_of(second), Some(Launch::Missing));
        // An ID alone names no projectile.
        let mut mixed = first.clone();
        mixed.episode.first_packet = 5;
        assert_eq!(
            (combat.launch_of(&mixed), combat.hits_of(&mixed).count()),
            (None, 0)
        );
        assert_eq!(combat.projectile_entries(&mixed).count(), 0);
        for (p, launcher) in [first, second].into_iter().zip([1, 9]) {
            let vehicle = p.launcher_episode.unwrap();
            assert_eq!(vehicle.first_packet, launcher);
            let own: Vec<_> = combat.projectiles_of(vehicle).map(|p| p.episode).collect();
            assert_eq!(own, [p.episode]);
        }
    }
}

#[test]
fn only_vehicle_weapon_and_time_together_match_a_launch() {
    for format in FORMATS {
        let created = 1.5 + STEP;
        let check = |launches: &[Packet], expected: Option<Launch<'_>>| {
            let mut packets = vehicles();
            packets.extend(launches.iter().cloned());
            packets.push(missile(1520, SHOT, true, A, created));
            // Too late to be the launch of this creation.
            packets.push(ecs(1530, launch_shell(A, 19, 0, created)));
            let report = run(format, packets, options());
            let combat = report.combat();
            let found = combat.launch_of(&list(&report)[0]).unwrap();
            match expected {
                None => assert!(matches!(found, Launch::Message(m) if m.at.time_ms == 1500)),
                Some(expected) => assert_eq!(found, expected),
            }
        };
        let launch =
            |unit, trigger, index, seconds| ecs(1500, launch_shell(unit, trigger, index, seconds));
        // The same clock is not enough: another vehicle, trigger, index or time.
        let near = [
            launch(B, 19, 0, 1.5),
            launch(A, 20, 0, 1.5),
            launch(A, 19, 1, 1.5),
            launch(A, 19, 0, 1.5 - 2.0 * STEP),
            launch(A, 19, 0, 1.5 + 0.5 * STEP),
            launch(A, 19, 0, f32::NAN),
        ];
        check(&near, Some(Launch::Missing));
        for steps in [0.0, 1.0, 2.0] {
            let mut all = near.to_vec();
            all.push(launch(A, 19, 0, created - steps * STEP));
            check(&all, None);
        }
        // Two that fit are not told apart by their order or distance.
        let two = [launch(A, 19, 0, 1.5), launch(A, 19, 0, created)];
        check(&two, Some(Launch::Ambiguous));
        check(&vec![launch(A, 19, 0, 1.5); 40], Some(Launch::Ambiguous));
    }
}

#[test]
fn a_message_that_fits_two_projectiles_belongs_to_none() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, true, A, 1.5 + STEP),
            missile(1520, OTHER, false, A, 1.5 + STEP),
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        for p in list(&report) {
            assert_eq!(combat.launch_of(p), Some(Launch::Ambiguous));
        }
        let firing = combat.entries().iter();
        let mut firing = firing.filter(|e| matches!(e.kind, CombatKind::Firing { .. }));
        assert!(firing.next().unwrap().projectile.is_none());
    }
}

#[test]
fn a_message_that_an_ambiguous_projectile_also_fits_is_ambiguous() {
    for format in FORMATS {
        let at = |steps: f32| 1.5 + steps * STEP;
        let mut packets = vehicles();
        packets.extend([
            ecs(1500, launch_shell(A, 19, 0, at(0.0))),
            ecs(1500, launch_shell(A, 19, 0, at(2.0))),
            // This one fits both messages, the next one only the second.
            missile(1550, SHOT, true, A, at(2.0)),
            missile(1570, OTHER, false, A, at(3.0)),
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        for p in list(&report) {
            assert_eq!(combat.launch_of(p), Some(Launch::Ambiguous));
        }
    }
}

#[test]
fn a_turret_state_with_a_later_clock_has_no_age() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.push(turrets(format, 5000, 1));
        packets.push(missile(1000, SHOT, true, A, 1.0));
        let report = run(format, packets, options());
        let combat = report.combat();
        let (state, age) = combat.turrets_before_launch(&list(&report)[0]).unwrap();
        assert_eq!((state.time_ms(), age), (Some(5000), Freshness::Untimed));
    }
}

#[test]
fn a_slot_passes_only_to_the_same_weapon_and_only_without_a_conflict() {
    for format in FORMATS {
        let other_weapon = rocket(A, 20, true, PLACE, 3.0);
        let by = |unit_type, cameras: &[Packet]| {
            let mut packets = vec![
                ecs(10, create(A, true, 7, 3, unit_type)),
                ecs(10, create(B, false, 8, 4, 3)),
            ];
            packets.push(missile(1000, SHOT, true, A, 1.0));
            packets.push(missile(2000, OTHER, false, A, 2.0));
            let third = EntityId(32 << 10);
            packets.push(ecs(3000, create_projectile(third, false, &other_weapon)));
            packets.push(missile(3100, EntityId(33 << 10), false, B, 3.0));
            packets.extend(cameras.iter().cloned());
            let report = run(format, packets, options());
            let combat = report.combat();
            let links = list(&report).iter().map(|p| match combat.turret_of(p) {
                None => "none",
                Some(TurretLink::Recorded(_)) => "recorded",
                Some(TurretLink::SameWeapon(_)) => "same weapon",
                Some(TurretLink::Incomplete(_)) => "incomplete",
            });
            links.collect::<Vec<_>>()
        };
        let of = |cameras: &[Packet]| by(3, cameras);
        let camera = |id, slot| mpi(4000, hit_camera(B, 7, (id, 8), slot));
        assert_eq!(of(&[]), ["none"; 4]);
        assert_eq!(of(&[camera(SHOT, -1), camera(SHOT, 255)]), ["none"; 4]);
        assert_eq!(
            of(&[camera(SHOT, 2)]),
            ["recorded", "same weapon", "none", "none"]
        );
        assert_eq!(of(&[camera(SHOT, 2), camera(OTHER, 1)]), ["none"; 4]);
        // The turret of another vehicle, or a camera of other ammunition.
        let of_other = mpi(4000, hit_camera(A, 8, (SHOT, 8), 2));
        let no_unit = mpi(4000, hit_camera(B, 0xFFFF, (SHOT, 8), 2));
        let other_props = mpi(4000, hit_camera(B, 7, (SHOT, 5), 2));
        assert_eq!(of(&[of_other.clone(), no_unit, other_props]), ["none"; 4]);
        assert_eq!(
            of(&[of_other, camera(SHOT, 1)]),
            ["recorded", "same weapon", "none", "none"]
        );
        // A round of a gun is no projectile entity.
        assert_eq!(of(&[camera(EntityId(77), 2)]), ["none"; 4]);
        // The index of an aircraft has no known meaning.
        assert_eq!(by(0, &[camera(SHOT, 0)]), ["none"; 4]);
    }
}

#[test]
fn a_hit_needs_the_ammunition_of_the_projectile() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            missile(1000, SHOT, true, A, 1.0),
            mpi(1100, hit_with(B, 7, 7, 1.1, (SHOT.0, 5), &[Hp::Zero])),
            // The same vehicle at the same time by a round of a gun.
            mpi(1100, hit_with(B, 7, 7, 1.1, (77, 9), &[Hp::Zero])),
        ]);
        let report = run(format, packets, options());
        let combat = report.combat();
        let p = &list(&report)[0];
        assert!(hits(&combat, p).is_empty());
        assert_eq!(combat.conflicting_hits(), 1);
        // Neither the damage nor the clock makes a link.
        assert_eq!(combat.projectile_entries(p).count(), 1);
    }
}

const FLOWN: Flown = Flown {
    explosion: false,
    direction: [0.0, -0.6, 0.8],
    speed: 700.0,
    travel: 510.0,
    shot: 500.0,
    start: [800.0, -5.0, 60.0],
};

/// The flight in each hit.
fn flights(report: &Report) -> Vec<HitFlight> {
    let events = report.timeline.iter().flat_map(|t| &t.events);
    let hits = events.filter_map(|e| match &e.kind {
        GameplayKind::Hit(hit) => hit.detail,
        _ => None,
    });
    hits.map(|detail| detail.flight).collect()
}

#[test]
fn a_hit_has_the_recorded_flight_and_a_start_only_for_a_round() {
    for format in FORMATS {
        let by = |time, number, flown| mpi(time, hit_flown(B, 7, 1.0, (number, 9), &[], flown));
        let burst = Flown {
            explosion: true,
            ..FLOWN
        };
        let mut packets = vehicles();
        packets.extend([
            missile(1000, SHOT, true, A, 1.0),
            by(1100, 77, FLOWN),
            by(1200, SHOT.0, burst),
            ecs(1300, destroy(SHOT)),
            // Still the number of an entity, also when its slot has the next one.
            by(1400, SHOT.0, FLOWN),
            missile(1410, EntityId(SHOT.0 + 1), false, A, 1.41),
            by(1420, SHOT.0, burst),
            // An older context without these fields.
            mpi(1500, hit_with(B, 7, 7, 1.0, (78, 9), &[])),
        ]);
        let of = |options| flights(&run(format, packets.clone(), options));
        let found = of(options());
        let [round, entity, removed, reused, old] = found[..] else {
            panic!("{found:?}");
        };
        assert_eq!(round.is_explosion, Some(false));
        assert_eq!(round.direction, FLOWN.direction);
        assert_eq!(round.speed, Some(700.0));
        // Not the 510 m that the message has as `travelDistance`.
        assert_eq!(round.distance_from_launch, Some(500.0));
        let start = RoundStart {
            horizontal_speed: 800.0,
            vertical_speed: -5.0,
            altitude: 60.0,
        };
        assert_eq!(round.start, Some(start));
        assert_eq!((entity.is_explosion, entity.start), (Some(true), None));
        assert_eq!(entity.speed, Some(700.0));
        assert_eq!((removed.start, reused.start), (None, None));
        assert_eq!(
            (
                old.is_explosion,
                old.speed,
                old.distance_from_launch,
                old.start
            ),
            (None, None, None, None)
        );
        // Whether an entity has the number does not depend on the other lists.
        let alone = Options {
            max_projectile_samples: 0,
            max_weapon_observations: 0,
            ..options()
        };
        assert_eq!(of(alone), found);
    }
}

#[test]
fn a_round_has_no_start_if_an_entity_with_its_number_can_be_unknown() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let round = |time| mpi(time, hit_flown(B, 7, 1.0, (77, 9), &[], FLOWN));
        let has_start = |report: &Report| -> Vec<bool> {
            let flights = flights(report);
            // The other values do not depend on it.
            assert!(flights.iter().all(|f| f.speed == Some(700.0)));
            flights.iter().map(|f| f.start.is_some()).collect()
        };
        // A packet with entities that does not decode.
        let cut = ecs(1100, vec![wrpl::ecs::kind::CREATION, 0, 0x80]);
        let packets = [vehicles(), vec![round(1000), cut, round(1200)]].concat();
        let report = run(format, packets, options());
        assert_eq!(has_start(&report), [true, false]);

        // A missing part, and an entry at a seek snapshot.
        let of = |parts: Vec<(u16, Vec<Packet>)>, seek: Option<u16>| {
            let parts = parts.into_iter();
            let parts: Vec<_> = parts
                .map(|(number, packets)| part(format, number, SERVER_PLAYER_NO, packets))
                .collect();
            let parts = parts.iter().map(|p| &p[..]);
            let recording = Recording::open(parts, Limits::default()).unwrap();
            has_start(&match seek {
                None => reconstruct(&recording, options()).unwrap(),
                Some(part) => reconstruct_from_seek(&recording, part, options()).unwrap(),
            })
        };
        let first = [vec![head(0)], vehicles(), vec![round(1000)]].concat();
        let last = vec![head(3000), round(3000), end(9000)];
        let gap = vec![
            (0, [first.clone(), vec![next(3)]].concat()),
            (3, last.clone()),
        ];
        assert_eq!(of(gap, None), [true, false]);
        let seek = vec![
            (0, [first, vec![next(1)]].concat()),
            (1, vec![head(1500), next(3)]),
            (2, vec![head(2000), next(3)]),
            (3, last),
        ];
        assert_eq!(of(seek.clone(), None), [true, true]);
        assert_eq!(of(seek, Some(2)), [false]);
    }
}

#[test]
fn missing_context_stays_missing() {
    for format in FORMATS {
        // The launcher is created after its missile, without an explosion, a
        // removal or a launch message that names a live vehicle.
        let packets = vec![
            ecs(5, create(B, true, 8, 4, 3)),
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, true, A, 1.5 + STEP),
            sample(1560, SHOT, 75),
            ecs(1600, create(A, false, 7, 3, 3)),
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let p = &list(&report)[0];
        assert!(p.launcher_episode.is_err() && p.launcher_slot.is_none());
        assert_eq!(
            (p.end(), p.longest_gap_ms()),
            (ProjectileEnd::Open, Some(40))
        );
        assert_eq!(combat.launch_of(p), Some(Launch::Missing));
        assert!(combat.turret_of(p).is_none() && combat.turrets_before_launch(p).is_none());
        assert_eq!(combat.projectile_entries(p).count(), 1);
        for v in combat.vehicles() {
            assert_eq!(combat.projectiles_of(v.info.episode).count(), 0);
        }

        let mut packets = vehicles();
        packets.extend([missile(1000, SHOT, true, A, 1.0), ecs(1100, destroy(SHOT))]);
        let report = run(format, packets, options());
        let p = &list(&report)[0];
        assert_eq!(
            (p.end(), p.longest_gap_ms()),
            (ProjectileEnd::Removal, None)
        );
        assert!(report.combat().turrets_before_launch(p).is_none());
    }
}

#[test]
fn what_was_not_requested_or_kept_is_absent() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            mpi(100, byte_fields(A, id::UNIT_SINGLE_SHOT, &[4, 0, 0])),
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, true, A, 1.5 + STEP),
            sample(1560, SHOT, 75),
            ecs(1600, explosion(A, SHOT, PLACE)),
            mpi(1600, hit_with(B, 7, 7, 1.6, (SHOT.0, 9), &[])),
        ]);
        let of = |change: fn(&mut Options)| {
            let mut options = options();
            change(&mut options);
            run(format, packets.clone(), options)
        };
        let nothing = of(|o| {
            o.max_timeline_events = 0;
            o.max_weapon_observations = 0;
            o.max_projectile_samples = 0;
        });
        assert!(nothing.combat().entries().is_empty());
        assert_eq!(nothing.combat().vehicles().count(), 2);

        let no_weapons = of(|o| o.max_weapon_observations = 0);
        let combat = no_weapons.combat();
        let p = &list(&no_weapons)[0];
        assert!(combat.launch_of(p).is_none());
        assert!(combat.vehicles().all(|v| v.weapons.is_none()));
        assert_eq!(hits(&combat, p).len(), 1);

        let no_timeline = of(|o| o.max_timeline_events = 0);
        let p = &list(&no_timeline)[0];
        let combat = no_timeline.combat();
        assert!(hits(&combat, p).is_empty() && message(&combat, p).is_some());

        let no_projectiles = of(|o| o.max_projectile_samples = 0);
        let combat = no_projectiles.combat();
        assert!(combat.entries().iter().all(|e| e.projectile.is_none()));

        // The message and the explosion do not fit their limits. That there were
        // some is still known.
        let limited = of(|o| {
            o.max_weapon_observations = 1;
            o.max_projectile_samples = 2;
        });
        let p = &list(&limited)[0];
        assert_eq!(limited.weapons.as_ref().unwrap().omitted, 1);
        assert_eq!(limited.projectiles.as_ref().unwrap().omitted, 1);
        assert_eq!((p.end(), p.omitted), (ProjectileEnd::Explosion, 1));
        assert_eq!((p.explosions.len(), p.longest_gap_ms()), (0, None));
        assert_eq!(
            limited.combat().launch_of(p),
            Some(Launch::Incomplete(None))
        );
    }
}

/// Each launch as `m` for its message, `a`, `-`, or `?` with the known message.
fn links(report: &Report) -> Vec<(&'static str, Option<u64>)> {
    let combat = report.combat();
    let link = |p| match combat.launch_of(p).unwrap() {
        Launch::Message(m) => ("m", Some(m.at.stream_packet_index)),
        Launch::Ambiguous => ("a", None),
        Launch::Missing => ("-", None),
        Launch::Incomplete(m) => ("?", m.map(|m| m.at.stream_packet_index)),
    };
    list(report).iter().map(link).collect()
}
/// Launch messages that have a projectile, and those that could have one.
fn messages(report: &Report) -> Vec<(bool, bool)> {
    let combat = report.combat();
    let entries = combat.entries().iter();
    entries
        .filter(|e| matches!(e.kind, CombatKind::Firing { .. }))
        .map(|e| (e.projectile.is_some(), e.incomplete))
        .collect()
}

#[test]
fn an_omitted_projectile_leaves_only_the_launches_that_it_could_fit_open() {
    for format in FORMATS {
        let at = |steps: f32| 1.5 + steps * STEP;
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            ecs(1000, launch_shell(A, 19, 0, 1.0)),    // 3
            missile(1020, SHOT, true, A, 1.0 + STEP),  // 4
            ecs(1500, launch_shell(A, 19, 0, at(0.))), // 5
            missile(1520, OTHER, false, A, at(1.)),    // 6
            // It fits the second message as well.
            missile(1540, EntityId(32 << 10), false, A, at(2.)), // 7
        ]);
        let of = |projectiles| {
            let options = Options {
                max_projectile_samples: projectiles,
                ..options()
            };
            run(format, packets.clone(), options)
        };
        let all = of(1000);
        assert_eq!(links(&all), [("m", Some(3)), ("a", None), ("a", None)]);
        assert_eq!(messages(&all), [(true, false), (false, false)]);
        let limited = of(2);
        assert_eq!(limited.projectiles.as_ref().unwrap().omitted, 1);
        assert_eq!(links(&limited), [("m", Some(3)), ("?", Some(5))]);
        assert_eq!(messages(&limited), [(true, false), (false, true)]);
        // Both of the second launch are omitted.
        let limited = of(1);
        assert_eq!(links(&limited), [("m", Some(3))]);
        assert_eq!(messages(&limited), [(true, false), (false, true)]);
    }
}

#[test]
fn an_omitted_launch_message_leaves_only_later_projectiles_open() {
    for format in FORMATS {
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            ecs(1500, launch_shell(A, 19, 0, 1.5)),        // 3
            ecs(1510, launch_shell(A, 19, 0, 1.5 + STEP)), // 4
            missile(1520, SHOT, true, A, 1.5 + STEP),      // 5
            mpi(1600, byte_fields(A, id::UNIT_SINGLE_SHOT, &[4, 0, 0])), // 6
            ecs(1700, launch_shell(A, 19, 0, 1.7)),        // 7
            missile(1720, OTHER, false, A, 1.7 + STEP),    // 8
        ]);
        let of = |packets: &[Packet], weapons| {
            let options = Options {
                max_weapon_observations: weapons,
                ..options()
            };
            run(format, packets.to_vec(), options)
        };
        assert_eq!(links(&of(&packets, 9)), [("a", None), ("m", Some(7))]);
        // The omitted message fits the projectile as well.
        let limited = of(&packets, 1);
        assert_eq!(links(&limited), [("?", Some(3)), ("?", None)]);
        assert_eq!(messages(&limited), [(false, true)]);
        // Directly after the projectile, it cannot be its launch.
        packets.remove(3);
        assert_eq!(links(&of(&packets, 1)), [("m", Some(3)), ("?", None)],);
        // The end of the lists alone is no omitted launch.
        let limited = of(&packets[..5], 1);
        assert!(limited.weapons.as_ref().unwrap().ended.is_some());
        assert_eq!(links(&limited), [("m", Some(3))]);
    }
}

#[test]
fn a_launch_that_does_not_decode_is_not_ignored() {
    for format in FORMATS {
        let mut cut = launch_shell(A, 19, 0, 2.5);
        cut.pop();
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            ecs(1000, launch_shell(A, 19, 0, 1.0)),   // 3
            missile(1020, SHOT, true, A, 1.0 + STEP), // 4
            ecs(2500, cut),                           // 5
            ecs(2500, launch_shell(A, 19, 0, 2.5)),   // 6
            missile(2520, OTHER, false, A, 2.5 + STEP),
        ]);
        let report = run(format, packets.clone(), options());
        assert_eq!(report.weapons.as_ref().unwrap().decode_errors, 1);
        assert_eq!(links(&report), [("m", Some(3)), ("?", Some(6))]);

        // A creation that does not decode, right after the launch or much later. How
        // late the creation of a launch can be recorded is not known.
        packets.remove(4);
        for time in [2530, 8000] {
            let mut packets = packets.clone();
            packets.push(ecs(time, vec![wrpl::ecs::kind::CREATION, 0, 0x80]));
            let report = run(format, packets, options());
            assert!(report.coverage.issues.contains_key(&Issue::EcsDecode));
            assert_eq!(links(&report), [("?", Some(3)), ("?", Some(5))]);
        }
    }
}

#[test]
fn the_end_of_an_incomplete_recording_leaves_every_launch_open() {
    for format in FORMATS {
        let mut packets = vec![(PacketType::ReplayHeaderInfo, Some(0), class_sync())];
        packets.extend(vehicles()); // 1, 2
        packets.extend([
            ecs(1000, launch_shell(A, 19, 0, 1.0)),     // 3
            missile(1020, SHOT, true, A, 1.0 + STEP),   // 4
            ecs(2500, launch_shell(A, 19, 0, 2.5)),     // 5
            missile(2520, OTHER, false, A, 2.5 + STEP), // 6
        ]);
        let mut of = |last: Packet| {
            packets.push(last);
            let part = part(format, 0, SERVER_PLAYER_NO, packets.clone());
            packets.pop();
            let recording = Recording::open([&part[..]], Limits::default()).unwrap();
            reconstruct(&recording, options()).unwrap()
        };
        let whole = of(end(2530));
        assert!(whole.reached_end());
        assert_eq!(links(&whole), [("m", Some(3)), ("m", Some(5))]);
        assert!(!whole.combat().hits_incomplete(&list(&whole)[0]));
        // Part 1 is missing.
        let cut = of(next(1));
        assert!(!cut.reached_end());
        assert_eq!(links(&cut), [("?", Some(3)), ("?", Some(5))]);
        assert_eq!(messages(&cut), [(false, true), (false, true)]);
        assert!(cut.combat().hits_incomplete(&list(&cut)[0]));
        // What the records name themselves stays.
        assert!(list(&cut).iter().all(|p| p.launcher_slot == Some(3)));
    }
}

#[test]
fn a_creation_counts_however_late_it_is_recorded() {
    for format in FORMATS {
        // No bound on the time between a message and its creation is known.
        for (late, timed) in [(1521, true), (8000, true), (8000, false)] {
            let time = |ms| timed.then_some(ms);
            let second = rocket(A, 19, true, PLACE, 1.5 + 2.0 * STEP);
            let mut packets = vec![(PacketType::ReplayHeaderInfo, time(0), class_sync())];
            packets.extend(vehicles().into_iter().map(|p| (p.0, time(10), p.2)));
            packets.extend([
                (PacketType::Ecs, time(1500), launch_shell(A, 19, 0, 1.5)), // 3
                (PacketType::Ecs, time(late), {
                    let first = rocket(A, 19, true, PLACE, 1.5 + STEP);
                    create_projectile(SHOT, true, &first)
                }),
            ]);
            let of = |packets: &[Packet], last: Packet| {
                let packets = [packets, &[last]].concat();
                let part = part(format, 0, SERVER_PLAYER_NO, packets);
                let recording = Recording::open([&part[..]], Limits::default()).unwrap();
                links(&reconstruct(&recording, options()).unwrap())
            };
            assert_eq!(of(&packets, end(9000)), [("m", Some(3))]);
            // The end of the recording is missing, long after the launch.
            assert_eq!(of(&packets, next(1)), [("?", Some(3))]);
            packets.push((
                PacketType::Ecs,
                time(late + 900),
                create_projectile(OTHER, false, &second),
            ));
            assert_eq!(of(&packets, end(9000)), [("a", None), ("a", None)]);
        }
    }
}

#[test]
fn a_skipped_part_leaves_every_launch_open() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let of = |to: u16, present: bool| {
            let mut first = vec![head(0)];
            first.extend(vehicles()); // 1, 2
            first.extend([
                missile(100, EntityId(32 << 10), true, B, 0.1),
                ecs(1500, launch_shell(A, 19, 0, 1.5)),    // 4
                missile(1520, SHOT, false, A, 1.5 + STEP), // 5
                next(to),
            ]);
            // Part 1 has the second candidate.
            let second = missile(1540, OTHER, false, A, 1.5 + 2.0 * STEP);
            let parts = [
                part(format, 0, SERVER_PLAYER_NO, first),
                part(
                    format,
                    1,
                    SERVER_PLAYER_NO,
                    vec![head(1530), second, next(3)],
                ),
                part(format, 3, SERVER_PLAYER_NO, vec![head(3000), end(9000)]),
            ];
            // It can also be absent.
            let parts = parts.iter().enumerate();
            let parts = parts.filter(|&(i, _)| present || i != 1).map(|p| &p.1[..]);
            let recording = Recording::open(parts, Limits::default()).unwrap();
            reconstruct(&recording, options()).unwrap()
        };
        assert_eq!(links(&of(1, true))[1..], [("a", None), ("a", None)]);
        for present in [true, false] {
            let skipped = of(3, present);
            assert!(!skipped.reached_end() && !skipped.is_clean());
            assert_eq!(links(&skipped)[1..], [("?", Some(4))]);
            assert!(skipped.combat().hits_incomplete(&list(&skipped)[1]));
        }
    }
}

#[test]
fn a_part_that_a_client_skips_leaves_every_link_across_it_open() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let of = |to: u16| {
            let mut first = vec![head(0)];
            first.extend(vehicles()); // 1, 2
            first.extend([
                ecs(1500, launch_shell(A, 19, 0, 1.5)),   // 3
                missile(1520, SHOT, true, A, 1.5 + STEP), // 4
                next(to),                                 // 5
            ]);
            let second = vec![
                head(1520),                                          // 6
                mpi(3010, hit_with(B, 7, 7, 3.0, (SHOT.0, 9), &[])), // 7
                ecs(3020, explosion(A, SHOT, PLACE)),                // 8
                end(9000),
            ];
            let parts = [part(format, 0, 5, first), part(format, to, 5, second)];
            let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
            reconstruct(&recording.unwrap(), options()).unwrap()
        };
        let whole = of(1);
        assert!(whole.is_clean() && whole.reached_end() && whole.part_gaps.is_empty());
        assert_eq!(links(&whole), [("m", Some(3))]);
        let p = &list(&whole)[0];
        assert_eq!(hits(&whole.combat(), p), [7]);
        assert_eq!(p.end(), ProjectileEnd::Explosion);

        for to in [2, 3] {
            let skipped = of(to);
            // The parser sees nothing wrong with the numbers of a client.
            assert!(skipped.completion.is_clean_complete());
            assert!(!skipped.is_clean() && !skipped.reached_end());
            let [gap] = skipped.part_gaps[..] else {
                panic!("{:?}", skipped.part_gaps);
            };
            assert_eq!((gap.from_part, gap.to_part), (0, to));
            assert_eq!(gap.next.map(|at| at.stream_packet_index), Some(6));
            assert_eq!(links(&skipped), [("?", Some(3))]);
            // Another projectile can have the ID after the gap.
            let combat = skipped.combat();
            let p = &list(&skipped)[0];
            assert_eq!((hits(&combat, p), p.end()), (vec![], ProjectileEnd::Open));
            let hit = combat.entries().iter().find(|e| {
                matches!(e.kind, CombatKind::Gameplay(e) if matches!(e.kind, GameplayKind::Hit(_)))
            });
            let hit = hit.unwrap();
            assert!(hit.incomplete && hit.projectile.is_none() && hit.vehicles().count() == 0);
            assert_eq!(skipped.projectiles.as_ref().unwrap().unattached.len(), 1);
        }
    }
}

#[test]
fn a_message_in_a_missing_part_is_no_missing_message() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let mut first = vec![head(0)];
        first.extend(vehicles());
        first.extend([missile(100, OTHER, true, B, 0.1), next(2)]);
        let second = vec![
            head(1510),
            ecs(1515, create(A, false, 7, 3, 3)),
            missile(1520, SHOT, false, A, 1.5 + STEP),
            end(9000),
        ];
        let parts = [part(format, 0, 5, first), part(format, 2, 5, second)];
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let report = reconstruct(&recording, options()).unwrap();
        // The vehicle was created again, so the first one was removed in the gap.
        assert_eq!(list(&report)[1].launcher_slot, Some(3));
        assert_eq!(links(&report), [("?", None), ("?", None)]);
    }
}

#[test]
fn many_steps_back_of_the_clock_are_no_missing_part() {
    for format in FORMATS {
        let mut packets = vehicles(); // 1, 2
        packets.push(ecs(1500, launch_shell(A, 19, 0, 1.5))); // 3
        packets.push(missile(1520, SHOT, true, A, 1.5 + STEP));
        // More than the parser lists.
        for _ in 0..300 {
            packets.extend([ecs(3000, destroy(OTHER)), ecs(2000, destroy(OTHER))]);
        }
        let report = run(format, packets, options());
        assert!(report.completion.omitted_anomalies > 0);
        assert_eq!(links(&report), [("m", Some(3))]);
    }
}

#[test]
fn a_creation_that_gives_no_candidate_leaves_the_launch_open() {
    for format in FORMATS {
        let third = EntityId(32 << 10);
        let late = 1.5 + 2.0 * STEP;
        let of = |after: &[Packet]| {
            let mut packets = vehicles(); // 1, 2
            packets.extend([
                missile(500, third, true, B, 0.5),         // 3
                ecs(1500, launch_shell(A, 19, 0, 1.5)),    // 4
                missile(1520, SHOT, false, A, 1.5 + STEP), // 5
            ]);
            packets.extend(after.iter().cloned());
            links(&run(format, packets, options()))[1]
        };
        assert_eq!(of(&[]), ("m", Some(4)));
        // The launcher is removed before the second creation.
        let removed = [ecs(1530, destroy(A)), missile(1540, OTHER, false, A, late)];
        assert_eq!(of(&removed), ("a", None));
        // Its ID is a new vehicle, which did not launch the first one.
        let reused = [
            ecs(1530, destroy(A)),
            ecs(1535, create(A, false, 7, 5, 3)),
            missile(1540, OTHER, false, A, late),
        ];
        assert_eq!(of(&reused), ("m", Some(4)));
        // A descriptor for an entity that has one, and a creation of a live ID.
        let descriptor = rocket(A, 19, true, PLACE, late);
        assert_eq!(
            of(&[ecs(1540, update(third, 1, &descriptor))]),
            ("?", Some(4))
        );
        assert_eq!(of(&[missile(1540, third, false, A, late)]), ("?", Some(4)));
    }
}

#[test]
fn a_turret_slot_of_a_weapon_needs_every_hit_camera() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            missile(1000, SHOT, true, A, 1.0),
            missile(2000, OTHER, false, A, 2.0),
            mpi(3000, hit_camera(B, 7, (SHOT, 8), 2)),
            mpi(3100, hit_camera(B, 7, (OTHER, 8), 1)),
        ]);
        let of = |packets: &[Packet]| {
            let options = Options {
                max_projectile_samples: 3,
                ..options()
            };
            let report = run(format, packets.to_vec(), options);
            let combat = report.combat();
            [0, 1].map(|i| combat.turret_of(&list(&report)[i]))
        };
        let [first, second] = of(&packets[..5]);
        assert!(matches!(first, Some(TurretLink::Recorded(s)) if s.value == TurretSlot(2)));
        assert!(matches!(second, Some(TurretLink::SameWeapon(_))));
        // So can one after the end of an incomplete recording.
        let mut cut = vec![(PacketType::ReplayHeaderInfo, Some(0), class_sync())];
        cut.extend(packets[..5].iter().cloned());
        cut.push(next(1));
        let part = part(format, 0, SERVER_PLAYER_NO, cut);
        let recording = Recording::open([&part[..]], Limits::default()).unwrap();
        let report = reconstruct(&recording, options()).unwrap();
        let link = report.combat().turret_of(&list(&report)[1]);
        assert!(matches!(link, Some(TurretLink::Incomplete(_))));
        // The camera of the second one disagrees, but is omitted.
        let [first, second] = of(&packets);
        assert!(matches!(first, Some(TurretLink::Recorded(s)) if s.value == TurretSlot(2)));
        assert!(matches!(second, Some(TurretLink::Incomplete(_))));
    }
}

#[test]
fn no_turret_state_is_the_latest_after_the_end_of_the_lists() {
    for format in FORMATS {
        let mut packets = vehicles(); // 1, 2
        packets.extend([
            turrets(format, 100, 1),             // 3
            missile(150, SHOT, true, A, 0.15),   // 4
            turrets(format, 200, 2),             // 5, omitted
            missile(250, OTHER, false, A, 0.25), // 6
        ]);
        let options = Options {
            max_weapon_observations: 1,
            ..options()
        };
        let report = run(format, packets, options);
        let combat = report.combat();
        let states = list(&report).iter();
        let states: Vec<_> = states
            .map(|p| combat.turrets_before_launch(p).map(|(s, _)| s.time_ms()))
            .collect();
        assert_eq!(states, [Some(Some(100)), None]);
        let weapons = report.weapons.as_ref().unwrap();
        assert_eq!(weapons.ended.map(|at| at.stream_packet_index), Some(5));
        let a = &weapons.vehicles[0];
        assert!(a.at(Moment::Packet(4)).is_some() && a.at(Moment::Packet(5)).is_none());
        assert!(a.at(Moment::Time(199)).is_some() && a.at(Moment::Time(200)).is_none());
    }
}

#[test]
fn hits_that_an_omitted_record_could_explain_are_marked() {
    for format in FORMATS {
        let hit = |time: u32, id: EntityId| {
            let seconds = time as f32 / 1000.0;
            mpi(time, hit_with(B, 7, 7, seconds, (id.0, 9), &[Hp::Zero]))
        };
        let mut packets = vehicles();
        packets.extend([
            missile(1000, SHOT, true, A, 1.0),
            hit(1050, EntityId(77)),
            missile(1100, OTHER, false, A, 1.1),
            hit(1200, SHOT),
            hit(1300, OTHER),
            ecs(1400, destroy(SHOT)),
        ]);
        let of = |projectiles| {
            let options = Options {
                max_projectile_samples: projectiles,
                ..options()
            };
            let report = run(format, packets.clone(), options);
            let combat = report.combat();
            let entries = combat.entries().iter();
            let hits = entries.filter(
                |e| matches!(e.kind, CombatKind::Gameplay(e) if matches!(e.kind, GameplayKind::Hit(_))),
            );
            hits.map(|e| (e.projectile.is_some(), e.incomplete))
                .collect::<Vec<_>>()
        };
        assert_eq!(of(9), [(false, false), (true, false), (true, false)]);
        assert_eq!(of(1), [(false, false), (true, false), (false, true)]);

        // The timeline can end before a hit as well.
        for (events, incomplete) in [(1000, false), (3, true)] {
            let options = Options {
                max_timeline_events: events,
                ..options()
            };
            let report = run(format, packets.clone(), options);
            let combat = report.combat();
            assert_eq!(combat.hits_incomplete(&list(&report)[0]), incomplete);
        }
    }
}

#[test]
fn firing_that_was_not_requested_is_not_missing() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, true, A, 1.5 + STEP),
        ]);
        let of = |firings| {
            let options = Options {
                weapon_records: WeaponRecords {
                    firings,
                    ..WeaponRecords::default()
                },
                ..options()
            };
            let report = run(format, packets.clone(), options);
            let combat = report.combat();
            let launch = combat
                .launch_of(&list(&report)[0])
                .map(|launch| launch != Launch::Missing);
            (launch, combat.players().unwrap().sources.weapons)
        };
        assert_eq!(of(true), (Some(true), Source::Whole));
        assert_eq!(of(false), (None, Source::NotRequested));
    }
}

#[test]
fn the_options_do_not_affect_each_other() {
    for format in FORMATS {
        let mut packets = vehicles();
        packets.extend([
            turrets(format, 100, 1),
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, true, A, 1.5 + STEP),
            sample(1560, SHOT, 75),
            mpi(1600, hit_with(B, 7, 7, 1.6, (SHOT.0, 9), &[Hp::Zero])),
            mpi(1600, hit_camera(B, 7, (SHOT, 8), 0)),
            mpi(1700, status(B, 2)),
        ]);
        let of = |weapons, projectiles| {
            let options = Options {
                max_weapon_observations: weapons,
                max_projectile_samples: projectiles,
                ..options()
            };
            run(format, packets.clone(), options)
        };
        let [both, weapons, projectiles, none] =
            [(1000, 1000), (1000, 0), (0, 1000), (0, 0)].map(|(w, p)| of(w, p));
        assert_eq!(both.weapons, weapons.weapons);
        assert_eq!(both.projectiles, projectiles.projectiles);
        for mut report in [both, weapons, projectiles] {
            (report.weapons, report.projectiles) = (None, None);
            report.retained = none.retained;
            assert_eq!(format!("{report:?}"), format!("{none:?}"));
        }
    }
}
