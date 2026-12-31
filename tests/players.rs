//! Assignment of records to players.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::Recording;
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::mission::{MissionGap, Team};
use wrpl_reconstruct::players::{
    AssignmentGap, Basis, HistoryGap, HitProjectile, Player, PlayerEvent, PlayerId, Players,
    Source, VehicleGap,
};
use wrpl_reconstruct::stats::Stat;
use wrpl_reconstruct::weapons::ViewGap;
use wrpl_reconstruct::{
    CutoffStatus, Moment, Options, PlayerSlot, Report, StateScope, UnitState, reconstruct,
    reconstruct_from_seek,
};

mod support;
use support::*;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];
const A: EntityId = EntityId(20 << 10);
const B: EntityId = EntityId(21 << 10);
const C: EntityId = EntityId(22 << 10);
const SHOT: EntityId = EntityId(30 << 10);
const STEP: f32 = 1.0 / 48.0;
const PLACE: [f32; 3] = [1.0, 2.0, 3.0];

fn options() -> Options {
    Options {
        max_timeline_events: 1000,
        max_weapon_observations: 1000,
        max_projectile_samples: 1000,
        ..Options::default()
    }
}

fn run_parts(parts: &[Vec<u8>], options: Options) -> Report {
    let parts = parts.iter().map(|p| &p[..]);
    let recording = Recording::open(parts, Limits::default()).unwrap();
    reconstruct(&recording, options).unwrap()
}

fn run(format: u32, packets: Vec<Packet>, options: Options) -> Report {
    let mut all = vec![(PacketType::ReplayHeaderInfo, Some(0), class_sync())];
    all.extend(packets);
    all.push(end(9000));
    run_parts(&[part(format, 0, SERVER_PLAYER_NO, all)], options)
}

fn ecs(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Ecs, Some(time), data)
}
fn mpi(time: u32, data: Vec<u8>) -> Packet {
    (PacketType::Mpi, Some(time), data)
}
fn missile(time: u32, id: EntityId, owner: EntityId, seconds: f32) -> Packet {
    let descriptor = rocket(owner, 19, true, PLACE, seconds);
    ecs(time, create_projectile(id, true, &descriptor))
}
fn vars(time: u32, slot: u16, change: impl FnOnce(&mut PlayerVars)) -> Packet {
    let mut vars = PlayerVars::new(slot);
    change(&mut vars);
    mpi(time, players(&[vars]))
}
fn refer(time: u32, slot: u16, vehicle: EntityId) -> Packet {
    vars(time, slot, |v| v.owned = Some(vehicle))
}
fn shot(time: u32, vehicle: EntityId) -> Packet {
    let fields = byte_fields(vehicle, id::UNIT_SINGLE_SHOT, &[4, 0, 0]);
    mpi(time, fields)
}
fn first(slot: u16) -> PlayerId {
    PlayerId {
        slot: PlayerSlot(slot),
        occupancy: 0,
    }
}
fn later(slot: u16, occupancy: u32) -> PlayerId {
    PlayerId {
        occupancy,
        ..first(slot)
    }
}

/// Packet and short name of each entry, and the ID of the vehicle it concerns.
fn told(player: &Player<'_>) -> Vec<(u64, &'static str, Option<EntityId>)> {
    let name = |event: &PlayerEvent<'_>| match event {
        PlayerEvent::Identified { .. } => "identified",
        PlayerEvent::BotFlag { .. } => "bot flag",
        PlayerEvent::VehicleEstablished { .. } => "established",
        PlayerEvent::VehicleCleared => "cleared",
        PlayerEvent::VehicleUnresolved { .. } => "unresolved",
        PlayerEvent::ReferenceBound { .. } => "bound",
        PlayerEvent::Respawned(_) => "respawned",
        PlayerEvent::VehicleCreated => "created",
        PlayerEvent::VehicleState(_) => "state",
        PlayerEvent::VehicleDied(_) => "died",
        PlayerEvent::VehicleRevived(_) => "revived",
        PlayerEvent::VehicleRemoved(_) => "removed",
        PlayerEvent::DeathNotice => "death notice",
        PlayerEvent::Fired(_) => "fired",
        PlayerEvent::ProjectileLaunched(_) => "launched",
        PlayerEvent::ProjectileExploded(..) => "exploded",
        PlayerEvent::ProjectileRemoved(_) => "projectile removed",
        PlayerEvent::HitDealt(..) => "hit dealt",
        PlayerEvent::HitReceived(_) => "hit received",
        PlayerEvent::PartKilled { .. } => "part killed",
        PlayerEvent::KillCredited(_) => "kill credited",
        PlayerEvent::KillWithoutCredit(_) => "kill without credit",
        PlayerEvent::VehicleKilled(_) => "vehicle killed",
        PlayerEvent::Awarded(_) => "award",
        PlayerEvent::Statistic { .. } => "statistic",
        _ => "other",
    };
    let entries = player.history.iter();
    entries
        .map(|e| {
            let packet = e.source.at.stream_packet_index;
            (packet, name(&e.event), e.vehicle.map(|v| v.entity))
        })
        .collect()
}
fn of<'p, 'a>(players: &'p Players<'a>, id: PlayerId) -> &'p Player<'a> {
    players.get(id).unwrap()
}

#[test]
fn a_life_from_the_first_vehicle_to_the_next() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(B, true, 8, 4, 3)),                   // 1
            ecs(10, create(A, false, 7, 3, 3)),                  // 2
            refer(20, 3, A),                                     // 3
            mpi(30, respawn(A)),                                 // 4
            mpi(30, status(A, 0)),                               // 5
            shot(100, A),                                        // 6
            ecs(1500, launch_shell(A, 19, 0, 1.5)),              // 7
            missile(1520, SHOT, A, 1.5 + STEP),                  // 8
            ecs(1600, explosion(A, SHOT, PLACE)),                // 9
            mpi(1600, hit_with(B, 7, 7, 1.6, (SHOT.0, 9), &[])), // 10
            mpi(1600, hit_with(A, 8, 8, 1.6, (77, 5), &[])),     // 11
            mpi(1700, kill_by(3, 8, 7)),                         // 12
            mpi(1800, kill_by(4, 7, 8)),                         // 13
            mpi(1800, status(A, 2)),                             // 14
            ecs(1900, create(C, false, 9, 3, 3)),                // 15
            refer(1910, 3, C),                                   // 16
            ecs(1950, destroy(SHOT)),                            // 17
            ecs(2000, destroy(A)),                               // 18
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert!(players.sources.are_whole());
        let player = of(&players, first(3));
        let (a, c, slot) = (Some(A), Some(C), None);
        assert_eq!(
            told(player),
            [
                (2, "created", a),
                (3, "established", a),
                (4, "respawned", a),
                (5, "state", a),
                (6, "fired", a),
                (7, "fired", a),
                (8, "launched", a),
                (9, "exploded", a),
                (10, "hit dealt", a),
                (11, "hit received", a),
                (12, "kill credited", a),
                (13, "vehicle killed", a),
                (14, "state", a),
                (14, "died", a),
                (15, "created", c),
                (16, "established", c),
                // The missile and the wreck of the vehicle before.
                (17, "projectile removed", a),
                (18, "removed", a),
            ]
        );
        assert!(player.history.iter().all(|e| e.source.time_ms().is_some()));
        let entry = |packet| {
            let mut found = player.history.iter();
            found.find(|e| e.source.at.stream_packet_index == packet)
        };
        // The launch message and the hit name the projectile, the kill does not.
        for (packet, linked) in [(7, true), (10, true), (11, false), (12, false)] {
            assert_eq!(entry(packet).unwrap().source.projectile.is_some(), linked);
        }
        let removed = entry(17).unwrap();
        assert_eq!(removed.current.unwrap().entity, C);
        assert_eq!(entry(14).unwrap().event.basis(), Basis::State);
        assert_eq!(entry(8).unwrap().event.basis(), Basis::Action);

        let vehicles: Vec<_> = player
            .vehicles
            .iter()
            .map(|v| (v.episode.entity, v.until.map(|at| at.stream_packet_index)))
            .collect();
        assert_eq!(vehicles, [(A, Some(16)), (C, None)]);
        let at = |packet| {
            let vehicle = player.vehicle_at(Moment::Packet(packet)).unwrap();
            vehicle.map(|v| v.episode.entity)
        };
        assert_eq!([2, 3, 15, 16, 18].map(at), [slot, a, a, c, c]);
        let of_a = player.vehicle_history(player.vehicles[0].episode);
        assert_eq!(of_a.count(), 16);

        // The other player's side of the same records.
        let b = told(of(&players, first(4)));
        let b: Vec<_> = b.iter().map(|&(packet, name, _)| (packet, name)).collect();
        assert_eq!(
            b,
            [
                (1, "created"),
                (10, "hit received"),
                (11, "hit dealt"),
                (12, "vehicle killed"),
                (13, "kill credited"),
            ]
        );
    }
}

#[test]
fn a_reused_slot_gives_another_player() {
    for format in FORMATS {
        let account = |time, account, vehicle| {
            vars(time, 3, move |v| {
                v.account = Some(account);
                v.owned = vehicle;
                v.kills_deaths = Some((account as i16, 0));
            })
        };
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),     // 1
            account(20, 1, Some(A)),               // 2
            ecs(30, create(B, false, 8, 3, 3)),    // 3
            account(40, 2, None),                  // 4
            shot(50, A),                           // 5, still of the first account
            mpi(60, kill_by(3, 8, 7)),             // 6
            refer(70, 3, B),                       // 7
            shot(80, B),                           // 8
            shot(90, A),                           // 9
            account(100, 1, None),                 // 10, the first account again
            mpi(110, award(3, b"award", 0, 0, 0)), // 11
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let ids: Vec<_> = players
            .of_slot(PlayerSlot(3))
            .iter()
            .map(|p| p.id)
            .collect();
        assert_eq!(ids, [first(3), later(3, 1), later(3, 2)]);
        let [one, two, again] = ids[..].try_into().unwrap();
        let [one, two, again] = [one, two, again].map(|id: PlayerId| of(&players, id));
        let accounts = [one, two, again].map(|p| p.record.unwrap().account_id);
        assert_eq!(accounts, [Some(1), Some(2), Some(1)]);
        assert_eq!(
            told(one),
            [
                (1, "created", Some(A)),
                (2, "identified", None),
                (2, "established", Some(A)),
                (3, "created", Some(B)),
                (5, "fired", Some(A)),
                // B belonged to this account until the next one referred to it.
                (6, "kill without credit", Some(A)),
                (6, "vehicle killed", Some(B)),
                (9, "fired", Some(A)),
            ]
        );
        assert_eq!(one.history[4].current, Err(VehicleGap::Replaced));
        assert_eq!(
            told(two),
            [
                (4, "identified", None),
                (6, "kill credited", None),
                (7, "established", Some(B)),
                (8, "fired", Some(B)),
            ]
        );
        assert_eq!(told(again), [(10, "identified", None), (11, "award", None)]);
        // Statistics are never compared across accounts.
        let kills = |p: &Player<'_>| p.statistic(Stat::Kills)[0].value;
        assert_eq!([kills(one), kills(two), kills(again)], [1, 2, 1]);
        let at = |packet| {
            let holder = players.at(PlayerSlot(3), Moment::Packet(packet));
            holder.map(|p| p.id)
        };
        // The first packet names nobody.
        assert_eq!(at(0), Err(HistoryGap::NotObserved));
        assert_eq!(
            [1, 3, 4, 9, 10].map(at),
            [one, one, two, two, again].map(|p| Ok(p.id))
        );
    }
}

#[test]
fn a_reference_of_the_previous_account_establishes_nothing() {
    for format in FORMATS {
        let packets = vec![
            vars(10, 3, |v| (v.account, v.owned) = (Some(1), Some(A))), // 1, not created yet
            vars(20, 3, |v| v.account = Some(2)),                       // 2
            ecs(30, create(A, true, 7, 3, 3)),                          // 3
            shot(40, A),                                                // 4
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert_eq!(
            told(of(&players, first(3))),
            [
                (1, "identified", None),
                (1, "unresolved", None),
                (3, "created", Some(A)),
                (4, "fired", Some(A)),
            ]
        );
        let second = of(&players, later(3, 1));
        assert_eq!(told(second), [(2, "identified", None)]);
        assert!(second.vehicles.is_empty());
        assert_eq!(players.unassigned[&AssignmentGap::PreviousAccount], 1);
    }
}

#[test]
fn an_open_reference_stays_with_its_account_and_slot() {
    for format in FORMATS {
        // Two more accounts take the slot before the vehicle is created.
        let packets = vec![
            vars(10, 3, |v| (v.account, v.owned) = (Some(1), Some(A))), // 1
            vars(20, 3, |v| v.account = Some(2)),                       // 2
            vars(25, 3, |v| v.account = Some(3)),                       // 3
            ecs(30, create(A, true, 7, 3, 3)),                          // 4
            shot(40, A),                                                // 5
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let of_first = told(of(&players, first(3)));
        let expected = [(4, "created", Some(A)), (5, "fired", Some(A))];
        assert_eq!(of_first[2..], expected);
        for (occupancy, packet) in [(1, 2), (2, 3)] {
            let player = of(&players, later(3, occupancy));
            assert_eq!(told(player), [(packet, "identified", None)]);
        }

        // The vehicle belongs to another slot than the reference.
        let packets = vec![
            vars(10, 5, |v| (v.account, v.owned) = (Some(1), Some(A))), // 1
            vars(20, 5, |v| v.account = Some(2)),                       // 2
            ecs(30, create(A, true, 7, 3, 3)),                          // 3
            shot(40, A),                                                // 4
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert_eq!(
            told(of(&players, first(3))),
            [(3, "created", Some(A)), (4, "fired", Some(A))]
        );
        assert_eq!(told(of(&players, first(5))).len(), 2);
    }
}

#[test]
fn owner_claims_change_hands_only_between_slots() {
    for format in FORMATS {
        let owner = |time, slot: i32| {
            let storage = fields(&[(13, &slot.to_le_bytes(), 32)]);
            ecs(time, update_storage(A, storage))
        };
        let current = |time, flag: u8| ecs(time, update_storage(A, fields(&[(14, &[flag], 1)])));
        let packets = vec![
            ecs(10, create(A, true, 7, -1, 3)), // 1
            missile(20, SHOT, A, 0.02),         // 2, nobody's
            owner(30, 3),                       // 3
            current(40, 0),                     // 4, no change of the owner
            current(50, 0x80),                  // 5
            ecs(60, explosion(A, SHOT, PLACE)), // 6
            owner(70, 4),                       // 7
            ecs(80, destroy(SHOT)),             // 8
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let events = |slot| {
            let history = of(&players, first(slot)).history.iter();
            let events = history.map(|e| {
                let name = match e.event {
                    PlayerEvent::OwnerGained => "gained",
                    PlayerEvent::OwnerLost => "lost",
                    _ => "other",
                };
                (e.source.at.stream_packet_index, name)
            });
            events.collect::<Vec<_>>()
        };
        assert_eq!(events(3), [(3, "gained"), (7, "lost")]);
        assert_eq!(events(4), [(7, "gained")]);
        // The creation, and the launch, explosion and removal of the projectile.
        assert_eq!(players.unassigned[&AssignmentGap::NoOwner], 4);
    }
}

#[test]
fn a_hit_belongs_to_the_vehicle_that_launched() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),    // 1
            refer(20, 3, A),                      // 2
            ecs(30, create(B, false, 8, 4, 3)),   // 3
            missile(1000, SHOT, A, 1.0),          // 4
            ecs(1100, create(C, false, 9, 3, 3)), // 5
            refer(1110, 3, C),                    // 6
            // The offender is the vehicle that the player has now.
            mpi(1500, hit_with(B, 9, 7, 1.5, (SHOT.0, 9), &[])), // 7
            mpi(1600, hit_with(B, 9, 7, 1.6, (77, 9), &[])),     // 8, by the firing source
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let hits = &told(player)[5..];
        assert_eq!(hits, [(7, "hit dealt", Some(A)), (8, "hit dealt", Some(A))]);
        assert_eq!(player.history[5].current.unwrap().entity, C);
    }
}

#[test]
fn a_reused_vehicle_id_belongs_to_its_new_owner() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),  // 1
            refer(20, 3, A),                    // 2
            missile(30, SHOT, A, 0.03),         // 3
            ecs(40, destroy(A)),                // 4
            shot(45, A),                        // 5, names no live vehicle
            ecs(50, create(A, false, 7, 4, 3)), // 6
            shot(60, A),                        // 7
            ecs(70, explosion(A, SHOT, PLACE)), // 8
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let old = of(&players, first(3));
        assert_eq!(
            told(old),
            [
                (1, "created", Some(A)),
                (2, "established", Some(A)),
                (3, "launched", Some(A)),
                (4, "removed", Some(A)),
                // The projectile stays with the player who owned its launcher.
                (8, "exploded", Some(A)),
            ]
        );
        assert_eq!(old.history[3].current, Err(VehicleGap::Removed));
        assert_eq!(old.vehicle_at(Moment::Packet(8)), Ok(None));
        let new = of(&players, first(4));
        assert_eq!(told(new), [(6, "created", Some(A)), (7, "fired", Some(A))]);
        assert_ne!(old.history[0].vehicle, new.history[0].vehicle);
        assert_eq!(new.history[1].current, Err(VehicleGap::NoReference));
    }
}

#[test]
fn missing_context_is_named() {
    for format in FORMATS {
        let packets = vec![
            mpi(5, respawn(A)),                                 // 1, before the creation
            refer(6, 3, A),                                     // 2
            ecs(10, create(A, true, 7, 3, 3)),                  // 3
            ecs(10, create(B, false, 8, -1, 3)),                // 4, no owner
            refer(20, 3, B),                                    // 5
            shot(30, B),                                        // 6
            refer(40, 3, EntityId(0)),                          // 7
            mpi(50, kill_by(-1, 8, 0xFFFF)),                    // 8
            mpi(60, kill_by(3, 40, 7)),                         // 9, an unbound victim
            (PacketType::Chat, Some(70), chat(b"p", b"hello")), // 10
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        assert_eq!(
            told(player),
            [
                (2, "unresolved", None),
                (3, "bound", None),
                (3, "established", Some(A)),
                (5, "unresolved", None),
                (7, "cleared", None),
                (9, "kill credited", Some(A)),
            ]
        );
        let current: Vec<_> = player.history.iter().map(|e| e.current.err()).collect();
        assert_eq!(
            current,
            [
                Some(VehicleGap::NotLive),
                Some(VehicleGap::OwnerNotConfirmed),
                None,
                Some(VehicleGap::OwnerNotConfirmed),
                Some(VehicleGap::Cleared),
                Some(VehicleGap::Cleared),
            ]
        );
        let missing = |gap| players.unassigned.get(&gap).copied();
        // The respawn and the victim of the second kill.
        assert_eq!(missing(AssignmentGap::VehicleUnknown), Some(2));
        // The creation and the shot of B, and the victim of the first kill.
        assert_eq!(missing(AssignmentGap::NoOwner), Some(3));
        assert_eq!(missing(AssignmentGap::NotNamed), Some(1));
        assert_eq!(missing(AssignmentGap::NameOnly), Some(1));
        assert_eq!(player.statistic(Stat::Kills), []);
        assert_eq!(
            player.statistic_at(Stat::Kills, Moment::Packet(9)),
            Err(HistoryGap::NotObserved)
        );
    }
}

#[test]
fn statistics_keep_the_packets_of_their_observations() {
    for format in FORMATS {
        let counters =
            |time, kills, deaths| vars(time, 3, move |v| v.kills_deaths = Some((kills, deaths)));
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)), // 1
            refer(20, 3, A),                   // 2
            counters(30, 0, 0),                // 3
            counters(40, 0, 0),                // 4, unchanged
            mpi(50, kill_by(3, 40, 7)),        // 5
            ecs(60, destroy(A)),               // 6
            // Two changes in one step, after the vehicle is gone.
            counters(900, 2, 1), // 7
            counters(950, 2, 1), // 8
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let kills = player.statistic(Stat::Kills).iter();
        let kills: Vec<_> = kills
            .map(|v| (v.at.stream_packet_index, v.time_ms(), v.value))
            .collect();
        assert_eq!(kills, [(3, Some(30), 0), (7, Some(900), 2)]);
        let at = |packet| {
            player
                .statistic_at(Stat::Kills, Moment::Packet(packet))
                .map(|v| v.value)
        };
        assert_eq!(at(2), Err(HistoryGap::NotObserved));
        // The kill message changes no counter.
        assert_eq!([3, 5, 6, 7, 8].map(at), [Ok(0), Ok(0), Ok(0), Ok(2), Ok(2)]);
        let changed = player.history.last().unwrap();
        assert!(matches!(changed.event, PlayerEvent::Statistic { .. }));
        assert_eq!(changed.current, Err(VehicleGap::Removed));
        let observed = player.record.unwrap().observed[&Stat::Kills];
        assert_eq!(observed.first.at.stream_packet_index, 3);
        assert_eq!(observed.latest.stream_packet_index, 8);
    }
}

#[test]
fn equal_and_missing_clocks_keep_the_packet_order() {
    for format in FORMATS {
        // Packets before the first clock of a part have none.
        let untimed = |packet: Packet| (packet.0, None, packet.2);
        let first_part = vec![
            (PacketType::ReplayHeaderInfo, None, class_sync()), // 0
            untimed(ecs(0, create(A, true, 7, 3, 3))),          // 1
            untimed(refer(0, 3, A)),                            // 2
            shot(500, A),                                       // 3
            shot(500, A),                                       // 4
            mpi(500, unit_dead(A)),                             // 5
            mpi(500, unit_dead(A)),                             // 6, a copy
            end(500),
        ];
        let part = part(format, 0, SERVER_PLAYER_NO, first_part);
        let report = run_parts(&[part], options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let entries = player.history.iter();
        let entries: Vec<_> = entries
            .map(|e| (e.source.at.stream_packet_index, e.time_ms(), e.repeat_of()))
            .collect();
        assert_eq!(
            entries,
            [
                (1, None, None),
                (2, None, None),
                (3, Some(500), None),
                (4, Some(500), None),
                (5, Some(500), None),
                (6, Some(500), Some(5)),
            ]
        );
    }
}

#[test]
fn limits_end_the_histories_and_say_so() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),              // 1
            refer(20, 3, A),                                // 2
            shot(30, A),                                    // 3
            mpi(40, status(A, 0)),                          // 4
            shot(50, A),                                    // 5
            vars(60, 3, |v| v.kills_deaths = Some((0, 0))), // 6
            vars(70, 3, |v| v.kills_deaths = Some((1, 0))), // 7
        ];
        let of_options = |change: fn(&mut Options)| {
            let mut options = options();
            change(&mut options);
            run(format, packets.clone(), options)
        };
        let report = of_options(|o| o.max_timeline_events = 2);
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert!(!players.sources.are_whole());
        assert!(
            matches!(players.sources.timeline, Source::Ended(at) if at.stream_packet_index == 4)
        );
        let player = of(&players, first(3));
        let kinds: Vec<_> = told(player).iter().map(|e| (e.0, e.1)).collect();
        assert_eq!(kinds, [(1, "created"), (2, "established"), (3, "fired")]);
        // The later shot cannot be assigned, as the owner could have changed.
        assert_eq!(players.unassigned[&AssignmentGap::TimelineEnded], 1);
        assert_eq!(
            player
                .vehicle_at(Moment::Packet(3))
                .unwrap()
                .unwrap()
                .episode
                .entity,
            A
        );
        assert_eq!(
            player.vehicle_at(Moment::Packet(4)),
            Err(HistoryGap::TimelineEnded)
        );
        assert_eq!(
            player.statistic_at(Stat::Kills, Moment::Packet(7)),
            Err(HistoryGap::TimelineEnded)
        );

        let report = of_options(|o| o.max_weapon_observations = 1);
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert!(
            matches!(players.sources.weapons, Source::Ended(at) if at.stream_packet_index == 5)
        );
        assert_eq!(players.sources.timeline, Source::Whole);
        assert!(!players.sources.are_whole());

        let report = of_options(|o| o.max_weapon_observations = 0);
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert_eq!(players.sources.weapons, Source::NotRequested);
        assert!(players.sources.are_whole());

        let report = of_options(|o| o.max_timeline_events = 0);
        assert!(report.combat().players().is_none());

        // Accounts that follow after the end are known, but not who acted.
        let accounts = (1..=3).map(|n| vars(10 * n, 3, |v| v.account = Some(n.into())));
        let limited = Options {
            max_timeline_events: 2,
            ..options()
        };
        let report = run(format, accounts.collect(), limited);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let at = |packet| {
            players
                .at(PlayerSlot(3), Moment::Packet(packet))
                .map(|p| p.id)
        };
        assert_eq!([1, 2].map(at), [Ok(first(3)), Ok(later(3, 1))]);
        assert_eq!(at(3), Err(HistoryGap::TimelineEnded));
        let replaced = players.list().iter().map(|p| p.replaced);
        let replaced: Vec<_> = replaced.map(|r| r.map(|r| r.stream_packet_index)).collect();
        assert_eq!(replaced, [Some(2), Some(3), None]);
    }
}

#[test]
fn an_undecoded_packet_leaves_the_sources_incomplete() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),
            ecs(20, vec![wrpl::ecs::kind::CREATION, 0, 0x80]),
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let sources = combat.players().unwrap().sources;
        assert_eq!((sources.undecoded, sources.are_whole()), (1, false));

        // An owner and a unit index with too few bits.
        for field in [13, 0] {
            let packets = vec![
                ecs(10, create(A, true, 7, 3, 3)),
                ecs(20, update_storage(A, fields(&[(field, &[3], 8)]))),
                shot(30, A),
            ];
            let report = run(format, packets, options());
            let combat = report.combat();
            let sources = combat.players().unwrap().sources;
            assert_eq!((sources.undecoded, sources.are_whole()), (1, false));
        }
    }
}

#[test]
fn an_incomplete_recording_marks_the_history_and_the_last_launch() {
    for format in FORMATS {
        let packets = vec![
            (PacketType::ReplayHeaderInfo, Some(0), class_sync()),
            ecs(10, create(A, true, 7, 3, 3)),
            ecs(1500, launch_shell(A, 19, 0, 1.5)),
            missile(1520, SHOT, A, 1.5 + STEP),
            next(1),
        ];
        let report = run_parts(&[part(format, 0, SERVER_PLAYER_NO, packets)], options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert!(!players.sources.reached_end && !players.sources.are_whole());
        let history = &of(&players, first(3)).history;
        let incomplete: Vec<_> = history.iter().map(|e| e.source.incomplete).collect();
        assert_eq!(incomplete, [false, true, false]);
        assert!(matches!(history[1].event, PlayerEvent::Fired(_)));
        assert!(history[1].source.projectile.is_none());
    }
}

#[test]
fn a_missing_part_ends_what_is_known_about_vehicles() {
    // A server and a client.
    for (format, recorder, to) in FORMATS
        .into_iter()
        .flat_map(|format| [(format, SERVER_PLAYER_NO, 3), (format, 3, 2)])
    {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let kills = |time, n| vars(time, 3, |v| v.kills_deaths = Some((n, 0)));
        let first_part = vec![
            head(0),
            ecs(10, create(A, true, 7, 3, 3)), // 1
            refer(20, 3, A),                   // 2
            kills(30, 1),                      // 3
            refer(40, 4, B),                   // 4, not created yet
            next(to),                          // 5
        ];
        let after = vec![
            head(1000),                           // 6
            shot(1010, A),                        // 7
            kills(1020, 2),                       // 8
            refer(1030, 3, A),                    // 9, perhaps another vehicle with this ID
            ecs(1040, create(B, false, 7, 4, 3)), // 10
            shot(1050, B),                        // 11
            refer(1060, 4, B),                    // 12
            end(9000),
        ];
        let parts = [
            part(format, 0, recorder, first_part),
            part(format, to, recorder, after),
        ];
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert!(players.sources.skips_a_part && !players.sources.are_whole());
        assert_eq!(players.unassigned.len(), 0);
        assert_eq!(report.weapons.as_ref().unwrap().unresolved.len(), 1);

        let player = of(&players, first(3));
        assert_eq!(
            told(player),
            [
                (1, "created", Some(A)),
                (2, "established", Some(A)),
                (9, "unresolved", None),
            ]
        );
        // The account at the slot can be another one now.
        let unconfirmed: Vec<_> = player.history.iter().map(|e| e.unconfirmed).collect();
        assert_eq!(unconfirmed, [false, false, true]);
        assert_eq!(player.history[2].current, Err(VehicleGap::NotLive));
        let until = player.vehicles[0].until.unwrap();
        assert_eq!(until.stream_packet_index, 6);
        assert!(player.vehicle_at(Moment::Packet(5)).unwrap().is_some());
        assert!(player.vehicle_at(Moment::Packet(6)).unwrap().is_none());

        // The earlier reference to B is not bound to a creation after the gap.
        let player = of(&players, first(4));
        assert_eq!(
            told(player),
            [
                (4, "unresolved", None),
                (10, "created", Some(B)),
                (11, "fired", Some(B)),
                (12, "established", Some(B)),
            ]
        );
        assert_eq!(player.history[1].current, Err(VehicleGap::MissingPart));
    }
}

#[test]
fn an_account_is_confirmed_when_it_is_recorded_again() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let named = |time, account| vars(time, 3, |v| v.account = Some(account));
        let given = |time| mpi(time, award(3, b"x", 1, 0, 0));
        for (account, players_at_slot) in [(1001, 1), (1002, 2)] {
            let first_part = vec![head(0), named(10, 1001), given(20), next(3)];
            let after = vec![
                head(1000),
                given(1010),
                named(1020, account),
                given(1030),
                end(9000),
            ];
            let parts = [
                part(format, 0, SERVER_PLAYER_NO, first_part),
                part(format, 3, SERVER_PLAYER_NO, after),
            ];
            let report = run_parts(&parts, options());
            let combat = report.combat();
            let players = combat.players().unwrap();
            let awards: Vec<_> = players
                .of_slot(PlayerSlot(3))
                .iter()
                .flat_map(|p| &p.history)
                .filter(|e| matches!(e.event, PlayerEvent::Awarded(_)))
                .map(|e| (e.time_ms().unwrap(), e.unconfirmed))
                .collect();
            assert_eq!(players.of_slot(PlayerSlot(3)).len(), players_at_slot);
            assert_eq!(awards, [(20, false), (1010, true), (1030, false)]);
        }
    }
}

#[test]
fn a_team_recorded_before_its_account_belongs_to_nobody() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let named = |time, account| vars(time, 3, |v| v.account = Some(account));
        let team = |time, team| vars(time, 3, |v| v.team = Some(team));
        let first_part = vec![head(0), named(10, 1001), team(10, 1), next(3)];
        let after = |last| {
            let mut after = vec![head(1000), team(1010, 2), named(1020, 1002)];
            after.extend(last);
            after.push(end(9000));
            after
        };
        for (last, known) in [(None, None), (Some(team(1030, 2)), Some(2))] {
            let parts = [
                part(format, 0, SERVER_PLAYER_NO, first_part.clone()),
                part(format, 3, SERVER_PLAYER_NO, after(last)),
            ];
            let report = run_parts(&parts, options());
            let combat = report.combat();
            let players = combat.players().unwrap();
            let slot = players.of_slot(PlayerSlot(3)).iter();
            let teams: Vec<_> = slot.map(|p| p.record.unwrap().team).collect();
            assert_eq!(teams, [Some(1), known]);
        }
    }
}

/// Public flags of a slot without another variable. 0xF is no bot, as only bit 7 tells.
fn flags(time: u32, slot: u16, is_bot: bool) -> Packet {
    let flags = if is_bot { 1 << 7 } else { 0xF };
    vars(time, slot, |v| v.flags = Some(flags))
}

fn named(time: u32, slot: u16, account: i64, is_bot: Option<bool>) -> Packet {
    vars(time, slot, |v| {
        v.account = Some(account);
        v.flags = is_bot.map(|is_bot| u32::from(is_bot) << 7);
    })
}

/// The recorded flag of the slot's holder at a time.
fn bot_at(players: &Players<'_>, slot: u16, time: u32) -> Result<bool, HistoryGap> {
    let at = Moment::Time(time);
    let holder = players.at(PlayerSlot(slot), at)?;
    holder.bot_flag_at(at).map(|flag| flag.value)
}

#[test]
fn a_bot_flag_belongs_to_the_account_and_a_missing_one_is_not_false() {
    for format in FORMATS {
        let packets = vec![
            named(100, 3, 1001, Some(true)),
            named(100, 4, 1002, None),
            flags(200, 3, true),
            flags(300, 3, false),
            named(400, 3, -5, Some(true)),
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let known = [99, 100, 299, 300, 399, 400].map(|time| bot_at(&players, 3, time));
        assert_eq!(
            known,
            [
                Err(HistoryGap::NotObserved),
                Ok(true),
                Ok(true),
                Ok(false),
                Ok(false),
                Ok(true)
            ]
        );
        assert_eq!(bot_at(&players, 4, 500), Err(HistoryGap::NotObserved));
        assert!(of(&players, first(4)).bot_flag().is_empty());
        // The unchanged flag at 200 ms is no entry, and the next account starts anew.
        let person = of(&players, first(3));
        let times: Vec<_> = person.bot_flag().iter().map(|f| f.time_ms()).collect();
        assert_eq!(times, [Some(100), Some(300)]);
        // Nothing is known of an account that has left the slot.
        let left = [399, 400].map(|time| person.bot_flag_at(Moment::Time(time)));
        let left = left.map(|flag| flag.map(|flag| flag.value));
        assert_eq!(left, [Ok(false), Err(HistoryGap::Replaced)]);
        let flags = person.history.iter();
        let flags = flags.filter(|e| matches!(e.event, PlayerEvent::BotFlag { .. }));
        assert!(flags.clone().all(|e| e.event.basis() == Basis::State));
        assert_eq!(flags.count(), 2);
        assert_eq!(of(&players, later(3, 1)).bot_flag().len(), 1);
    }
}

#[test]
fn a_view_belongs_to_the_player_who_had_the_vehicle() {
    for format in FORMATS {
        let aim = |time, vehicle, x| mpi(time, view(vehicle, [x, 0.0, 0.0]));
        let packets = vec![
            named(5, 3, 1001, None),
            ecs(10, create(A, true, 7, 3, 3)),
            refer(20, 3, A),
            aim(100, A, 1.0),
            // Another vehicle, while the first still sends a view.
            ecs(200, create(B, false, 8, 3, 3)),
            refer(210, 3, B),
            aim(220, A, 2.0),
            aim(230, B, 3.0),
            // Another account takes the slot and the vehicle.
            named(300, 3, 1002, None),
            refer(310, 3, B),
            aim(320, B, 4.0),
            refer(400, 3, EntityId(0)),
        ];
        let report = run(format, packets.clone(), options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let of = |id, time| {
            let view = of(&players, id).view_at(Moment::Time(time))?;
            Ok(view.value.aim[0])
        };
        let person = [15, 50, 100, 215, 230, 305].map(|time| of(first(3), time));
        let none = Err(ViewGap::NotObserved);
        assert_eq!(
            person,
            [
                Err(ViewGap::NoVehicle),
                none,
                Ok(1.0),
                none,
                Ok(3.0),
                Err(ViewGap::NoVehicle)
            ]
        );
        // The view at 230 ms is the one of the account before.
        let next = [305, 310, 320, 400].map(|time| of(later(3, 1), time));
        let no_vehicle = Err(ViewGap::NoVehicle);
        assert_eq!(next, [no_vehicle, none, Ok(4.0), no_vehicle]);

        // The timeline ends at the first reference. Then nobody is known to have it.
        let options = Options {
            max_timeline_events: 2,
            ..options()
        };
        let report = run(format, packets, options);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let view = players.list()[0].view_at(Moment::Time(100));
        assert_eq!(view, Err(ViewGap::Ended));
    }
}

#[test]
fn a_bot_flag_does_not_outlast_a_missing_part() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let parts = [
            vec![head(0), named(10, 3, 1001, Some(true)), next(3)],
            vec![
                head(1000),
                flags(1010, 3, true), // the account is not known
                named(1020, 3, 1001, Some(true)),
                end(9000),
            ],
        ];
        let parts = [0, 3].into_iter().zip(parts);
        let parts: Vec<_> = parts
            .map(|(number, packets)| part(format, number, SERVER_PLAYER_NO, packets))
            .collect();
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let known = [10, 500, 1010, 1020].map(|time| bot_at(&players, 3, time));
        let missing = Err(HistoryGap::MissingPart);
        assert_eq!(known, [Ok(true), missing, missing, Ok(true)]);
        // The one between is only in the history.
        let player = of(&players, first(3));
        assert_eq!(player.bot_flag().len(), 2);
        let entries = player.history.iter();
        let entries = entries.filter(|e| matches!(e.event, PlayerEvent::BotFlag { .. }));
        let unconfirmed: Vec<_> = entries.map(|e| e.unconfirmed).collect();
        assert_eq!(unconfirmed, [false, true, false]);
    }
}

#[test]
fn a_bot_flag_before_a_missing_part_is_not_of_an_account_after_it() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let parts = [
            part(
                format,
                0,
                SERVER_PLAYER_NO,
                vec![head(0), flags(10, 3, true), next(3)],
            ),
            part(
                format,
                3,
                SERVER_PLAYER_NO,
                vec![head(1000), named(1010, 3, 1001, Some(false)), end(9000)],
            ),
        ];
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert_eq!(bot_at(&players, 3, 10), Ok(true));
        assert_eq!(of(&players, first(3)).record.unwrap().account_id, None);
        assert_eq!(bot_at(&players, 3, 1010), Ok(false));
        assert_eq!(of(&players, later(3, 1)).bot_flag().len(), 1);
    }
}

#[test]
fn a_bot_flag_is_open_where_the_clock_or_a_limit_leaves_it_open() {
    for format in FORMATS {
        // Back from 300 to 200 ms.
        let packets = vec![
            named(100, 3, 1001, Some(true)),
            flags(300, 3, false),
            flags(200, 3, true),
        ];
        let report = run(format, packets.clone(), options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let known = [150, 200, 299, 300].map(|time| bot_at(&players, 3, time));
        let open = Err(HistoryGap::Untimed);
        assert_eq!(known, [Ok(true), open, open, Ok(true)]);
        let player = of(&players, first(3));
        let by_packet = [1, 2, 3].map(|packet| player.bot_flag_at(Moment::Packet(packet)));
        let by_packet = by_packet.map(|flag| flag.unwrap().value);
        assert_eq!(by_packet, [true, false, true]);

        // The name and the first flag fit, the second flag ends the timeline.
        let options = Options {
            max_timeline_events: 2,
            ..options()
        };
        let report = run(format, packets[..2].to_vec(), options);
        let combat = report.combat();
        let players = combat.players().unwrap();
        assert_eq!(bot_at(&players, 3, 299), Ok(true));
        assert_eq!(bot_at(&players, 3, 300), Err(HistoryGap::TimelineEnded));
    }
}

#[test]
fn a_seek_entry_knows_bot_flags_only_from_its_snapshot_on() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    for format in FORMATS {
        let parts = [
            (0, vec![head(0), named(10, 3, 1001, Some(false)), next(1)]),
            (1, vec![head(1000), next(3)]),
            (2, vec![named(2000, 3, 1001, Some(true)), next(3)]),
            (3, vec![head(3000), flags(3010, 3, false), end(9000)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let parts = parts.iter().map(|p| &p[..]);
        let recording = Recording::open(parts, Limits::default()).unwrap();
        let report = reconstruct_from_seek(&recording, 2, options()).unwrap();
        let combat = report.combat();
        let players = combat.players().unwrap();
        let known = [10, 1999, 2000, 3010].map(|time| bot_at(&players, 3, time));
        let before = Err(HistoryGap::MissingPart);
        assert_eq!(known, [before, before, Ok(true), Ok(false)]);
    }
}

#[test]
fn packets_without_a_clock_leave_no_outdated_value() {
    let untimed = |packet: Packet| (packet.0, None, packet.2);
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let named = |time, account| vars(time, 3, |v| v.account = Some(account));
    let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
    for format in FORMATS {
        // The first packet after a missing part has no clock.
        let parts = [
            (
                0,
                vec![
                    head(0),
                    named(5, 1001),
                    ecs(10, create(A, true, 7, 3, 3)),
                    refer(15, 3, A),
                    next(3),
                ],
            ),
            (3, vec![untimed(head(0)), mpi(1010, vec![0; 4]), end(9000)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let holder = players.at(PlayerSlot(3), Moment::Time(5000));
        assert_eq!(holder.unwrap_err(), HistoryGap::MissingPart);
        let player = of(&players, first(3));
        let at = |ms| player.vehicle_at(Moment::Time(ms)).map(|v| v.is_some());
        assert_eq!(at(15), Ok(true));
        assert_eq!(at(500), Err(HistoryGap::MissingPart));
        assert_eq!(at(5000), Ok(false));

        // Another account and its values have no clock.
        let parts = [
            (0, vec![head(0), named(5, 1001), kills(20, 1), next(1)]),
            (
                1,
                vec![
                    untimed(named(0, 1002)),
                    untimed(kills(0, 7)),
                    kills(1010, 8),
                    end(9000),
                ],
            ),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let at = |at| players.at(PlayerSlot(3), at).map(|p| p.id);
        assert_eq!(at(Moment::Time(5000)), Err(HistoryGap::Untimed));
        let last = at(Moment::Packet(u64::MAX)).unwrap();
        assert_eq!(last.occupancy, 1);
        let player = players.get(last).unwrap();
        let kills = |ms| player.statistic_at(Stat::Kills, Moment::Time(ms));
        assert_eq!(kills(500).unwrap_err(), HistoryGap::Untimed);
        assert_eq!(kills(1010).unwrap().value, 8);
    }
}

#[test]
fn a_time_on_both_sides_of_a_missing_part_is_open() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let named = |time| vars(time, 3, |v| v.account = Some(1001));
    let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
    let missing = Err(HistoryGap::MissingPart);
    let [early, late] = [1, 3].map(|kills| Ok((Some(A), kills)));
    let [first, last] = [7, 8].map(|kills| Ok((Some(B), kills)));
    // The next part, its clock, and the state at 99, 100, 103 and 110 ms.
    let cases = [
        (1, 100, [early, first, first, last]),
        (3, 100, [early, missing, first, last]),
        (3, 90, [missing, missing, first, last]),
        (3, 105, [early, late, missing, last]),
    ];
    for (format, (to, clock, states)) in FORMATS.into_iter().flat_map(|f| cases.map(|c| (f, c))) {
        let before = vec![
            head(0),
            named(5),
            ecs(10, create(A, true, 7, 3, 3)),
            refer(15, 3, A),
            kills(50, 1),
            kills(100, 2),
            kills(100, 3),
            next(to),
        ];
        let after = vec![
            head(clock),
            named(clock),
            kills(clock, 7),
            ecs(clock, create(B, false, 8, 3, 3)),
            refer(clock, 3, B),
            // The recording ends here, without an end marker.
            kills(110, 8),
        ];
        let parts = [(0, before), (to, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let at = |at| {
            let player = players.at(PlayerSlot(3), at)?;
            let vehicle = player.vehicle_at(at)?.map(|v| v.episode.entity);
            Ok((vehicle, player.statistic_at(Stat::Kills, at)?.value))
        };
        let found = [99, 100, 103, 110].map(|ms| at(Moment::Time(ms)));
        assert_eq!(found, states, "part {to} at {clock} ms");
        assert_eq!(at(Moment::Packet(u64::MAX)), last);
        if let [gap] = report.part_gaps[..] {
            let next = gap.next.unwrap().stream_packet_index;
            assert_eq!(at(Moment::Packet(next - 1)), late);
            assert_eq!(at(Moment::Packet(next)), missing);
        }
    }
}

#[test]
fn a_clock_that_goes_back_brings_no_old_state_across_a_missing_part() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
    // Clocks at the end of the first part and in the second one.
    for (format, (before, after)) in FORMATS
        .into_iter()
        .flat_map(|f| [([100, 100], [200, 50]), ([150, 80], [90, 90])].map(|c| (f, c)))
    {
        let first_part = vec![
            head(0),
            vars(5, 3, |v| v.account = Some(1001)),
            ecs(10, create(A, true, 7, 3, 3)),
            refer(15, 3, A),
            kills(40, 1),
            ecs(before[0], destroy(A)),
            mpi(before[1], vec![0; 4]),
            next(3),
        ];
        let second_part = vec![
            head(after[0]),
            mpi(after[1], vec![0; 4]),
            // Only the account is recorded again.
            vars(after[1], 3, |v| v.account = Some(1001)),
            end(300),
        ];
        let parts = [(0, first_part), (3, second_part)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let vehicle = |ms| player.vehicle_at(Moment::Time(ms));
        let value = |ms| player.statistic_at(Stat::Kills, Moment::Time(ms));
        assert!(vehicle(45).unwrap().is_some());
        assert_eq!(value(45).unwrap().value, 1);
        for ms in [95, 100, 140, 250] {
            assert!(!matches!(vehicle(ms), Ok(Some(_))), "{ms}");
            // The clock also goes back over some of these times.
            let gap = value(ms).unwrap_err();
            assert!(
                matches!(gap, HistoryGap::MissingPart | HistoryGap::Untimed),
                "{ms}"
            );
        }
    }
}

#[test]
fn a_slot_first_seen_after_a_missing_part_waits_for_its_account() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let named = |time| vars(time, 3, |v| v.account = Some(1001));
    let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
    for format in FORMATS {
        let parts = [
            (0, vec![head(0), next(3)]),
            (
                3,
                vec![
                    head(1000),
                    kills(1010, 1),
                    kills(1020, 2),
                    named(1030),
                    kills(1040, 2),
                    kills(1050, 3),
                    end(9000),
                ],
            ),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let [player] = players.list() else {
            panic!("one account");
        };
        assert_eq!(player.id, first(3));
        let values = player.statistic(Stat::Kills).iter();
        let values: Vec<_> = values.map(|v| (v.time_ms(), v.value)).collect();
        assert_eq!(values, [(Some(1040), 2), (Some(1050), 3)]);
        assert_eq!(player.record.unwrap().stats[&Stat::Kills], 3);
        let entries = player.history.iter();
        let unconfirmed: Vec<_> = entries.map(|e| (e.time_ms(), e.unconfirmed)).collect();
        assert_eq!(
            unconfirmed,
            [(Some(1020), true), (Some(1030), false), (Some(1050), false),]
        );
    }
}

#[test]
fn a_statistic_stays_in_order_and_lookups_by_time_know_their_gaps() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let named = |time| vars(time, 3, |v| v.account = Some(1001));
        let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
        let parts = [
            (0, vec![head(0), named(10), kills(20, 1), next(3)]),
            // The slot can belong to another account in this part.
            (3, vec![head(1000), kills(1010, 4), kills(1020, 5), next(7)]),
            (
                7,
                vec![
                    head(2000),
                    named(2010),
                    kills(2020, 6),
                    kills(2030, 7),
                    end(3000),
                ],
            ),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let values = player.statistic(Stat::Kills).iter();
        let values: Vec<_> = values.map(|v| (v.time_ms().unwrap(), v.value)).collect();
        assert_eq!(values, [(20, 1), (2020, 6), (2030, 7)]);
        let at = |ms| {
            let value = player.statistic_at(Stat::Kills, Moment::Time(ms));
            value.map(|v| v.value)
        };
        assert_eq!(at(19), Err(HistoryGap::NotObserved));
        assert_eq!(at(20), Ok(1));
        assert_eq!(at(500), Err(HistoryGap::MissingPart));
        assert_eq!(at(1020), Err(HistoryGap::MissingPart));
        assert_eq!(at(2015), Err(HistoryGap::MissingPart));
        let packet = |ms| {
            let mut history = player.history.iter();
            let entry = history.find(|e| e.time_ms() == Some(ms)).unwrap();
            entry.source.at.stream_packet_index
        };
        assert!(!player.is_confirmed_at(packet(1020)));
        assert_eq!(at(1500), Err(HistoryGap::MissingPart));
        assert_eq!(at(2025), Ok(6));
        assert_eq!(at(9000), Ok(7));
        assert!(player.is_confirmed_at(packet(2010)));

        let short = Options {
            max_timeline_events: 3,
            ..options()
        };
        let report = run_parts(&parts, short);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let at = |ms| players.at(PlayerSlot(3), Moment::Time(ms)).map(|p| p.id);
        assert_eq!(at(2015), Ok(first(3)));
        assert_eq!(at(2020), Err(HistoryGap::TimelineEnded));
    }
}

#[test]
fn a_hit_tells_whose_projectile_it_names() {
    for format in FORMATS {
        // C has no owner, like an aircraft that an arcade battle sends for a tank.
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),                  // 1
            ecs(10, create(B, false, 8, 4, 3)),                 // 2
            ecs(10, create(C, false, 9, -1, 0)),                // 3
            missile(20, SHOT, C, 0.02),                         // 4
            mpi(30, hit_with(B, 7, 9, 0.03, (SHOT.0, 9), &[])), // 5, A is the offender
            ecs(35, destroy(SHOT)),                             // 6
            ecs(
                40,
                create_projectile(SHOT, false, &rocket(A, 19, true, PLACE, 0.04)),
            ), // 7
            mpi(50, hit_with(B, 9, 9, 0.05, (SHOT.0, 9), &[])), // 8, C is the offender
            mpi(60, hit_with(B, 7, 7, 0.06, (77, 9), &[])),     // 9, a gun's round
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let history = of(&players, first(3)).history.iter();
        let hits = history.filter_map(|e| match e.event {
            PlayerEvent::HitDealt(_, projectile) => Some((
                e.source.at.stream_packet_index,
                match projectile {
                    HitProjectile::Own(_) => "own",
                    HitProjectile::Other(_) => "other",
                    HitProjectile::None => "none",
                },
                e.vehicle.map(|v| v.entity),
            )),
            _ => None,
        });
        let hits: Vec<_> = hits.collect();
        let a = Some(A);
        assert_eq!(hits, [(5, "other", a), (8, "own", a), (9, "none", a)]);
        // The launch of the vehicle without an owner belongs to nobody.
        let launches = |id| {
            let told = told(of(&players, id));
            told.iter().filter(|e| e.1 == "launched").count()
        };
        assert_eq!((launches(first(3)), launches(first(4))), (1, 0));
    }
}

#[test]
fn an_own_goal_gives_both_sides() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 3)),
            mpi(20, hit_with(A, 7, 7, 0.02, (77, 5), &[])),
            mpi(30, kill_by(3, 7, 7)),
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let kinds = told(of(&players, first(3)));
        let kinds: Vec<_> = kinds.iter().map(|e| (e.0, e.1)).collect();
        assert_eq!(
            kinds,
            [
                (1, "created"),
                (2, "hit dealt"),
                (2, "hit received"),
                (3, "kill credited"),
                (3, "vehicle killed"),
            ]
        );
    }
}

#[test]
fn results_belong_to_the_account_and_not_to_the_slot() {
    for format in FORMATS {
        let account = |time, slot, account| vars(time, slot, move |v| v.account = Some(account));
        let packets = vec![
            account(10, 3, 100),
            account(20, 3, 200),
            account(30, 4, 300),
            account(40, 5, 300),
            end(50),
        ];
        let rows = [
            ("200", &[("kills", 2)][..]),
            ("100", &[("kills", 1)][..]),
            ("300", &[("kills", 3)][..]),
        ];
        let part = part(format, 0, SERVER_PLAYER_NO, packets);
        let part = with_results(part, &results_blk(&rows));
        let recording = Recording::open([&part[..]], Limits::default()).unwrap();
        let report = reconstruct(&recording, options()).unwrap();
        let results = report.final_results(&recording).unwrap().unwrap();
        let combat = report.combat();
        let players = combat.players().unwrap();
        let kills = players.results(&results).into_iter();
        let kills: Vec<_> = kills.map(|r| r.map(|r| r.values[&Stat::Kills])).collect();
        let ids: Vec<_> = players.list().iter().map(|p| p.id).collect();
        assert_eq!(ids, [first(3), later(3, 1), first(4), first(5)]);
        // Two slots have the last account, so its row belongs to neither.
        assert_eq!(kills, [Some(1), Some(2), None, None]);
    }
}

#[test]
fn a_seek_entry_knows_slots_but_no_vehicles() {
    let format = FORMAT_18C37;
    let header = || (PacketType::ReplayHeaderInfo, Some(0), class_sync());
    let parts = [
        part(format, 0, SERVER_PLAYER_NO, vec![header(), next(1)]),
        part(format, 1, SERVER_PLAYER_NO, vec![header(), next(3)]),
        part(format, 2, SERVER_PLAYER_NO, vec![header(), next(3)]),
        part(
            format,
            3,
            SERVER_PLAYER_NO,
            vec![
                header(),
                ecs(10, create(A, true, 7, 3, 3)),
                refer(20, 3, A),
                shot(30, A),
                mpi(40, kill_by(3, 8, 7)),
                mpi(45, hit_with(A, 7, 7, 0.045, (SHOT.0, 9), &[])),
                end(50),
            ],
        ),
    ];
    let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let report = reconstruct_from_seek(&recording, 2, options()).unwrap();
    let combat = report.combat();
    let players = combat.players().unwrap();
    assert!(players.sources.partial && !players.sources.are_whole());
    let player = of(&players, first(3));
    let kinds: Vec<_> = told(player).iter().map(|e| (e.1, e.2)).collect();
    assert_eq!(kinds, [("unresolved", None), ("kill credited", None)]);
    assert!(player.vehicles.is_empty());
    let sources = players.sources;
    assert!(sources.partial && !sources.skips_a_part && !sources.are_whole());
    // The hit can name a projectile whose creation was not read.
    let hit = combat.entries().last().unwrap();
    assert!(hit.projectile.is_none() && hit.incomplete);
}

#[test]
fn states_follow_their_vehicle() {
    for format in FORMATS {
        let packets = vec![
            ecs(10, create(A, true, 7, 3, 0)), // 1
            refer(20, 3, A),                   // 2
            mpi(30, status(A, 2)),             // 3, first observed dead
            mpi(40, status(A, 0)),             // 4
            mpi(40, respawn(A)),               // 5, the same vehicle again
        ];
        let report = run(format, packets, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let player = of(&players, first(3));
        let kinds: Vec<_> = told(player).iter().map(|e| (e.0, e.1)).collect();
        assert_eq!(
            kinds,
            [
                (1, "created"),
                (2, "established"),
                (3, "state"),
                (4, "state"),
                (4, "revived"),
                (5, "respawned"),
            ]
        );
        assert!(matches!(
            player.history[2].event,
            PlayerEvent::VehicleState(UnitState::Dead)
        ));
        assert_eq!(player.vehicles.len(), 1);
    }
}

#[test]
fn a_record_beyond_the_limit_is_not_taken_for_none() {
    for format in FORMATS {
        let account = |time, account, kills| {
            vars(time, 3, |v| {
                (v.account, v.kills_deaths) = (Some(account), Some((kills, 0)));
            })
        };
        // 2 changes a value that 1 gave, 3 brings another account.
        let packets = vec![account(10, 1, 4), account(20, 1, 5), account(30, 2, 0)];
        let of = |limit| {
            let limited = Options {
                max_timeline_events: limit,
                ..options()
            };
            let report = run(format, packets.clone(), limited);
            let combat = report.combat();
            let players = combat.players().unwrap();
            let player = of(&players, first(3));
            assert_eq!(players.sources.timeline, Source::Whole);
            assert_eq!(player.record.is_some(), limit > 20);
            [1, 2].map(|packet| {
                let value = player.statistic_at(Stat::Kills, Moment::Packet(packet));
                value.map(|v| v.value)
            })
        };
        assert_eq!(of(1000), [Ok(4), Ok(5)]);
        // The record would need 21, one for each statistic and itself.
        assert_eq!(of(20), [Err(HistoryGap::TimelineEnded), Ok(5)]);
    }
}

#[test]
fn a_time_over_which_the_clock_goes_back_is_open() {
    for format in FORMATS {
        let kills = |time, kills| vars(time, 3, |v| v.kills_deaths = Some((kills, 0)));
        let packets = vec![kills(100, 1), kills(110, 2), kills(120, 3), kills(105, 4)];
        let of = |limit| {
            let limited = Options {
                max_timeline_events: limit,
                ..options()
            };
            let report = run(format, packets.clone(), limited);
            let combat = report.combat();
            let players = combat.players().unwrap();
            let player = of(&players, first(3));
            let value = |at| player.statistic_at(Stat::Kills, at).map(|v| v.value);
            let holder = |at| players.at(PlayerSlot(3), at).map(|p| p.id);
            assert_eq!(holder(Moment::Time(99)), Err(HistoryGap::NotObserved));
            assert_eq!(holder(Moment::Time(119)), Err(HistoryGap::Untimed));
            assert_eq!(value(Moment::Packet(2)), Ok(2));
            [104, 105, 119, 120].map(|ms| value(Moment::Time(ms)))
        };
        let open = Err(HistoryGap::Untimed);
        assert_eq!(of(1000), [Ok(1), open, open, Ok(4)]);
        // The timeline ends at 120 ms, but what follows can be from 105 ms.
        let ended = Err(HistoryGap::TimelineEnded);
        assert_eq!(of(1), [Ok(1), open, open, ended]);
    }
}

#[test]
fn before_the_first_record_a_missing_part_or_seek_entry_is_the_reason() {
    use wrpl_reconstruct::reconstruct_from_seek;
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let kills = |time| {
            vars(time, 3, |v| {
                (v.account, v.kills_deaths) = (Some(1), Some((1, 0)));
            })
        };
        let parts = [
            (0, vec![head(0), next(1)]),
            (1, vec![head(100), next(3)]),
            (2, vec![head(200), next(3)]),
            (3, vec![head(200), next(7)]),
            (7, vec![head(300), kills(310), end(400)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let options = Options {
            max_mission_events: 1000,
            ..options()
        };
        let whole = reconstruct(&recording, options.clone()).unwrap();
        let entered = reconstruct_from_seek(&recording, 2, options).unwrap();
        let mission = |report: &Report| {
            let mission = report.mission.as_ref().unwrap();
            mission.match_at(Moment::Time(150)).unwrap_err()
        };
        assert_eq!(mission(&whole), MissionGap::NotObserved);
        assert_eq!(mission(&entered), MissionGap::MissingPart);
        let of = |report: &Report| {
            let combat = report.combat();
            let players = combat.players().unwrap();
            [150, 200, 305, 310].map(|ms| {
                let at = Moment::Time(ms);
                let value = of(&players, first(3)).statistic_at(Stat::Kills, at);
                let holder = players.at(PlayerSlot(3), at);
                assert_eq!(value.err(), holder.err());
                value.err()
            })
        };
        let (none, lost) = (Some(HistoryGap::NotObserved), Some(HistoryGap::MissingPart));
        assert_eq!(of(&whole), [none, none, lost, None]);
        assert_eq!(of(&entered), [lost, lost, lost, None]);
    }
}

#[test]
fn a_player_without_a_reference_lost_none_in_a_missing_part() {
    for format in FORMATS {
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let kills = |time, kills| vars(time, 4, |v| v.kills_deaths = Some((kills, 0)));
        let first_part = vec![
            head(0),
            ecs(10, create(A, true, 7, 3, 3)),
            refer(20, 3, A),
            next(3),
        ];
        let second = vec![
            head(1000),
            ecs(1010, create(B, false, 8, 4, 3)),
            kills(1020, 0),
            kills(1030, 1),
            end(2000),
        ];
        // The later statistic is no evidence of a reference before the gap.
        let parts = [(0, first_part), (3, second)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options());
        let combat = report.combat();
        let players = combat.players().unwrap();
        let entries = &of(&players, first(4)).history;
        let reasons: Vec<_> = entries.iter().map(|e| e.current).collect();
        assert_eq!(reasons, [Err(VehicleGap::NoReference); 2]);
    }
}

/// The clocks of the packets before a first missing part, between two and after them.
#[test]
fn a_time_on_both_sides_of_any_missing_part_names_no_state() {
    let cases: [[&[u32]; 3]; 5] = [
        [&[100], &[50], &[100, 110]],
        [&[100], &[50, 70], &[60, 100, 110]],
        [&[100, 80], &[], &[100, 110]],
        [&[100, 80], &[100], &[90, 100, 110]],
        // The missing part can also have packets up to 100 ms, but not all.
        [&[100, 80], &[], &[105, 110]],
    ];
    for (format, clocks) in FORMATS.into_iter().flat_map(|f| cases.map(|c| (f, c))) {
        let options = Options {
            max_mission_events: 1000,
            snapshot_times_ms: vec![100, 110],
            ..options()
        };
        let [before, between, after] = clocks.map(|clocks| {
            let packets = clocks.iter().map(|&time| mpi(time, vec![0; 4]));
            packets.collect::<Vec<_>>()
        });
        let state = |time, value: u8| {
            let slots = [Some(([i16::from(value), 0], [0, 0]))];
            let turrets = ground_state([0; 3], &slots, &[]);
            let seq = u16::from(value);
            let tickets = mission_vars(15, 1, &[(3, &[value, 0])]);
            [
                ecs(time, create(A, value == 1, 7, 3, 3)),
                vars(time, 3, |v| {
                    (v.account, v.owned) = (Some(1001), Some(A));
                    v.kills_deaths = Some((value.into(), 0));
                }),
                mpi(
                    time,
                    ground_slots(format, id::GROUND_SYNC, seq, 0, 1, &turrets),
                ),
                mpi(time, tickets),
            ]
        };
        let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
        let first_part = [vec![head(0)], state(40, 1).into(), before, vec![next(3)]];
        let second = [between, vec![next(7)]];
        let (&last, earlier) = clocks[2].split_last().unwrap();
        let back = earlier.len();
        let mut third = after;
        // Recorded again at the last clock but one.
        third.splice(back.., state(earlier[back - 1], 2));
        third.extend([mpi(last, vec![0; 4]), end(200)]);
        let parts = [(0, first_part.concat()), (3, second.concat()), (7, third)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let report = run_parts(&parts, options);
        let combat = report.combat();
        let players = combat.players().unwrap();
        let mission = report.mission.as_ref().unwrap();
        let weapons = report.weapons.as_ref().unwrap();
        let lives = &weapons.vehicles;
        // The values of the first or the second state, by each kind of lookup.
        let at = |at| {
            let player = players.at(PlayerSlot(3), at);
            let vehicle = player.and_then(|player| player.vehicle_at(at));
            let kills = player.and_then(|player| player.statistic_at(Stat::Kills, at));
            let tickets = mission.team_at(Team(1), at);
            let live = lives.iter().position(|life| life.at(at).is_some());
            let vehicle =
                vehicle.map(|v| lives.iter().position(|l| l.episode == v.unwrap().episode));
            (
                live.map(|i| i + 1),
                vehicle.map(|i| i.unwrap() + 1),
                kills.map(|kills| kills.value),
                tickets.map(|team| team.tickets.unwrap().value),
            )
        };
        let known = |n: u8| {
            let i = usize::from(n);
            (Some(i), Ok(i), Ok(n.into()), Ok(n.into()))
        };
        let missing = HistoryGap::MissingPart;
        let open = (
            None,
            Err(missing),
            Err(missing),
            Err(MissionGap::MissingPart),
        );
        assert_eq!(at(Moment::Time(100)), open, "{clocks:?}");
        assert_eq!(at(Moment::Time(110)), known(2), "{clocks:?}");
        // A packet names the state on its side.
        let gap = |i: usize| report.part_gaps[i].next.unwrap().stream_packet_index;
        assert_eq!(at(Moment::Packet(gap(0) - 1)), known(1));
        let unseen = Err(MissionGap::NotObserved);
        let between = (None, Err(missing), Err(missing), unseen);
        assert_eq!(at(Moment::Packet(gap(1) - 1)), between);
        let state = lives[1].states[0].at.stream_packet_index;
        assert_eq!(at(Moment::Packet(state + 1)), known(2));
        let [open, known] = &report.snapshots[..] else {
            panic!("two snapshots");
        };
        assert_eq!(open.status, CutoffStatus::MissingPart, "{clocks:?}");
        assert!(open.state.is_none());
        let world = known.state.as_ref().unwrap();
        let scope = StateScope::SinceMissingPart { part: 7 };
        assert_eq!(world.summary.scope, scope);
        let live: Vec<_> = world.entities.iter().map(|e| e.episode).collect();
        assert_eq!(live, [lives[1].episode]);
    }
}
