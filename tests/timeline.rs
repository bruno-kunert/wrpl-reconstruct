//! Tests of the gameplay timeline and the HTML report on synthetic recordings.
//! Every recording is built for both decoded formats unless noted.

use std::collections::BTreeMap;

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::{Recording, TimestampOrigin};
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{HEADER_LEN, Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::stats::{FinalResults, PlayerRecord, ResultRow, Stat};
use wrpl_reconstruct::timeline::{
    DamageChange, GameplayEvent, GameplayKind, TargetGap, Timeline, TimelineIssue, UnitTarget,
};
use wrpl_reconstruct::{
    EntityGap, Episode, EventKind, Issue, MODEL_MAX_BYTES, Metric, Options, PlayerSlot, Provenance,
    RemovalState, Report, UnitState, reconstruct, reconstruct_from_seek, replay_time,
};

mod support;
use support::*;

#[path = "../examples/html_report/page.rs"]
mod page;

const FORMATS: [u32; 2] = [FORMAT_18C2D, FORMAT_18C37];

// ---------------------------------------------------------------------------
// Helpers.

fn run_with(parts: &[Vec<u8>], options: Options) -> Report {
    let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    reconstruct(&rec, options).unwrap()
}

fn run(parts: &[Vec<u8>]) -> Report {
    run_with(
        parts,
        Options {
            max_timeline_events: 1000,
            ..Options::default()
        },
    )
}

fn timeline(r: &Report) -> &Timeline {
    r.timeline.as_ref().expect("timeline requested")
}

fn label(kind: &GameplayKind) -> &'static str {
    match kind {
        GameplayKind::Kill(_) => "kill",
        GameplayKind::Award(_) => "award",
        GameplayKind::SevereDamage(_) => "severe",
        GameplayKind::CriticalDamage(_) => "critical",
        GameplayKind::Hit(_) => "hit",
        GameplayKind::ClientHit(_) => "client hit",
        GameplayKind::PartKilled { .. } => "part killed",
        GameplayKind::PartRestored { .. } => "part restored",
        GameplayKind::UnitDead { .. } => "unit dead",
        GameplayKind::DamageChanged(_) => "damage changed",
        GameplayKind::StatChanged { .. } => "stat changed",
        GameplayKind::UnitRespawned(_) => "respawned",
        GameplayKind::Chat(_) => "chat",
        GameplayKind::PlayerIdentified { .. } => "player",
        GameplayKind::Lifecycle { event, .. } => match event {
            EventKind::VehicleIdentified(_) => "identified",
            EventKind::UnitStatusObserved { .. } => "status",
            EventKind::VehicleDied { .. } => "died",
            EventKind::VehicleRevived { .. } => "revived",
            EventKind::VehicleRemoved { .. } => "removed",
            EventKind::OwnedUnitObserved { .. } => "owned observed",
            EventKind::OwnedUnitBound { .. } => "owned bound",
            _ => "other lifecycle",
        },
        _ => "other",
    }
}

/// Lifecycle entries as (stream packet, event, owner claim).
fn lifecycle(t: &Timeline) -> Vec<(u64, EventKind, Option<i32>)> {
    t.events
        .iter()
        .filter_map(|e| match e.kind {
            GameplayKind::Lifecycle { event, owner_slot } => {
                Some((e.at.stream_packet_index, event, owner_slot))
            }
            _ => None,
        })
        .collect()
}

fn order(t: &Timeline) -> Vec<(u64, &'static str)> {
    t.events
        .iter()
        .map(|e| (e.at.stream_packet_index, label(&e.kind)))
        .collect()
}

fn kills(t: &Timeline) -> Vec<&wrpl_reconstruct::timeline::Kill> {
    t.events
        .iter()
        .filter_map(|e| match &e.kind {
            GameplayKind::Kill(k) => Some(k),
            _ => None,
        })
        .collect()
}

fn hits(t: &Timeline) -> Vec<&wrpl_reconstruct::timeline::Hit> {
    t.events
        .iter()
        .filter_map(|e| match &e.kind {
            GameplayKind::Hit(h) => Some(h),
            _ => None,
        })
        .collect()
}

fn changes(t: &Timeline) -> Vec<(u64, DamageChange)> {
    t.events
        .iter()
        .filter_map(|e| match &e.kind {
            GameplayKind::DamageChanged(d) => Some((e.at.stream_packet_index, d.clone())),
            _ => None,
        })
        .collect()
}

fn stats(t: &Timeline) -> Vec<(u64, u16, Stat, i32, i32)> {
    t.events
        .iter()
        .filter_map(|e| match e.kind {
            GameplayKind::StatChanged {
                slot,
                stat,
                before,
                after,
            } => Some((e.at.stream_packet_index, slot.0, stat, before, after)),
            _ => None,
        })
        .collect()
}

fn issue(t: &Timeline, i: TimelineIssue) -> u64 {
    t.issues.get(&i).copied().unwrap_or(0)
}

fn episode(entity: EntityId, first_packet: u64) -> Episode {
    Episode {
        entity,
        first_packet,
    }
}

fn resolved(t: &Option<UnitTarget>) -> (Result<Episode, TargetGap>, Option<i32>) {
    let t = t.expect("reference present");
    (t.resolved, t.owner_slot)
}

// ---------------------------------------------------------------------------
// A recording with every gameplay entry kind.

const V: EntityId = EntityId(9 << 10);
const W: EntityId = EntityId(10 << 10);

/// Compact snapshots whose difference exercises every counter.
fn compact_before() -> Vec<Option<(u8, u8)>> {
    vec![
        None,
        Some((8, 0)),
        Some((0, 0)),
        Some((5, 0)),
        None,
        Some((14, 0)),
        Some((0, 1)),
    ]
}

fn compact_after() -> Vec<Option<(u8, u8)>> {
    vec![
        Some((14, 0)), // default (exactly full) to 14: lowered
        Some((0, 0)),  // lowered, zeroed
        Some((3, 0)),  // raised, left zero
        Some((5, 2)),  // state changed
        None,
        None,         // 14 to default: raised
        Some((0, 1)), // unchanged
    ]
}

fn hit_parts() -> Vec<Hp> {
    vec![
        Hp::Damaged(Some(0x5800), Some(5)), // inside grade 5: not reduced
        Hp::Damaged(Some(0x5800), Some(4)), // reduced
        Hp::Damaged(Some(0x0800), Some(0)), // grade 1 (nonzero) to 0: reduced, zeroed
        Hp::Zero,                           // zero before and after
        Hp::Unchanged,                      // full
        Hp::Damaged(None, None),            // full, no grade
        Hp::Damaged(None, Some(15)),        // full HP is grade 15: not reduced
        Hp::Damaged(Some(0x0001), Some(1)), // tiny HP is grade 1: not reduced
    ]
}

fn every_kind(format: u32) -> Vec<Vec<u8>> {
    use PacketType::{AircraftSmall, Ecs, Mpi, ReplayHeaderInfo};
    let first = PlayerVars {
        account: Some(100),
        team: Some(1),
        owned: Some(V),
        score: Some(0),
        kills_deaths: Some((0, 0)),
        ..PlayerVars::new(3)
    };
    let second = PlayerVars {
        account: Some(100),
        score: Some(30),
        kills_deaths: Some((0, 1)),
        ..PlayerVars::new(3)
    };
    let p0 = part(
        format,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, Some(10), create(V, true, 7, 3, 0)),             // 0
            (Ecs, Some(10), create(W, false, 8, 4, 0)),            // 1
            (ReplayHeaderInfo, Some(10), class_sync()),            // 2
            (Mpi, Some(11), players(&[first])),                    // 3
            (Mpi, Some(11), status(V, 0)),                         // 4
            (AircraftSmall, Some(12), aircraft(format, 7)),        // 5
            (Mpi, Some(12), hit(V, 8, 7, 12.0, 99, &hit_parts())), // 6
            (Mpi, Some(12), compact(16, V, 1, &compact_before())), // 7
            (Mpi, Some(13), compact(17, V, 1, &compact_after())),  // 8
            (Ecs, Some(13), part_killed(V, 4, 40, 0)),             // 9
            (Ecs, Some(13), part_restored(V, 4, 40, 0.5)),         // 10
            (Mpi, Some(14), damage(id::SEVERE_DAMAGE, 7, 8)),      // 11
            (Mpi, Some(14), damage(id::CRITICAL_DAMAGE, 7, 8)),    // 12
            (Mpi, Some(14), kill(7, 8)),                           // 13
            (Mpi, Some(15), status(V, 2)),                         // 14
            (Mpi, Some(15), unit_dead(V)),                         // 15
            (Mpi, Some(15), award(4, b"kill", 1, 100, 50)),        // 16
            (Mpi, Some(16), players(&[second])),                   // 17
            (Mpi, Some(16), mpi(id::KILL, &[0xff])),               // 18: not a field table
            (Ecs, Some(17), destroy(V)),                           // 19
            end(18),
        ],
    );
    vec![p0]
}

fn every_kind_options(max_timeline_events: usize) -> Options {
    Options {
        summary_times_ms: vec![12, 15, 30],
        max_track_points: 100,
        max_timeline_events,
        ..Options::default()
    }
}

#[test]
fn timeline_changes_no_other_report_field() {
    for format in FORMATS {
        let parts = every_kind(format);
        let plain = run_with(&parts, every_kind_options(0));
        let with = run_with(&parts, every_kind_options(1000));
        assert!(plain.timeline.is_none());
        assert!(!timeline(&with).events.is_empty());
        assert_eq!(with.events, plain.events);
        assert_eq!(with.coverage, plain.coverage);
        assert_eq!(with.summaries, plain.summaries);
        assert_eq!(with.final_state, plain.final_state);
        assert_eq!(with.completion, plain.completion);
        assert_eq!(with.tracks, plain.tracks);
        assert!(!with.tracks.is_empty() && !with.events.is_empty());
    }
}

/// The packets of a part without their size prefixes.
fn bodies(part: &[u8]) -> Vec<Vec<u8>> {
    let mut raw = Vec::new();
    let mut stream = ruzstd::decoding::StreamingDecoder::new(&part[HEADER_LEN..]).unwrap();
    std::io::Read::read_to_end(&mut stream, &mut raw).unwrap();
    let mut rest = &raw[..];
    let mut bodies = Vec::new();
    while let [first, tail @ ..] = rest {
        let (len, body) = match first & 0x80 {
            0 => (
                usize::from(first & 0x1f) << 8 | usize::from(tail[0]),
                &tail[1..],
            ),
            _ => (usize::from(first & 0x3f), tail),
        };
        bodies.push(body[..len].to_vec());
        rest = &body[len..];
    }
    bodies
}

/// Damaged payloads of every applied message kind give an error or a report,
/// and neither depends on the requested output.
#[test]
fn damaged_payloads_never_panic_or_change_unrelated_output() {
    let mut seed = 1_u32;
    let mut random = move |below: usize| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as usize % below
    };
    let mut reports = 0;
    for round in 0..1_000 {
        let format = FORMATS[round % 2];
        let part = &every_kind(format)[0];
        let mut packets = bodies(part);
        let more = vec![
            (PacketType::Mpi, Some(16), respawn(V)),
            (
                PacketType::Mpi,
                Some(16),
                client_hit(V, 1, 16.0, 9, &[], false),
            ),
            (
                PacketType::Mpi,
                Some(16),
                ground(format, id::GROUND_SYNC, 80, 0, &motion()),
            ),
            (PacketType::Chat, Some(16), chat(b"p", b"text")),
        ];
        let extra = support::part(format, 0, SERVER_PLAYER_NO, more);
        // While the vehicle is live.
        let before_removal = packets.len() - 2;
        packets.splice(before_removal..before_removal, bodies(&extra));
        for _ in 0..1 + random(4) {
            let count = packets.len();
            let packet = &mut packets[random(count)];
            // Keep the type. Clocks and payloads can be damaged.
            if packet.len() > 7 {
                let at = 2 + random(packet.len() - 2);
                match random(4) {
                    0 => packet.truncate(at.max(6)),
                    _ => packet[at] ^= 1 << random(8),
                }
            }
        }
        let damaged = raw_part(&part[..HEADER_LEN], &packets);
        let run = |max_timeline_events| {
            let recording = Recording::open([&damaged[..]], Limits::default()).unwrap();
            reconstruct(&recording, every_kind_options(max_timeline_events))
        };
        // Debug text, because a damaged coordinate can be NaN.
        match (run(1_000), run(3), run(0)) {
            (Ok(full), Ok(capped), Ok(plain)) => {
                reports += 1;
                for other in [&capped, &plain] {
                    assert_eq!(full.coverage, other.coverage, "{round}");
                    let state = format!("{:?}", full.final_state);
                    assert_eq!(state, format!("{:?}", other.final_state), "{round}");
                }
                let (full, capped) = (timeline(&full), timeline(&capped));
                let kept = &full.events[..full.events.len().min(3)];
                assert_eq!(format!("{:?}", capped.events), format!("{kept:?}"));
                let omitted = full.events.len() - kept.len();
                assert_eq!(capped.omitted_events, omitted as u64, "{round}");
            }
            (Err(full), Err(capped), Err(plain)) => {
                assert_eq!(full.to_string(), capped.to_string());
                assert_eq!(full.to_string(), plain.to_string());
            }
            _ => panic!("{round}: the timeline changes whether the pass succeeds"),
        }
    }
    assert!(reports > 500, "{reports}");
}

#[test]
fn entries_follow_application_order_with_lifecycle_mirrors() {
    for format in FORMATS {
        let r = run_with(&every_kind(format), every_kind_options(1000));
        let t = timeline(&r);
        assert_eq!(
            order(t),
            [
                (0, "identified"),
                (1, "identified"),
                (3, "player"),
                (3, "owned observed"),
                (4, "status"),
                (6, "hit"),
                (8, "damage changed"),
                (9, "part killed"),
                (10, "part restored"),
                (11, "severe"),
                (12, "critical"),
                (13, "kill"),
                (14, "status"),
                (14, "died"),
                (15, "unit dead"),
                (16, "award"),
                (17, "stat changed"),
                (17, "stat changed"),
                (19, "removed"),
            ],
            "{format:#x}"
        );
        // Times are the packet clocks.
        let times: Vec<_> = t.events.iter().map(|e| replay_time(e.at)).collect();
        assert_eq!(
            times,
            [
                10, 10, 11, 11, 11, 12, 13, 13, 13, 14, 14, 14, 15, 15, 15, 15, 16, 16, 17
            ]
            .map(Some)
        );
        for e in &t.events {
            let expected = match e.kind {
                GameplayKind::DamageChanged(_)
                | GameplayKind::StatChanged { .. }
                | GameplayKind::Lifecycle {
                    event: EventKind::VehicleDied { .. },
                    ..
                } => Provenance::Reconstructed,
                GameplayKind::Lifecycle { .. } => continue,
                _ => Provenance::Observed,
            };
            assert_eq!(e.provenance, expected, "{:?}", e.kind);
            assert_eq!(e.repeat_of, None);
        }
        // Lifecycle entries mirror the ledger exactly, provenance included.
        let mirrored: Vec<_> = r
            .events
            .iter()
            .filter(|e| {
                matches!(
                    e.value,
                    EventKind::VehicleIdentified(_)
                        | EventKind::UnitStatusObserved { .. }
                        | EventKind::VehicleDied { .. }
                        | EventKind::VehicleRevived { .. }
                        | EventKind::VehicleRemoved { .. }
                        | EventKind::OwnedUnitObserved { .. }
                        | EventKind::OwnedUnitBound { .. }
                )
            })
            .map(|e| (e.at, e.provenance, e.value))
            .collect();
        let mirrors: Vec<_> = t
            .events
            .iter()
            .filter_map(|e| match e.kind {
                GameplayKind::Lifecycle { event, .. } => Some((e.at, e.provenance, event)),
                _ => None,
            })
            .collect();
        assert_eq!(mirrors, mirrored);
        let ev = episode(V, 0);
        assert_eq!(
            lifecycle(t),
            [
                (0, EventKind::VehicleIdentified(ev), Some(3)),
                (1, EventKind::VehicleIdentified(episode(W, 1)), Some(4)),
                (
                    3,
                    EventKind::OwnedUnitObserved {
                        slot: PlayerSlot(3),
                        entity: V,
                        episode: Some(ev),
                    },
                    Some(3)
                ),
                (
                    4,
                    EventKind::UnitStatusObserved {
                        episode: ev,
                        state: UnitState::Alive,
                    },
                    Some(3)
                ),
                (
                    14,
                    EventKind::UnitStatusObserved {
                        episode: ev,
                        state: UnitState::Dead,
                    },
                    Some(3)
                ),
                (
                    14,
                    EventKind::VehicleDied {
                        episode: ev,
                        state: UnitState::Dead,
                    },
                    Some(3)
                ),
                (
                    19,
                    EventKind::VehicleRemoved {
                        episode: ev,
                        state: RemovalState::Dead,
                    },
                    Some(3)
                ),
            ]
        );

        // Decoded content of each message kind.
        let k = kills(t)[0];
        assert_eq!(
            (
                k.offender_player,
                k.victim_player_hint,
                k.projectile_kind,
                k.death_reason
            ),
            (Some(3), Some(-1), Some(2), Some(5))
        );
        assert_eq!(resolved(&k.victim), (Ok(ev), Some(3)));
        assert_eq!(resolved(&k.offender), (Ok(episode(W, 1)), Some(4)));
        let h = hits(t)[0];
        assert_eq!(h.victim.entity, V);
        assert_eq!((h.victim.resolved, h.victim.owner_slot), (Ok(ev), Some(3)));
        assert_eq!(resolved(&h.offender), (Ok(episode(W, 1)), Some(4)));
        // Offender and spawner are separate references.
        assert_eq!(resolved(&h.spawner), (Ok(ev), Some(3)));
        assert_eq!((h.offender.unwrap().raw, h.spawner.unwrap().raw), (8, 7));
        for e in &t.events {
            match &e.kind {
                GameplayKind::SevereDamage(d) | GameplayKind::CriticalDamage(d) => {
                    assert_eq!(d.offender_player, Some(4));
                    assert_eq!(resolved(&d.victim), (Ok(ev), Some(3)));
                    assert_eq!(resolved(&d.offender), (Ok(episode(W, 1)), Some(4)));
                }
                GameplayKind::Award(a) => {
                    assert_eq!(a.player, Some(4));
                    assert_eq!(a.award.as_deref(), Some(b"kill".as_slice()));
                    assert_eq!((a.stage, a.wp, a.exp), (Some(1), Some(100), Some(50)));
                }
                GameplayKind::PartKilled {
                    target,
                    part_id,
                    global_part_id,
                } => {
                    assert_eq!((target.resolved, target.owner_slot), (Ok(ev), Some(3)));
                    assert_eq!((*part_id, *global_part_id), (4, 40));
                }
                GameplayKind::PartRestored {
                    target,
                    part_id,
                    global_part_id,
                    target_relative_hp,
                } => {
                    assert_eq!(target.resolved, Ok(ev));
                    assert_eq!((*part_id, *global_part_id), (4, 40));
                    assert_eq!(*target_relative_hp, 0.5);
                }
                GameplayKind::UnitDead { target } => {
                    assert_eq!((target.entity, target.resolved), (V, Ok(ev)));
                }
                _ => {}
            }
        }
        assert_eq!(
            stats(t),
            [(17, 3, Stat::Score, 0, 30), (17, 3, Stat::Deaths, 0, 1),]
        );
        assert_eq!(issue(t, TimelineIssue::MessageDecode), 1);
        assert_eq!(t.omitted_events, 0);
        // Episode and player histories select by identity.
        assert_eq!(
            t.episode_history(episode(W, 1)).count(),
            5, // identified, hit, severe, critical, kill
        );
        assert!(
            t.player_history(PlayerSlot(4))
                .any(|e| matches!(e.kind, GameplayKind::Award(_)))
        );
    }
}

#[test]
fn same_packet_entries_keep_decode_order() {
    // One reflectable object carries both statistics and the owned-unit
    // reference: the variables are applied before the reference.
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(40 << 10);
        let snapshot = |kills, owned| PlayerVars {
            kills_deaths: Some((kills, 0)),
            owned,
            ..PlayerVars::new(2)
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 2, 0)),
                (Mpi, Some(11), players(&[snapshot(0, None)])),
                (
                    Mpi,
                    Some(12),
                    players(&[
                        snapshot(1, Some(a)),
                        PlayerVars {
                            kills_deaths: Some((0, 0)),
                            ..PlayerVars::new(1)
                        },
                    ]),
                ),
                (
                    Mpi,
                    Some(13),
                    players(&[
                        PlayerVars {
                            kills_deaths: Some((4, 0)),
                            ..PlayerVars::new(1)
                        },
                        snapshot(2, Some(a)),
                    ]),
                ),
                end(14),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        assert_eq!(
            order(t),
            [
                (0, "identified"),
                (2, "stat changed"),
                (2, "owned observed"),
                (3, "stat changed"),
                (3, "stat changed"),
            ]
        );
        assert_eq!(
            stats(t),
            [
                (2, 2, Stat::Kills, 0, 1),
                (3, 1, Stat::Kills, 0, 4),
                (3, 2, Stat::Kills, 1, 2)
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Identities.

#[test]
fn unit_index_and_full_id_reuse_resolve_to_the_live_episode() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b, e) = (EntityId(20 << 10), EntityId(21 << 10), EntityId(22 << 10));
        let owner = |slot: i32| fields(&[(13, &slot.to_le_bytes(), 32)]);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),             // 0
                (Mpi, Some(11), kill(7, 0xFFFF)),                      // 1
                (Ecs, Some(12), update_storage(a, owner(5))),          // 2
                (Mpi, Some(12), kill(7, 0xFFFF)),                      // 3
                (Ecs, Some(13), destroy(a)),                           // 4
                (Mpi, Some(13), kill(7, 0xFFFF)),                      // 5
                (Ecs, Some(14), create(b, false, 7, 4, 0)),            // 6
                (Mpi, Some(15), kill(7, 0xFFFF)),                      // 7
                (Ecs, Some(15), create(e, false, 9, 6, 0)),            // 8
                (Mpi, Some(16), simple_hit(e)),                        // 9
                (Mpi, Some(16), compact(16, e, 1, &compact_before())), // 10
                (Ecs, Some(17), destroy(e)),                           // 11
                (Mpi, Some(17), simple_hit(e)),                        // 12
                (Ecs, Some(18), create(e, false, 9, 6, 0)),            // 13
                (Mpi, Some(19), simple_hit(e)),                        // 14
                (Mpi, Some(19), compact(16, e, 1, &compact_after())),  // 15
                (Mpi, Some(20), compact(16, e, 1, &compact_before())), // 16
                end(21),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let victims: Vec<_> = kills(t).iter().map(|k| resolved(&k.victim)).collect();
        assert_eq!(
            victims,
            [
                (Ok(episode(a, 0)), Some(3)),
                (Ok(episode(a, 0)), Some(5)),
                (Err(TargetGap::Unbound), None),
                (Ok(episode(b, 6)), Some(4)),
            ]
        );
        let victims: Vec<_> = hits(t)
            .iter()
            .map(|h| (h.victim.entity, h.victim.resolved, h.victim.owner_slot))
            .collect();
        assert_eq!(
            victims,
            [
                (e, Ok(episode(e, 8)), Some(6)),
                (e, Err(EntityGap::Removed), None),
                (e, Ok(episode(e, 13)), Some(6)),
            ]
        );
        // The first snapshot of the second episode is a baseline, not a
        // comparison with the first episode's snapshot.
        let c = changes(t);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].0, 16);
        assert_eq!(c[0].1.target.resolved, Ok(episode(e, 13)));
        assert_eq!(issue(t, TimelineIssue::DamageBaselineReset), 0);
    }
}

#[test]
fn unresolved_references_report_why() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi, ReplayHeaderInfo};
        let (a, c, ghost) = (EntityId(50 << 10), EntityId(51 << 10), EntityId(52 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),  // 0
                (ReplayHeaderInfo, Some(10), class_sync()), // 1
                (Mpi, Some(11), kill(0xFFFF, 0x07FF)),      // 2
                (
                    Mpi,
                    Some(11),
                    damage(id::SEVERE_DAMAGE, 9 << 11 | 7, 10 << 11 | 7),
                ), // 3
                (Mpi, Some(11), kill(3 << 11 | 7, 6)),      // 4
                (Mpi, Some(11), kill(1 << 11 | 7, 2 << 11 | 7)), // 5
                (Ecs, Some(12), create(c, false, 7, 4, 0)), // 6
                (Mpi, Some(12), kill(7, 0xFFFF)),           // 7
                (Mpi, Some(13), simple_hit(ghost)),         // 8
                (Mpi, Some(13), unit_dead(ghost)),          // 9
                (Ecs, Some(13), part_killed(ghost, 1, 1, 0)), // 10
                (
                    Mpi,
                    Some(13),
                    mpi_to(
                        &unit_object(0, a),
                        id::HIT_CONTEXT,
                        &table(&[(1, u16f(7)), (3, u16f(7))]),
                    ),
                ), // 11: no context stream
                (Mpi, Some(14), compact(16, ghost, 1, &compact_before())), // 12
                end(15),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let refs: Vec<_> = kills(t)
            .iter()
            .map(|k| (resolved(&k.victim).0, resolved(&k.offender).0))
            .collect();
        let ea = Ok(episode(a, 0));
        assert_eq!(
            refs,
            [
                (Err(TargetGap::NoUnit), Err(TargetGap::Unsupported)),
                (Err(TargetGap::Unsupported), Err(TargetGap::Unbound)),
                // Selectors 1 and 2 address the main table too.
                (ea, ea),
                (Err(TargetGap::Ambiguous), Err(TargetGap::NoUnit)),
            ]
        );
        assert_eq!(kills(t)[3].victim.unwrap().owner_slot, None);
        assert_eq!(kills(t)[0].offender.unwrap().raw, 0x07FF);
        let severe = t
            .events
            .iter()
            .find_map(|e| match &e.kind {
                GameplayKind::SevereDamage(d) => Some(d),
                _ => None,
            })
            .unwrap();
        assert_eq!(resolved(&severe.victim).0, Err(TargetGap::AlternateTable));
        assert_eq!(resolved(&severe.offender).0, Err(TargetGap::AlternateTable));
        let not_observed = Err(EntityGap::NotObserved);
        let targets: Vec<_> = t
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                GameplayKind::Hit(h) => Some((h.victim.entity, h.victim.resolved)),
                GameplayKind::UnitDead { target } | GameplayKind::PartKilled { target, .. } => {
                    Some((target.entity, target.resolved))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            targets,
            [
                (ghost, not_observed),
                (ghost, not_observed),
                (ghost, not_observed),
                (a, Ok(episode(a, 0))),
            ]
        );
        assert_eq!(hits(t)[1].detail, None);
        assert!(hits(t)[0].detail.is_some());
        assert_eq!(issue(t, TimelineIssue::HitContextDetail), 1);
        // A snapshot without a live episode is neither compared nor kept.
        assert!(changes(t).is_empty());
        assert_eq!(issue(t, TimelineIssue::DamageWithoutEpisode), 1);
    }
}

/// Parts 0, 1, seek snapshot 2 and successor 3. Vehicle `a` (index 7) is
/// created before the entry and `b` (index 8) after it.
fn seek_parts(format: u32) -> [Vec<u8>; 4] {
    use PacketType::{Ecs, Mpi, StartMarker};
    let (a, b) = (EntityId(60 << 10), EntityId(61 << 10));
    [
        part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![(Ecs, Some(10), create(a, true, 7, 3, 0)), next(1)],
        ),
        part(
            format,
            1,
            SERVER_PLAYER_NO,
            vec![(Mpi, Some(20), status(a, 0)), next(3)],
        ),
        part(
            format,
            2,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(30), owned(3, a)),
                (StartMarker, Some(30), vec![]),
                next(3),
            ],
        ),
        part(
            format,
            3,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(31), kill(7, 0xFFFF)),
                (Mpi, Some(31), simple_hit(a)),
                (Ecs, Some(32), create(b, false, 8, 4, 0)),
                (Mpi, Some(33), kill(8, 0xFFFF)),
                end(34),
            ],
        ),
    ]
}

#[test]
fn seek_entry_references_are_before_entry() {
    let (a, b) = (EntityId(60 << 10), EntityId(61 << 10));
    for format in FORMATS {
        let parts = seek_parts(format);
        let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let options = Options {
            max_timeline_events: 100,
            ..Options::default()
        };
        let seek = reconstruct_from_seek(&rec, 2, options.clone()).unwrap();
        let ordinary = reconstruct(&rec, options).unwrap();
        let victims = |r: &Report| -> Vec<Result<Episode, TargetGap>> {
            kills(timeline(r))
                .iter()
                .map(|k| resolved(&k.victim).0)
                .collect()
        };
        assert_eq!(
            victims(&seek),
            [Err(TargetGap::BeforeEntry), Err(TargetGap::BeforeEntry)]
        );
        let b_episode = ordinary.final_state.entity(b).unwrap().episode;
        assert_eq!(victims(&ordinary), [Ok(episode(a, 0)), Ok(b_episode)]);
        let hit = |r: &Report| hits(timeline(r))[0].victim.resolved;
        assert_eq!(hit(&seek), Err(EntityGap::BeforeEntry));
        assert_eq!(hit(&ordinary), Ok(episode(a, 0)));
    }
}

// ---------------------------------------------------------------------------
// Statistics and accounts.

#[test]
fn statistics_compare_only_snapshots_of_one_account() {
    for format in FORMATS {
        use PacketType::Mpi;
        let snap = |slot, account, team, score, kills| PlayerVars {
            account,
            team,
            score,
            kills_deaths: Some((kills, 0)),
            ..PlayerVars::new(slot)
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (
                    Mpi,
                    Some(10),
                    players(&[snap(3, Some(100), Some(1), Some(0), 0)]),
                ),
                (
                    Mpi,
                    Some(11),
                    players(&[snap(3, Some(100), None, Some(10), 2)]),
                ),
                // Another account at the same slot: a new baseline.
                (
                    Mpi,
                    Some(12),
                    players(&[snap(3, Some(200), Some(2), Some(50), 7)]),
                ),
                (
                    Mpi,
                    Some(13),
                    players(&[snap(3, Some(200), None, Some(50), 8)]),
                ),
                (Mpi, Some(13), players(&[snap(5, None, None, None, 4)])),
                end(14),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        assert_eq!(
            stats(t),
            [
                (1, 3, Stat::Score, 0, 10),
                (1, 3, Stat::Kills, 0, 2),
                (3, 3, Stat::Kills, 7, 8),
            ]
        );
        assert_eq!(issue(t, TimelineIssue::AccountChanged), 1);
        let summary: Vec<_> = t
            .players
            .iter()
            .map(|p| {
                (
                    p.slot.0,
                    p.account_id,
                    p.team,
                    p.displaced,
                    p.stats.get(&Stat::Kills).copied(),
                    p.stats.get(&Stat::Score).copied(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (3, Some(100), Some(1), true, Some(2), Some(10)),
                (3, Some(200), Some(2), false, Some(8), Some(50)),
                (5, None, None, false, Some(4), None),
            ]
        );
    }
}

#[test]
fn results_join_only_unique_positive_accounts() {
    let record = |slot, account, displaced| PlayerRecord {
        slot: PlayerSlot(slot),
        account_id: account,
        name: None,
        team: None,
        stats: BTreeMap::new(),
        observed: BTreeMap::new(),
        since: None,
        occupancy: 0,
        displaced,
    };
    let players = [
        record(3, Some(100), true),
        record(3, Some(200), false),
        record(5, Some(300), false),
        record(6, Some(300), false),
        record(7, None, false),
        record(8, Some(-1), false),
        record(9, Some(0), false),
    ];
    let row = |user_id| ResultRow {
        user_id,
        team: Some(1),
        values: BTreeMap::new(),
    };
    let rows = vec![
        row(Some(200)),
        row(Some(100)),
        row(Some(300)),
        row(Some(0)),
        row(Some(-1)),
        row(None),
        row(Some(999)),
    ];
    let results = FinalResults {
        part: 0,
        is_final: true,
        status: None,
        rows,
        omitted_rows: 0,
    };
    let mut timeline = Timeline::default();
    timeline.players.extend(players);
    let joined: Vec<_> = results
        .join(&timeline)
        .into_iter()
        .map(|p| p.map(|p| &timeline.players[p]))
        .map(|p| p.map(|p| (p.slot.0, p.account_id, p.displaced)))
        .collect();
    assert_eq!(
        joined,
        [
            Some((3, Some(200), false)),
            Some((3, Some(100), true)),
            None,
            None,
            None,
            None,
            None,
        ]
    );
    // A record that was not kept can be another one of any account.
    let issues = &mut timeline.issues;
    issues.insert(TimelineIssue::PlayerRecordOmitted, 1);
    assert_eq!(results.join(&timeline), [None; 7]);
}

#[test]
fn final_results_use_the_last_visited_part_with_results() {
    for format in FORMATS {
        // Ordinary chain 0 -> 1 -> 3. Part 2 is an unvisited seek snapshot.
        // The terminal part has no results.
        let p0 = with_results(
            part(format, 0, SERVER_PLAYER_NO, vec![next(1)]),
            &results_blk(&[("100", &[("team", 1), ("kills", 1)])]),
        );
        let p1 = with_results(
            part(format, 1, SERVER_PLAYER_NO, vec![next(3)]),
            &results_blk(&[
                ("200", &[("team", 2), ("kills", 3)]),
                ("-1", &[("team", 1), ("kills", 0)]),
            ]),
        );
        let p2 = with_results(
            part(
                format,
                2,
                SERVER_PLAYER_NO,
                vec![(PacketType::StartMarker, Some(30), vec![]), next(3)],
            ),
            &results_blk(&[("300", &[("team", 1), ("kills", 9)])]),
        );
        let p3 = part(format, 3, SERVER_PLAYER_NO, vec![end(40)]);
        let parts = [p0, p1, p2, p3];
        let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        assert_eq!(r.completion.visited_parts, [0, 1, 3]);
        let row = |user_id, team, kills| ResultRow {
            user_id,
            team: Some(team),
            values: BTreeMap::from([(Stat::Kills, kills)]),
        };
        assert_eq!(
            r.final_results(&rec).unwrap(),
            Some(FinalResults {
                part: 1,
                is_final: false,
                status: None,
                rows: vec![row(Some(200), 2, 3), row(Some(-1), 1, 0)],
                omitted_rows: 0,
            })
        );
        // Results of the last visited part are not final when the recording
        // continues in a missing part.
        let rec = Recording::open(parts[..2].iter().map(|p| &p[..]), Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        let last = r.final_results(&rec).unwrap().unwrap();
        assert_eq!((last.part, last.is_final), (1, false));
        // The end of the recording carries the final results.
        let terminal = [
            parts[0].clone(),
            with_results(
                part(format, 1, SERVER_PLAYER_NO, vec![end(40)]),
                &results_blk(&[("200", &[("kills", 4)])]),
            ),
        ];
        let rec = Recording::open(terminal.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        let last = r.final_results(&rec).unwrap().unwrap();
        assert_eq!((last.part, last.is_final), (1, true));
        // Damage in earlier results is not noticed, because only the last ones
        // are read.
        let damaged = with_results(part(format, 0, SERVER_PLAYER_NO, vec![next(1)]), &[1]);
        let rec = Recording::open([&damaged[..], &terminal[1]], Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        assert_eq!(r.final_results(&rec).unwrap(), Some(last));
        let rec = Recording::open([&damaged[..]], Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        assert!(r.final_results(&rec).is_err());
        // No visited part with results.
        let bare = [part(format, 0, SERVER_PLAYER_NO, vec![end(1)])];
        let rec = Recording::open(bare.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        assert_eq!(r.final_results(&rec).unwrap(), None);
    }
}

// ---------------------------------------------------------------------------
// Vehicle descriptions and entry subjects.

#[test]
fn vehicles_describe_every_episode_after_its_removal() {
    for format in FORMATS {
        use PacketType::Ecs;
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let update = |model: &[u8]| {
            let model = string(model);
            fields(&[(6, &model, 8 * model.len() as u32)])
        };
        let long = [b'm'; MODEL_MAX_BYTES + 1];
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(b"one"))), // 0
                (Ecs, Some(11), destroy(a)),                                   // 1
                // The same full ID names another vehicle.
                (
                    Ecs,
                    Some(12),
                    create_model(a, false, 7, 4, 0, Some(b"t\xff")),
                ), // 2
                (Ecs, Some(12), create(b, false, 8, -1, 0)), // 3
                (
                    Ecs,
                    Some(13),
                    update_storage(b, update(&long[..MODEL_MAX_BYTES])),
                ), // 4
                end(14),
            ],
        );
        let r = run(std::slice::from_ref(&p0));
        let info = |e: Episode| {
            let v = r.vehicle(e).unwrap();
            assert_eq!(v.episode, e);
            (v.unit_type, v.model.as_deref(), v.owner_slot, v.at.time_ms)
        };
        assert_eq!(r.vehicles.len(), 3);
        assert_eq!(
            info(episode(a, 0)),
            (Some(0), Some(&b"one"[..]), Some(3), 10)
        );
        assert_eq!(
            info(episode(a, 2)),
            (Some(0), Some(&b"t\xff"[..]), Some(4), 12)
        );
        assert_eq!(
            info(episode(b, 3)),
            (Some(0), Some(&long[..MODEL_MAX_BYTES]), Some(-1), 13)
        );
        assert_eq!(r.vehicle(episode(a, 1)), None);
        assert_eq!(episode(EntityId(20 << 10 | 3), 7).to_string(), "20:3@7");

        // An omitted model keeps the previous one, an overlong one clears it.
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(b"one"))),
                (Ecs, Some(10), create_model(b, false, 8, 3, 0, Some(b"two"))),
                (
                    Ecs,
                    Some(11),
                    update_storage(a, fields(&[(13, &5_i32.to_le_bytes(), 32)])),
                ),
                (Ecs, Some(11), update_storage(b, update(&long))),
                end(12),
            ],
        );
        let r = run(std::slice::from_ref(&p0));
        let kept = r.vehicle(episode(a, 0)).unwrap();
        assert_eq!(
            (kept.model.as_deref(), kept.owner_slot),
            (Some(&b"one"[..]), Some(5))
        );
        assert_eq!(r.vehicle(episode(b, 1)).unwrap().model, None);
        assert_eq!(r.coverage.issues[&Issue::ModelTooLong].count, 1);
    }
}

#[test]
fn vehicle_descriptions_beyond_the_limit_are_counted() {
    for format in FORMATS {
        use PacketType::Ecs;
        // One live entity at a time in one ECS slot.
        let mut packets = Vec::new();
        for n in 0..3 {
            let id = EntityId(20 << 10 | (n & 1));
            packets.push((Ecs, Some(10), create(id, n == 0, 7, 3, 0)));
            packets.push((Ecs, Some(10), destroy(id)));
        }
        packets.push(end(11));
        let r = run_with(
            &[part(format, 0, SERVER_PLAYER_NO, packets)],
            Options {
                max_entities: 1,
                ..Options::default()
            },
        );
        assert_eq!(r.vehicles.len(), 1);
        assert_eq!(r.coverage.omitted_vehicles, 2);
        assert_eq!(r.coverage.metrics[&Metric::VehicleIdentified], 3);
    }
}

#[test]
fn a_vehicle_first_observed_dead_has_a_timeline_entry() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(20 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(11), status(a, 2)),
                (Mpi, Some(12), status(a, 2)),
                end(13),
            ],
        );
        let r = run(&[p0]);
        assert_eq!(order(timeline(&r)), [(0, "identified"), (1, "status")]);
        let history: Vec<_> = timeline(&r)
            .player_history(PlayerSlot(3))
            .map(|e| e.time_ms())
            .collect();
        assert_eq!(history, [Some(10), Some(11)]);
    }
}

#[test]
fn entry_subjects_are_distinct_and_exclude_unowned_vehicles() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Ecs, Some(10), create(b, false, 8, -1, 0)),
                (Mpi, Some(11), kill_by(3, 7, 7)),
                (Mpi, Some(12), kill_by(5, 8, 7)),
                (Mpi, Some(13), kill_by(-1, 0xFFFF, 0xFFFF)),
                end(14),
            ],
        );
        let r = run(&[p0]);
        let (a, b) = (episode(a, 0), episode(b, 1));
        let subjects: Vec<(Vec<Episode>, Vec<u16>)> = timeline(&r)
            .events
            .iter()
            .filter(|e| matches!(e.kind, GameplayKind::Kill(_)))
            .map(|e| {
                let slots = e.kind.player_slots().map(|s| s.0).collect();
                (e.kind.episodes().collect(), slots)
            })
            .collect();
        assert_eq!(
            subjects,
            [
                (vec![a], vec![3]),
                (vec![b, a], vec![5, 3]),
                (vec![], vec![]),
            ]
        );
        assert_eq!(timeline(&r).episode_history(a).count(), 3);
    }
}

#[test]
fn a_hit_concerns_its_separate_firing_source() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b, c) = (EntityId(20 << 10), EntityId(21 << 10), EntityId(22 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Ecs, Some(10), create(b, false, 8, 4, 0)),
                (Ecs, Some(10), create(c, false, 9, 5, 0)),
                (Mpi, Some(11), hit(a, 8, 9, 1.0, 1, &[])),
                end(12),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let kind = &t.events.last().unwrap().kind;
        let episodes: Vec<_> = kind.episodes().collect();
        assert_eq!(episodes, [episode(a, 0), episode(b, 1), episode(c, 2)]);
        let slots: Vec<_> = kind.player_slots().map(|s| s.0).collect();
        assert_eq!(slots, [3, 4, 5]);
        assert_eq!(t.episode_history(episode(c, 2)).count(), 2);
        assert_eq!(t.player_history(PlayerSlot(5)).count(), 2);
    }
}

// ---------------------------------------------------------------------------
// HTML report example.

/// The page's embedded JSON without names.
fn page_data(parts: &[Vec<u8>]) -> String {
    page_with(parts, false)
}

fn page_with(parts: &[Vec<u8>], names: bool) -> String {
    let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let report = reconstruct(&rec, page::options(1)).unwrap();
    let mut out = Vec::new();
    page::write(&mut out, &rec, &report, names, page::MAX_BYTES).unwrap();
    let html = String::from_utf8(out).unwrap();
    let (_, data) = html.split_once("id=\"data\">").unwrap();
    data.split_once("</script>").unwrap().0.to_owned()
}

#[test]
fn html_report_embeds_replay_text_as_inert_json() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let hostile = b"</script><img src=x onerror=alert(1)>&\"\\\n\xe2\x80\xae";
        let a = EntityId(20 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(hostile))),
                (Mpi, Some(11), award(3, hostile, 1, 2, 3)),
                (PacketType::Chat, Some(11), chat(hostile, hostile)),
                end(12),
            ],
        );
        let named = page_with(std::slice::from_ref(&p0), true);
        assert!(!named.contains(['<', '>', '&', '\n']) && named.is_ascii());
        // Readable text keeps its characters, except the invisible ones.
        let said = concat!(
            r#"": \u201c",["\u003c/script\u003e\u003cimg src=x onerror=alert(1)\u003e\u0026\u0022"#,
            r#"\u005c\u005cu{a}\u005cu{202e}"],"\u201d""#,
        );
        assert!(named.contains(said), "{named}");
        let data = page_data(&[p0]);
        assert!(!data.contains(['<', '>', '&', '\n']) && data.is_ascii());
        let escaped = concat!(
            r"\u003c/script\u003e\u003cimg src=x onerror=alert(1)\u003e\u0026",
            r"\u005c\u0022\u005c\u005c\u005cn\u005cxe2\u005cx80\u005cxae",
        );
        // The model, and the award in its sentence and its details.
        assert_eq!(data.matches(escaped).count(), 3, "{data}");
    }
}

#[test]
fn html_report_separates_reused_ids_and_locates_states() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(20 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(b"one"))), // 0
                (Mpi, Some(500), status(a, 0)),                                // 1
                (Ecs, Some(1500), destroy(a)),                                 // 2
                (
                    Ecs,
                    Some(1600),
                    create_model(a, false, 7, 4, 0, Some(b"two")),
                ), // 3
                (Mpi, Some(1700), status(a, 2)),                               // 4
                end(2500),
            ],
        );
        let data = page_data(&[p0]);
        assert!(data.contains(
            r#""vehicles":[["20:0@0","one","0 (aircraft)",3],["20:0@3","two","0 (aircraft)",4]]"#
        ));
        // Entries name their own episode and its owner.
        assert!(data.contains(r#"[500,12,0,[[0,0]," has state Alive"],[3],[0],"#));
        assert!(
            data.contains(
                r#"[1500,11,0,["Vehicle removed: ",[0,0],", last state alive"],[3],[0],"#
            )
        );
        assert!(
            data.contains(
                r#"[1700,6,0,[[1,1]," was first observed destroyed, state Dead"],[4],[1],"#
            )
        );
        // Ages are relative to the requested time. There is no state beyond the end.
        assert!(data.contains(r#"[1000,"ObservedPrefix",[1,1,1,0,0,1],[[0,3,["Alive",500],"#));
        assert!(data.contains(r#"[2000,"ObservedPrefix",[1,1,0,1,0,1],[[1,4,["Dead",300],"#));
        assert!(data.contains(r#"[2500,"End of traversal",[1,1,0,1,0,1],[[1,4,["Dead",800],"#));
        assert!(!data.contains("[3000,"));
    }
}

#[test]
fn html_report_marks_incomplete_and_empty_recordings() {
    for format in FORMATS {
        // The recording continues in a part that was not supplied.
        let interim = with_results(
            part(
                format,
                0,
                SERVER_PLAYER_NO,
                vec![
                    (
                        PacketType::Mpi,
                        Some(10),
                        players(&[PlayerVars {
                            account: Some(987_654),
                            kills_deaths: Some((1, 0)),
                            ..PlayerVars::new(3)
                        }]),
                    ),
                    next(1),
                ],
            ),
            &results_blk(&[("987654", &[("kills", 1)]), ("456789", &[("kills", 7)])]),
        );
        let data = page_data(&[interim]);
        assert!(data.contains(r#""warnings":["Incomplete recording"#));
        assert!(data.contains(r#""results":[0,0,2,[[null,["#));
        // Account ids join the results but are never written.
        assert!(!data.contains("987654") && !data.contains("456789"));

        let empty = page_data(&[part(format, 0, SERVER_PLAYER_NO, vec![])]);
        for expected in [
            r#"{"end":null,"#,
            r#""rows":[]"#,
            r#""tracks":[]"#,
            r#""vehicles":[]"#,
            r#""players":[]"#,
            r#""results":null"#,
            r#""snapshots":[[null,"End of traversal","#,
        ] {
            assert!(empty.contains(expected), "{expected} in {empty}");
        }
    }
}

/// Without an index over the accounts, joining the results compares every
/// record, row and record, which does not finish here.
#[test]
fn html_report_bounds_replaced_players_and_result_rows() {
    let format = FORMAT_18C37;
    const ACCOUNTS: i64 = 20_000;
    let mut packets: Vec<Packet> = (1..=ACCOUNTS)
        .map(|account| {
            let player = PlayerVars {
                account: Some(account),
                ..PlayerVars::new(3)
            };
            (PacketType::Mpi, Some(10), players(&[player]))
        })
        .collect();
    packets.push(end(20));
    // The current account twice, then the last replaced ones.
    let ids: Vec<String> = [0]
        .into_iter()
        .chain(0..4_999)
        .map(|i| (ACCOUNTS - i).to_string())
        .collect();
    let rows: Vec<(&str, &[(&str, i32)])> = ids
        .iter()
        .map(|id| (&id[..], &[("kills", 7)][..]))
        .collect();
    let p0 = with_results(
        part(format, 0, SERVER_PLAYER_NO, packets),
        &results_blk(&rows),
    );
    let data = page_data(&[p0]);
    // The current record, the 4,094 replaced ones with a row and the first one.
    let (_, players) = data.split_once(r#""players":["#).unwrap();
    let (players, results) = players.split_once(r#"],"results":"#).unwrap();
    assert_eq!(players.matches("[3,null,").count(), 4_096);
    assert_eq!(players.matches("[3,null,0,").count(), 1);
    assert_eq!(players.matches(",[null,7,").count(), 4_095);
    assert!(players.starts_with("[3,null,1,") && players.contains(",null,null],[3,"));
    assert!(data.contains(r#""15904 replaced player records omitted beyond the report limit.""#));
    // The rows beyond the limit are counted.
    assert!(
        results.starts_with("[0,1,4096,[[null,[null,7,"),
        "{results:.40}"
    );
    assert!(results.contains("]]],904]"), "{results:.200}");
}

/// Listing every slot holder in every world state makes the page grow with
/// their product.
#[test]
fn html_report_size_does_not_multiply_players_and_states() {
    let slots: Vec<_> = (0..1_000)
        .map(|slot| PlayerVars {
            account: Some(i64::from(slot) + 1),
            ..PlayerVars::new(slot)
        })
        .collect();
    let objects = slots.chunks(50).map(players);
    let mut packets: Vec<Packet> = objects.map(|o| (PacketType::Mpi, Some(10), o)).collect();
    packets.push(end(1_000_000));
    let data = page_data(&[part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets)]);
    assert_eq!(data.matches("ObservedPrefix").count(), 1_000);
    assert!(data.contains(r#"[1000,"ObservedPrefix",[0,0,0,0,0,0],[],[],1000]"#));
    assert!(data.len() < 1_000_000, "{}", data.len());
}

/// A recording whose page has every kind of list.
fn page_recording() -> Vec<Vec<u8>> {
    let format = FORMAT_18C37;
    let a = EntityId(20 << 10);
    let player = PlayerVars {
        account: Some(1),
        name: b"Ana",
        owned: Some(a),
        ..PlayerVars::new(3)
    };
    let packets = vec![
        (
            PacketType::Ecs,
            Some(10),
            create_model(a, true, 7, 3, 0, Some(b"one")),
        ),
        (PacketType::Mpi, Some(11), players(&[player])),
        (PacketType::AircraftSmall, Some(12), aircraft(format, 7)),
        (PacketType::AircraftSmall, Some(13), aircraft(format, 7)),
        (PacketType::Mpi, Some(14), award(3, b"x", 1, 1, 1)),
        (PacketType::Chat, Some(15), chat(b"Ana", b"text")),
        end(2_500),
    ];
    vec![part(format, 0, SERVER_PLAYER_NO, packets)]
}

#[test]
fn html_report_is_complete_or_fails_at_its_size_limit() {
    let parts = page_recording();
    let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let report = reconstruct(&rec, page::options(1)).unwrap();
    let write = |max| {
        let mut out = Vec::new();
        let result = page::write(&mut out, &rec, &report, true, max);
        (out, result.map_err(|e| e.to_string()))
    };
    let (page, result) = write(page::MAX_BYTES);
    result.unwrap();
    let exact = write(page.len());
    assert_eq!(exact, (page.clone(), Ok(())));
    // Every limit below the size fails, wherever it falls.
    for max in (0..page.len()).step_by(97).chain([page.len() - 1]) {
        let (out, result) = write(max);
        let error = result.unwrap_err();
        assert!(error.contains(&format!("limit of {max} bytes")), "{error}");
        assert!(out.len() <= max && page.starts_with(&out), "{max}");
    }
}

/// One recorded byte takes 9 bytes in a sentence and 9 in its details, so text
/// within the timeline's limit can exceed that of the page.
#[test]
fn html_report_fails_for_a_recording_that_needs_too_large_a_page() {
    // 4.8 MB of text need 86 MB.
    let award = award(3, &[0xff; 8_000], 1, 1, 1);
    let awards = (0..600).map(|t| (PacketType::Mpi, Some(t), award.clone()));
    let packets: Vec<Packet> = awards.chain([end(600)]).collect();
    let part = part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets);
    let rec = Recording::open([&part[..]], Limits::default()).unwrap();
    let report = reconstruct(&rec, page::options(30)).unwrap();
    assert_eq!(timeline(&report).omitted_events, 0);
    let mut out = Vec::new();
    let result = page::write(&mut out, &rec, &report, false, page::MAX_BYTES);
    let error = result.unwrap_err().to_string();
    assert!(error.contains("limit of 67108864 bytes"), "{error}");
    assert!(out.len() <= page::MAX_BYTES);
}

#[test]
fn html_report_counts_what_the_report_limits_omit() {
    let parts = page_recording();
    let page_of = |parts: &[Vec<u8>], options: Options| {
        let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let report = reconstruct(&rec, options).unwrap();
        let mut out = Vec::new();
        page::write(&mut out, &rec, &report, false, page::MAX_BYTES).unwrap();
        String::from_utf8(out).unwrap()
    };
    let page = |options| page_of(&parts, options);
    let full = page(page::options(1));
    assert!(full.contains(r#""warnings":[]"#) && !full.contains("report limit.\""));
    let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
    let report = reconstruct(&rec, page::options(1)).unwrap();
    let entries = timeline(&report).events.len();
    let capped = page(Options {
        max_timeline_events: 2,
        max_track_points: 1,
        ..page::options(1)
    });
    for warning in [
        format!("\"{} timeline entries omitted", entries - 2),
        "\"1 movement samples omitted".to_owned(),
    ] {
        assert!(capped.contains(&warning), "{warning}");
    }

    // Two vehicles, one after the other, and a missing next part.
    let (a, b) = (EntityId(20 << 10), EntityId(20 << 10 | 1));
    let packets = vec![
        (PacketType::Ecs, Some(10), create(a, true, 7, 3, 0)),
        (PacketType::Ecs, Some(20), destroy(a)),
        (PacketType::Ecs, Some(30), create(b, false, 7, 3, 0)),
        (PacketType::StartMarker, Some(1_000), vec![]),
        next(1),
    ];
    let incomplete = page_of(
        &[part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets)],
        Options {
            max_entities: 1,
            ..page::options(1)
        },
    );
    for warning in [
        "\"1 vehicle descriptions omitted",
        "\"No world state at requested times: IncompleteTail.",
    ] {
        assert!(incomplete.contains(warning), "{warning}");
    }
}

#[test]
fn html_report_states_that_long_recordings_lack_late_world_states() {
    let hours = |n: u32| n * 60 * 60 * 1000;
    let page = |end_ms| page_data(&[part(FORMAT_18C37, 0, SERVER_PLAYER_NO, vec![end(end_ms)])]);
    let warning = r#""No world states after 4 hours, except the final one.""#;
    assert!(!page(hours(4)).contains(warning));
    assert!(page(hours(4) + 1).contains(warning));
}

#[test]
fn html_report_allows_a_state_every_second_of_a_long_battle() {
    // 720,000 states. The largest validated recording needs 1,600,000.
    let units = (0..800_u32).map(|n| create(EntityId((20 + n) << 10), n == 0, 7, 3, 0));
    let mut packets: Vec<Packet> = units.map(|u| (PacketType::Ecs, Some(1), u)).collect();
    packets.push(end(900_000));
    let part = part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets);
    let recording = Recording::open([&part[..]], Limits::default()).unwrap();
    let report = reconstruct(&recording, page::options(1)).unwrap();
    assert!(report.snapshot(900_000).unwrap().state.is_some());
}

#[test]
fn html_report_keeps_every_distinct_usable_sample() {
    for format in FORMATS {
        use PacketType::{AircraftSmall, Ecs, Mpi};
        let a = EntityId(20 << 10);
        let at = |x, z| aircraft_at(format, 7, [x, 2.0, z]);
        let ground = |message, seq, dist, data: &[u8]| ground(format, message, seq, dist, data);
        let (raw, delta) = (motion(), zero_delta(&motion()));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, None, create(a, true, 7, 3, 0)),
                (AircraftSmall, None, at(1.0, 3.0)), // untimed
                (AircraftSmall, Some(100), at(1.0, 3.0)),
                (AircraftSmall, Some(200), at(1.0, 3.0)),
                (AircraftSmall, Some(300), at(1.0, 3.0)),
                (AircraftSmall, Some(400), at(f32::NAN, 3.0)),
                (AircraftSmall, Some(500), at(1.0, 1e30)),
                (AircraftSmall, Some(6000), at(1.26, -3.0)),
                (Mpi, Some(6010), ground(id::GROUND_SYNC, 80, 0, &raw)),
                (Mpi, Some(6020), ground(id::GROUND_SYNC, 81, 1, &delta)),
                (Mpi, Some(6030), ground(id::CLIENT_GROUND_SYNC, 80, 0, &raw)),
                (Mpi, Some(6100), kill(7, 7)),
                (Mpi, Some(6100), kill(7, 7)),
                end(6200),
            ],
        );
        let data = page_data(&[p0]);
        // The inner samples of the standstill are left out. The unusable ones
        // are counted. Flags tell carriers and reconstructed samples apart.
        let track = concat!(
            r#""tracks":[[0,10,8,1,5700,[null,300,5700,10,10,10],"#,
            r#"[10,0,3,27,0,0],[30,0,-60,90,0,0],"000234"]]"#,
        );
        assert!(data.contains(track), "{data}");
        // The identical kill is a repeat of the first, not another row.
        assert_eq!(data.matches("received kill credit").count(), 1);
        assert!(data.contains(r#"[["Kill",6100,11,0,11,0,[12],"#));
    }
}

#[test]
fn html_report_names_the_vehicle_and_player_of_each_moment() {
    for format in FORMATS {
        use PacketType::{Chat, Ecs, Mpi};
        let (a, b, c) = (EntityId(20 << 10), EntityId(21 << 10), EntityId(22 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (
                    Ecs,
                    Some(10),
                    create_model(a, true, 7, 3, 0, Some(b"m/one")),
                ), // 0
                (Ecs, Some(10), create_model(b, false, 8, 4, 0, Some(b"two"))), // 1
                (
                    Mpi,
                    Some(11),
                    players(&[
                        PlayerVars {
                            account: Some(111_222),
                            name: b"Ana@psn",
                            owned: Some(a),
                            ..PlayerVars::new(3)
                        },
                        PlayerVars {
                            account: Some(333_444),
                            name: "Zoë\u{202e}<b>".as_bytes(),
                            owned: Some(b),
                            ..PlayerVars::new(4)
                        },
                    ]),
                ), // 2
                (Mpi, Some(12), respawn(a)),                                    // 3
                (Chat, Some(13), chat(b"Ana@psn", "<i>ß".as_bytes())),          // 4
                (Mpi, Some(14), award(3, b"x", 1, 1, 1)),                       // 5
                (
                    Ecs,
                    Some(20),
                    create_model(c, false, 9, 3, 0, Some(b"three")),
                ), // 6
                (
                    Mpi,
                    Some(21),
                    players(&[PlayerVars {
                        owned: Some(c),
                        ..PlayerVars::new(3)
                    }]),
                ), // 7
                (Mpi, Some(22), award(3, b"y", 1, 1, 1)),                       // 8
                // Credit for a shot of the earlier vehicle.
                (Mpi, Some(23), kill_by(3, 8, 7)),            // 9
                (Mpi, Some(24), kill_by(4, 60, 0xFFFF)),      // 10
                (Mpi, Some(25), respawn(b)),                  // 11
                (Mpi, Some(26), respawn(EntityId(50 << 10))), // 12
                end(30),
            ],
        );
        let named = page_with(std::slice::from_ref(&p0), true);
        // Names count from their first record on. Markers of an account
        // platform are left out and invisible characters are shown.
        for expected in [
            concat!(
                r#""holders":[[3,null],[4,null],[3,"Ana"],"#,
                r#"[4,"Zo\u00eb\u005cu{202e}\u003cb\u003e"]]"#
            ),
            r#"[10,10,1,["Vehicle created: ",[0,0]],[3],[0],"#,
            r#"[11,1,0,[[2,null]," has vehicle ",[null,0]],[3],[0],"#,
            r#"[12,0,0,[[2,null]," spawned in ",[null,0]],[3],[0],"#,
            r#"[13,7,0,[[2,0],": \u201c",["\u003ci\u003e\u00df"],"\u201d"],[3],[0],"#,
            r#"[14,8,0,[[2,0]," received award x"],[3],[0],"#,
            r#"[21,1,0,[[2,null]," changed vehicle from ",[null,0]," to ",[null,2]],[3],[0,2],"#,
            r#"[22,8,0,[[2,2]," received award y"],[3],[2],"#,
            r#"[23,2,0,[[2,0]," received kill credit for ",[3,1]],[3,4],[0,1],"#,
            // The message names no offender, so no vehicle is claimed for it.
            r#"[24,2,0,[[3,null]," received kill credit for ","an unknown vehicle"],[4],[],"#,
            r#"["Victim","Unbound, raw 0x003c",1]"#,
            r#"[25,0,0,[[3,null]," spawned in ",[null,1]],[4],[1],"#,
            concat!(
                r#"[26,17,0,["an unknown vehicle","#,
                r#"" respawned, not established as a player's current vehicle"],[],[],"#
            ),
        ] {
            assert!(named.contains(expected), "{expected} in {named}");
        }

        let hidden = page_data(&[p0]);
        for private in ["Ana", "\\u00eb", "\\u00df", "psn", "111222", "333444"] {
            assert!(!hidden.contains(private), "{private}");
        }
        assert!(hidden.contains(r#"[13,7,0,[[2,0]," sent a chat message"],[3],[0],"#));
        assert!(!named.contains("111222") && !named.contains("psn"));
    }
}

#[test]
fn html_report_never_carries_a_name_or_vehicle_across_identities() {
    for format in FORMATS {
        use PacketType::{Chat, Ecs, Mpi};
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let player = |account, name, owned| {
            players(&[PlayerVars {
                account: Some(account),
                name,
                owned,
                ..PlayerVars::new(3)
            }])
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(11), player(1, b"Ana", Some(a))),
                (Ecs, Some(12), destroy(a)),
                (Mpi, Some(13), award(3, b"x", 1, 1, 1)),
                // The same full ID and unit index name another vehicle.
                (Ecs, Some(14), create(a, false, 7, 4, 0)),
                (Mpi, Some(15), award(3, b"y", 1, 1, 1)),
                (Mpi, Some(16), kill_by(3, 7, 0xFFFF)),
                (Ecs, Some(17), create(b, false, 7, 5, 0)),
                (Mpi, Some(18), kill_by(-1, 7, 0xFFFF)),
                (Mpi, Some(19), player(2, b"Ben", None)),
                (Mpi, Some(20), award(3, b"z", 1, 1, 1)),
                (Chat, Some(21), chat(b"Ana", b"left")),
                (Chat, Some(22), chat(b"", b"none")),
                end(30),
            ],
        );
        let data = page_with(&[p0], true);
        for expected in [
            r#""holders":[[3,null],[3,"Ana"],[4,null],[5,null],[3,"Ben"]]"#,
            r#"[13,8,0,[[1,null]," received award x"],[3],[],"#,
            r#"[15,8,0,[[1,null]," received award y"],[3],[],"#,
            r#"[16,2,0,[[1,null]," received kill credit for ",[2,1]],[3,4],[1],"#,
            r#"[18,2,0,["Kill without a credited player: ","an ambiguous vehicle"],[],[],"#,
            r#"[19,16,0,["Slot 3 is now held by ",[4,null]],[3],[],"#,
            r#"[20,8,0,[[4,null]," received award z"],[3],[],"#,
            // No current player has the sender's name.
            r#"[21,7,0,[["Ana"],": \u201c",["left"],"\u201d"],[],[],"#,
            r#"[22,7,0,["A sender without a name",": \u201c",["none"],"\u201d"],[],[],"#,
            r#"[["Player","no single player with the sender's name",1],["Sender","Ana",0],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_keeps_the_recorded_offender_vehicle_after_a_change() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b, c) = (EntityId(20 << 10), EntityId(21 << 10), EntityId(22 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(b"one"))),
                (Ecs, Some(10), create_model(b, false, 8, 4, 0, Some(b"two"))),
                (Mpi, Some(11), owned(3, a)),
                (
                    Ecs,
                    Some(12),
                    create_model(c, false, 9, 3, 0, Some(b"three")),
                ),
                (Mpi, Some(13), owned(3, c)),
                (Mpi, Some(14), kill_from(3, 8, 0xFFFF, b"one")),
                (Mpi, Some(15), damage_from(3, 8, 0xFFFF, b"one")),
                // The offender unit belongs to another slot than the credit.
                (Mpi, Some(16), kill_from(3, 8, 8, b"two")),
                end(20),
            ],
        );
        let r = run(std::slice::from_ref(&p0));
        let notice = timeline(&r).events.iter().find_map(|e| match &e.kind {
            GameplayKind::SevereDamage(d) => d.offender_vehicle.as_deref(),
            _ => None,
        });
        assert_eq!(notice, Some(&b"one"[..]));
        let data = page_data(&[p0]);
        for expected in [
            concat!(
                r#"[14,2,0,[[0,null]," received kill credit for ",[1,1],"#,
                r#"", recorded offender vehicle one"],[3,4],[1],"#
            ),
            concat!(
                r#"[15,4,0,["Severe damage notice: ",[0,null]," against ",[1,1],"#,
                r#"", recorded offender vehicle one"],[3,4],[1],"#
            ),
            concat!(
                r#"[16,2,0,[[0,null]," received kill credit for ",[1,1],"#,
                r#"", recorded offender ",[1,1]],[3,4],[1],"#
            ),
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_gives_a_new_account_no_vehicle_of_the_previous_one() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let player = |account, name, owned| {
            players(&[PlayerVars {
                account: Some(account),
                name,
                owned,
                ..PlayerVars::new(3)
            }])
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Ecs, Some(10), create(b, false, 8, 3, 0)),
                (Mpi, Some(11), player(1, b"Ana", Some(a))),
                (Mpi, Some(12), player(2, b"Ben", None)),
                (Mpi, Some(13), award(3, b"x", 1, 1, 1)),
                (Mpi, Some(14), owned(3, b)),
                // Unchanged, but the first reference of this account.
                (Mpi, Some(15), player(4, b"Cem", Some(b))),
                (Mpi, Some(16), player(4, b"Cem", Some(b))),
                end(20),
            ],
        );
        let data = page_with(&[p0], true);
        for expected in [
            r#""holders":[[3,null],[3,"Ana"],[3,"Ben"],[3,"Cem"]]"#,
            r#"[11,1,0,[[1,null]," has vehicle ",[null,0]],[3],[0],"#,
            r#"[13,8,0,[[2,null]," received award x"],[3],[],"#,
            r#"[14,1,0,[[2,null]," has vehicle ",[null,1]],[3],[1],"#,
            r#"[15,1,0,[[3,null]," has vehicle ",[null,1]],[3],[1],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
        assert!(!data.contains("changed vehicle from"));
        assert!(!data.contains("[16,1,"));
    }
}

#[test]
fn html_report_gives_a_new_account_no_pending_reference() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let player = |account, name, owned| {
            players(&[PlayerVars {
                account: Some(account),
                name,
                owned,
                ..PlayerVars::new(3)
            }])
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 4, 0)),
                (Mpi, Some(11), player(1, b"Ana", Some(b))),
                (Mpi, Some(12), player(2, b"Ben", None)),
                (Ecs, Some(13), create(b, false, 8, 3, 0)),
                (Mpi, Some(14), award(3, b"x", 1, 1, 1)),
                (Mpi, Some(15), owned(3, b)),
                end(20),
            ],
        );
        let data = page_with(&[p0], true);
        for expected in [
            r#"[11,1,0,[[1,null]," refers to a vehicle that is not live at this point"],[3],[],"#,
            r#"[13,1,1,["A reference by the previous holder of slot 3 names ",[null,1]],[3],[1],"#,
            r#"[14,8,0,[[2,null]," received award x"],[3],[],"#,
            r#"[15,1,0,[[2,null]," has vehicle ",[null,1]],[3],[1],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_tells_a_vehicle_that_is_identified_after_its_reference() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b, c) = (EntityId(20 << 10), EntityId(21 << 10), EntityId(22 << 10));
        // A storage of one unreadable component: the entity is no vehicle yet.
        let mut unreadable = create(b, false, 8, 3, 0);
        let storage = unreadable.len() - fields(&[(14, &[0x80], 1)]).bytes.len();
        unreadable[storage..].fill(0xff);
        let storage = fields(&[
            (0, &8_u32.to_le_bytes(), 32),
            (13, &3_i32.to_le_bytes(), 32),
            (14, &[0x80], 1),
        ]);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(11), owned(3, a)),
                (Ecs, Some(12), unreadable),
                (Mpi, Some(13), owned(3, b)),
                (Ecs, Some(14), update_storage(b, storage)),
                (Ecs, Some(15), create(c, false, 9, 3, 0)),
                (Mpi, Some(16), owned(3, c)),
                end(20),
            ],
        );
        let data = page_data(&[p0]);
        for expected in [
            r#"[14,1,1,[[0,null]," changed vehicle from ",[null,0]," to ",[null,1]],[3],[0,1],"#,
            r#"[16,1,0,[[0,null]," changed vehicle from ",[null,1]," to ",[null,2]],[3],[1,2],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_merges_only_awards_of_one_player_in_one_vehicle() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, later) = (EntityId(20 << 10), EntityId(21 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(11), owned(3, a)),
                (Mpi, Some(20), award(3, b"v", 1, 1, 1)),
                (Mpi, Some(20), award(3, b"w", 1, 1, 1)),
                // Told where its vehicle is created. It ends the previous one.
                (Mpi, Some(20), owned(3, later)),
                (Mpi, Some(20), award(3, b"x", 1, 1, 1)),
                (Mpi, Some(20), award(-1, b"y", 1, 1, 1)),
                (Mpi, Some(20), award(-1, b"z", 1, 1, 1)),
                (Ecs, Some(21), create(later, false, 8, 3, 0)),
                end(30),
            ],
        );
        let data = page_data(&[p0]);
        for expected in [
            r#"[20,8,0,[[0,0]," received awards v, w"],[3],[0],"#,
            r#"[20,8,0,[[0,null]," received award x"],[3],[],"#,
            r#"[20,8,0,["An unknown player"," received award y"],[],[],"#,
            r#"[20,8,0,["An unknown player"," received award z"],[],[],"#,
            r#"[21,1,1,[[0,null]," changed vehicle from ",[null,0]," to ",[null,1]],[3],[0,1],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_uses_the_owner_claim_of_each_position() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let (a, b) = (EntityId(20 << 10), EntityId(21 << 10));
        let claim = |id, owner: i32| update_storage(id, fields(&[(13, &owner.to_le_bytes(), 32)]));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(11), owned(3, a)),
                (Ecs, Some(12), create(b, false, 8, -1, 0)),
                (Mpi, Some(13), owned(4, b)),
                (Mpi, Some(14), respawn(b)),
                // The claim that confirms the reference comes later.
                (Ecs, Some(15), claim(b, 4)),
                (Mpi, Some(16), respawn(b)),
                // A later claim does not change what held before.
                (Ecs, Some(17), claim(a, -1)),
                (Mpi, Some(18), award(3, b"x", 1, 1, 1)),
                end(20),
            ],
        );
        let r = run(std::slice::from_ref(&p0));
        let claims = timeline(&r).events.iter().filter_map(|e| match e.kind {
            GameplayKind::Lifecycle {
                event: EventKind::OwnerClaimChanged { episode, .. },
                owner_slot,
            } => Some((e.time_ms(), episode, owner_slot)),
            _ => None,
        });
        // Not listed for the claims that come with the identification.
        assert_eq!(
            claims.collect::<Vec<_>>(),
            [
                (Some(15), episode(b, 2), Some(4)),
                (Some(17), episode(a, 0), Some(-1))
            ]
        );
        let data = page_data(&[p0]);
        for expected in [
            r#"[11,1,0,[[0,null]," has vehicle ",[null,0]],[3],[0],"#,
            concat!(
                r#"[13,1,0,[[1,null]," refers to a vehicle without a matching owner claim: ","#,
                r#"[null,1]],[4],[1],"#
            ),
            concat!(
                r#"[14,17,0,[[null,1],"#,
                r#"" respawned, not established as a player's current vehicle"],[],[1],"#
            ),
            r#"[15,1,1,[[1,null]," has vehicle ",[null,1]],[4],[1],"#,
            r#"[16,0,0,[[1,null]," spawned in ",[null,1]],[4],[1],"#,
            r#"[17,12,1,["Owner claim of ",[null,0]," names ","no player"],[],[0],"#,
            r#"[18,8,0,[[0,null]," received award x"],[3],[],"#,
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_pairs_only_unambiguous_copies_of_a_hit() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let graded = |hp| [Hp::Damaged(Some(hp), Some(0))];
        let exact = |hp| [ClientHp::Damaged(Some(hp), Some(0))];
        let p0 = part(
            format,
            0,
            3,
            vec![
                (Ecs, Some(10), create(V, true, 7, 3, 0)), // 0
                (
                    Mpi,
                    Some(11),
                    client_hit(V, 1, 1.0, 9, &exact(0x4000), false),
                ), // 1
                (
                    Mpi,
                    Some(11),
                    client_hit(V, 1, 1.0, 9, &exact(0x8000), false),
                ), // 2
                (
                    Mpi,
                    Some(11),
                    hit(V, 0xFFFF, 0xFFFF, 1.0, 9, &graded(0x8000)),
                ), // 3
                (
                    Mpi,
                    Some(11),
                    hit(V, 0xFFFF, 0xFFFF, 1.0, 9, &graded(0x4000)),
                ), // 4
                // A repeat of the copy comes before the hit.
                (
                    Mpi,
                    Some(12),
                    client_hit(V, 1, 2.0, 9, &exact(0x4000), false),
                ), // 5
                (
                    Mpi,
                    Some(12),
                    client_hit(V, 1, 2.0, 9, &exact(0x4000), false),
                ), // 6
                (
                    Mpi,
                    Some(12),
                    hit(V, 0xFFFF, 0xFFFF, 2.0, 9, &graded(0x4000)),
                ), // 7
                end(16),
            ],
        );
        let data = page_data(&[p0]);
        let at = |ms: u32| data.matches(&format!("[{ms},3,0,[[0,0],")).count();
        assert_eq!((at(11), at(12)), (4, 1), "{data}");
        assert!(data.contains(r#"["Client hit",12,5,0,5,0,[6],"#), "{data}");
    }
}

#[test]
fn html_report_names_the_holder_at_each_world_state() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(20 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (
                    Mpi,
                    Some(1500),
                    players(&[PlayerVars {
                        account: Some(1),
                        name: b"Ana",
                        ..PlayerVars::new(3)
                    }]),
                ),
                end(2500),
            ],
        );
        let data = page_with(&[p0], true);
        assert!(data.contains(r#""holders":[[3,null],[3,"Ana"]]"#));
        let (_, snapshots) = data.split_once(r#""snapshots":"#).unwrap();
        let (first, second) = snapshots.split_once("[2000,").unwrap();
        assert!(first.ends_with("[],1],"), "{first}");
        assert!(second.contains("[],2],[2500,"), "{second}");
    }
}

#[test]
fn html_report_summarizes_a_large_row_once() {
    // Rebuilding the sentence for each entry would take minutes.
    let awards = 20_000;
    let mut packets = vec![(PacketType::Ecs, Some(10), create(V, true, 7, 3, 0))];
    packets.extend((0..awards).map(|n| (PacketType::Mpi, Some(11), award(3, b"key", 1, 1, n))));
    packets.push(end(12));
    let data = page_data(&[part(FORMATS[0], 0, SERVER_PLAYER_NO, packets)]);
    let expected = format!(" received awards {}\"", ["key"; 20_000].join(", "));
    assert_eq!(data.matches(&expected).count(), 1);
}

#[test]
fn html_report_tells_exact_hp_grades_and_notices_apart() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let graded = [Hp::Damaged(Some(0x8000), Some(0)), Hp::Unchanged];
        let exact = [
            ClientHp::Damaged(Some(0x8000), Some(0)),
            ClientHp::Unchanged,
        ];
        let p0 = part(
            format,
            0,
            3,
            vec![
                (Ecs, Some(10), create(V, true, 7, 3, 0)),  // 0
                (Ecs, Some(10), create(W, false, 8, 4, 0)), // 1
                (Mpi, Some(11), client_hit(V, 1, 61.5, 9, &exact, false)), // 2
                (Mpi, Some(11), hit(V, 8, 8, 61.5, 9, &graded)), // 3
                (Mpi, Some(11), hit(V, 8, 8, 61.5, 9, &graded)), // 4
                (Mpi, Some(11), hit(V, 8, 8, 61.5, 10, &graded)), // 5
                (Mpi, Some(12), hit(V, 0xFFFF, 0xFFFF, 62.0, 11, &[])), // 6
                (Mpi, Some(13), damage(id::CRITICAL_DAMAGE, 7, 8)), // 7
                (Mpi, Some(14), compact(16, V, 1, &compact_before())), // 8
                (Mpi, Some(15), compact(16, V, 1, &compact_after())), // 9
                end(16),
            ],
        );
        let data = page_data(&[p0]);
        for expected in [
            // The client's copy joins its hit context by recipient, projectile
            // and mission time. Another projectile at the same time does not.
            concat!(
                r#"[11,3,0,[[1,1]," hit ",[0,0],", exact HP: 1 of 2 parts lowered, 1 to zero"],"#,
                r#"[3,4],[0,1],[["Hit",11,3,0,3,0,[4],"#
            ),
            r#"["Client hit",11,2,0,2,0,[],"#,
            r#"["Exact HP before and after","part 0: 50.00 % (32768) to 0.00 % (0)",0]"#,
            r#"["HP before, HP grade after","part 0: 50.00 % (32768) to grade 0 (0.0 to 0.0 %)",0]"#,
            r#"[11,3,0,[[1,1]," hit ",[0,0],", HP grades: 1 of 2 parts lowered, 1 to zero"],"#,
            r#"[12,3,0,[[0,0]," was hit by an unknown vehicle",", HP grades: no part lowered"],"#,
            r#"[13,4,0,["Critical damage notice: ",[1,1]," against ",[0,0]],[3,4],[0,1],"#,
            r#"["HP","not part of this notice",0]"#,
            r#"[15,5,1,[[0,0],": HP grades of 7 parts, 2 lowered, 2 raised, 1 to zero"],[3],[0],"#,
            "part 0: 100.00 % (65535) to grade 14 (87.5 to 93.7 %); ",
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
        assert_eq!(data.matches("exact HP: ").count(), 1);
    }
}

#[test]
fn names_chat_respawns_and_part_changes_are_timeline_entries() {
    use wrpl_reconstruct::timeline::PartChange;
    use wrpl_reconstruct::wrpl::damage_model::{HpGrade, PartHp};
    for format in FORMATS {
        use PacketType::{Chat, Ecs, Mpi};
        let named = |account, name| {
            players(&[PlayerVars {
                account: Some(account),
                name,
                ..PlayerVars::new(3)
            }])
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(V, true, 7, 3, 0)),
                (Mpi, Some(11), named(1, b"one")),
                (Mpi, Some(12), named(1, b"one")),
                (Mpi, Some(13), named(1, b"\xff")),
                (Mpi, Some(14), named(2, b"\xff")),
                (Mpi, Some(15), respawn(V)),
                (Chat, Some(16), chat(b"one", b"hi\0")),
                (Chat, Some(17), vec![0x7f]),
                (Mpi, Some(18), hit(V, 0xFFFF, 0xFFFF, 1.0, 1, &hit_parts())),
                end(19),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let names: Vec<_> = t
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                GameplayKind::PlayerIdentified {
                    slot,
                    name,
                    replaced,
                } => Some((e.time_ms(), slot.0, &name[..], *replaced)),
                _ => None,
            })
            .collect();
        assert_eq!(
            names,
            [
                (Some(11), 3, &b"one"[..], false),
                (Some(13), 3, b"\xff", false),
                (Some(14), 3, b"\xff", true),
            ]
        );
        let records: Vec<_> = t.players.iter().map(|p| p.name.as_deref()).collect();
        assert_eq!(records, [Some(&b"\xff"[..]), Some(b"\xff")]);
        let spawned = t.events.iter().find_map(|e| match e.kind {
            GameplayKind::UnitRespawned(r) => Some(r),
            _ => None,
        });
        let spawned = spawned.unwrap();
        assert_eq!(spawned.target.resolved, Ok(episode(V, 0)));
        assert_eq!(spawned.target.owner_slot, Some(3));
        assert_eq!(
            (spawned.position, spawned.in_air, spawned.spawn_base),
            (Some([1.0, 2.0, 3.0]), Some(true), Some(4))
        );
        let said = t.events.iter().find_map(|e| match &e.kind {
            GameplayKind::Chat(c) => Some((e.kind.player_slots().count(), c)),
            _ => None,
        });
        let (slots, said) = said.unwrap();
        assert_eq!(
            (&said.sender[..], &said.text[..]),
            (&b"one"[..], &b"hi\0"[..])
        );
        // A sender name is no player reference.
        assert_eq!(slots, 0);
        assert_eq!(issue(t, TimelineIssue::ChatDecode), 1);
        let change = |part, before, after| PartChange {
            part,
            before: PartHp::Exact(before),
            after: PartHp::Graded(HpGrade::new(after).unwrap()),
        };
        assert_eq!(
            hits(t)[0].parts[..],
            [change(1, 0x5800, 4), change(2, 0x0800, 0)]
        );
    }
}

/// The respawn message of a new vehicle can precede the reference to it.
#[test]
fn html_report_tells_a_spawn_that_the_next_reference_confirms() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let [a, b, c] = [20, 21, 22].map(|i: u32| EntityId(i << 10));
        let player = |account, owned| {
            players(&[PlayerVars {
                account: Some(account),
                owned,
                ..PlayerVars::new(3)
            }])
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create_model(a, true, 7, 3, 0, Some(b"one"))), // 0
                (Mpi, Some(11), player(1, Some(a))),                           // 1
                (Ecs, Some(20), create_model(b, false, 8, 3, 0, Some(b"two"))), // 2
                (
                    Ecs,
                    Some(20),
                    create_model(c, false, 9, 3, 0, Some(b"drone")),
                ), // 3
                // No reference ever names this one.
                (Mpi, Some(21), respawn(c)),         // 4
                (Mpi, Some(22), respawn(b)),         // 5
                (Mpi, Some(23), player(1, Some(b))), // 6
                // The next reference belongs to another account.
                (Mpi, Some(30), respawn(a)),         // 7
                (Mpi, Some(31), player(2, Some(a))), // 8
                end(40),
            ],
        );
        let data = page_data(&[p0]);
        let other = " respawned, not established as a player's current vehicle";
        for expected in [
            format!(r#"[21,17,0,[[1,2],"{other}"],[3],[2],"#),
            r#"[22,0,0,[[1,null]," spawned in ",[null,1]],[3],[1],"#.to_owned(),
            r#"["Player's vehicle","named by the owner's next reference, packet 6",0]"#.to_owned(),
            format!(r#"[30,17,0,[[1,0],"{other}"],[3],[0],"#),
        ] {
            assert!(data.contains(&expected), "{expected} in {data}");
        }
        assert_eq!(data.matches("next reference, packet").count(), 1);
    }
}

/// Each kind counts its own population. Copies, lives and vehicles are apart.
#[test]
fn html_report_counts_messages_lives_and_vehicles_apart() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let [a, b, c, d, e] = [20, 21, 22, 23, 24].map(|i: u32| EntityId(i << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Ecs, Some(10), create(b, false, 8, -1, 4)),
                (
                    Ecs,
                    Some(10),
                    create_model(c, false, 9, 4, 0, Some(b"dummy_plane")),
                ),
                (Ecs, Some(10), create(d, false, 10, 4, 0)),
                (Mpi, Some(11), owned(3, a)),
                (PacketType::ReplayHeaderInfo, Some(12), class_sync()),
                (Mpi, Some(12), respawn(a)),
                (Mpi, Some(13), status(a, 0)),
                (Mpi, Some(13), status(b, 0)),
                (Mpi, Some(13), status(c, 0)),
                // Two copies of one hit.
                (Mpi, Some(20), hit(a, 8, 8, 1.0, 1, &hit_parts())),
                (Mpi, Some(20), hit(a, 8, 8, 1.0, 1, &hit_parts())),
                (Ecs, Some(20), part_killed(a, 1, 2, 0)),
                (Ecs, Some(21), part_killed(a, 1, 2, 0)),
                (Ecs, Some(21), part_restored(a, 1, 2, 1.0)),
                (Ecs, Some(22), part_killed(a, 1, 2, 0)),
                (Mpi, Some(22), kill_by(4, 7, 0xFFFF)),
                (Mpi, Some(22), unit_dead(a)),
                (Mpi, Some(22), status(a, 2)),
                (Mpi, Some(30), unit_dead(a)),
                // The same vehicle again: a new life.
                (Mpi, Some(40), status(a, 0)),
                (Mpi, Some(40), respawn(a)),
                (Mpi, Some(50), kill_by(-1, 7, 0xFFFF)),
                (Mpi, Some(50), unit_dead(a)),
                (Mpi, Some(51), status(a, 3)),
                // Deaths without a Kill message.
                (Mpi, Some(60), status(b, 2)),
                (Mpi, Some(61), status(d, 2)),
                (Ecs, Some(70), destroy(c)),
                // A respawn message before the vehicle exists.
                (Mpi, Some(80), respawn(e)),
                (Ecs, Some(80), create(e, false, 11, -1, 4)),
                end(90),
            ],
        );
        let data = page_data(&[p0]);
        for expected in [
            concat!(
                r#"[0,"Vehicle identified",2,5,0,5,[[[1,"of a player slot and named by its reference"],"#,
                r#"[1,"of a player slot, model dummy_plane"],"#,
                r#"[1,"of a player slot, never named by its reference"],[2,"without an owner"]]],"#
            ),
            concat!(
                r#"[0,"State observed",1,8,0,4,[[[3,"first state, alive"],[1,"first state, dead"],"#,
                r#"[3,"to dead"],[1,"to alive"]]],"#
            ),
            concat!(
                r#"[0,"Vehicle died",2,3,0,2,[[[2,"with a Kill message in that life"],"#,
                r#"[1,"without one, vehicle without an owner"]]],"#
            ),
            r#"[0,"First observed dead",1,1,0,1,[[[1,"without one, vehicle of a player slot"]]],"#,
            r#"[0,"Vehicle revived",2,1,0,1,[[[1,"with a respawn message at that time"]]],"#,
            r#"[0,"Vehicle removed",1,1,0,1,[[[1,"last state alive, no respawn message"]]],"#,
            concat!(
                r#"[1,"Unit respawned",0,3,0,1,[[[2,"of a vehicle that its owner's reference names"],"#,
                r#"[1,"of a vehicle that is created later"]]],"#
            ),
            concat!(
                r#"[2,"Kill",0,2,0,1,[[[2,"of a vehicle that a player's reference named"]],"#,
                r#"[[1,"with a credited player"],[1,"without one"]]],"#
            ),
            concat!(
                r#"[2,"Unit dead notice",0,3,0,1,[[[2,"first in the vehicle's life"],"#,
                r#"[1,"further in the same life"]]],"#
            ),
            r#"[2,"Hit",0,2,1,1,[[[1,"with lowered parts"]]],"#,
            concat!(
                r#"[3,"Part killed",0,3,0,1,[[[2,"first for the part in this life"],"#,
                r#"[1,"again without a restore between"]]],"#
            ),
        ] {
            assert!(data.contains(expected), "{expected} in {data}");
        }
    }
}

#[test]
fn html_report_shows_the_owner_claim_of_each_state() {
    for format in FORMATS {
        use PacketType::Ecs;
        let a = EntityId(20 << 10);
        let owner = fields(&[(13, &5_i32.to_le_bytes(), 32)]);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Ecs, Some(1500), update_storage(a, owner)),
                end(2500),
            ],
        );
        let data = page_data(&[p0]);
        assert!(data.contains(r#"[1000,"ObservedPrefix",[1,1,0,0,1,1],[[0,3,null,"#));
        assert!(data.contains(r#"[2000,"ObservedPrefix",[1,1,0,0,1,1],[[0,5,null,"#));
    }
}

#[test]
fn html_report_distinguishes_a_regressed_clock_from_a_missing_part() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(20 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(a, true, 7, 3, 0)),
                (Mpi, Some(3000), status(a, 0)),
                (Mpi, Some(500), status(a, 2)),
                end(1000),
            ],
        );
        let rec = Recording::open([&p0[..]], Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        assert!(r.reached_end() && !r.is_clean());
        let data = page_data(&[p0]);
        assert!(data.contains(r#"{"end":3000,"#));
        assert!(data.contains("The packet clock goes backwards."));
        assert!(!data.contains("Incomplete recording"));
        assert!(data.contains(r#"[[0,3,["Dead",-1],"#), "{data}");
    }
}

// ---------------------------------------------------------------------------
// Repeats.

#[test]
fn identical_messages_at_one_clock_are_marked_as_repeats() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi, ReplayHeaderInfo};
        let (a, b) = (EntityId(70 << 10), EntityId(71 << 10));
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, None, kill(7, 0xFFFF)),               // 0: untimed
                (Mpi, None, kill(7, 0xFFFF)),               // 1: untimed
                (Mpi, Some(0), kill(7, 0xFFFF)),            // 2: explicit 0
                (Ecs, Some(10), create(a, true, 7, 3, 0)),  // 3
                (Ecs, Some(10), create(b, false, 8, 3, 0)), // 4
                (ReplayHeaderInfo, Some(10), class_sync()), // 5
                (Mpi, Some(20), kill(7, 0xFFFF)),           // 6
                (Mpi, Some(20), kill(7, 0xFFFF)),           // 7
                (Mpi, None, kill(7, 0xFFFF)),               // 8: inherits 20
                (Mpi, Some(20), kill_by(4, 7, 0xFFFF)),     // 9: other credit
                (Mpi, Some(20), simple_hit(a)),             // 10
                (Mpi, Some(20), simple_hit(b)),             // 11: other recipient
                (Mpi, Some(20), simple_hit(a)),             // 12
                (Ecs, Some(20), part_killed(a, 1, 2, 0)),   // 13
                (Ecs, Some(20), part_killed(a, 1, 2, 0)),   // 14
                (Ecs, Some(20), part_killed(a, 1, 2, 9)),   // 15: unexposed word
                (Mpi, Some(21), kill(7, 0xFFFF)),           // 16: other clock
                (Mpi, Some(21), simple_hit(a)),             // 17
                next(1),
            ],
        );
        let p1 = part(
            format,
            1,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, None, kill(7, 0xFFFF)), // 19: part-initial default
                (Mpi, None, kill(7, 0xFFFF)), // 20
                end(22),
            ],
        );
        let r = run(&[p0, p1]);
        let t = timeline(&r);
        let repeats: Vec<_> = t
            .events
            .iter()
            .filter(|e| !matches!(e.kind, GameplayKind::Lifecycle { .. }))
            .map(|e| (e.at.stream_packet_index, e.repeat_of))
            .collect();
        assert_eq!(
            repeats,
            [
                (0, None),
                (1, None),
                (2, None),
                (6, None),
                (7, Some(6)),
                (8, Some(6)),
                (9, None),
                (10, None),
                (11, None),
                (12, Some(10)),
                (13, None),
                (14, Some(13)),
                (15, None),
                (16, None),
                (17, None),
                (19, None),
                (20, None),
            ]
        );
        let origin = |i: u64| {
            t.events
                .iter()
                .find(|e| e.at.stream_packet_index == i)
                .unwrap()
                .at
                .timestamp_origin
        };
        assert_eq!(origin(1), TimestampOrigin::InitialPartDefault);
        assert_eq!(origin(20), TimestampOrigin::InitialPartDefault);
        assert_eq!(origin(8), TimestampOrigin::InheritedInPart);
    }
}

// ---------------------------------------------------------------------------
// Damage.

#[test]
fn compact_snapshots_compare_within_one_comparable_baseline() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let e = EntityId(80 << 10);
        let six = |parts: Vec<Option<(u8, u8)>>| parts[..6].to_vec();
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(e, true, 7, 3, 0)),             // 0
                (Mpi, Some(11), compact(16, e, 1, &compact_before())), // 1
                (Mpi, Some(12), compact(16, e, 1, &compact_after())),  // 2
                (Mpi, Some(12), compact(17, e, 1, &compact_after())),  // 3
                (Mpi, Some(13), compact(16, e, 2, &compact_after())),  // 4
                (Mpi, Some(14), compact(17, e, 2, &compact_before())), // 5
                (Mpi, Some(15), compact(16, e, 2, &six(compact_before()))), // 6
                (Mpi, Some(16), compact(16, e, 2, &six(compact_after()))), // 7
                (Ecs, Some(17), destroy(e)),                           // 8
                (Ecs, Some(18), create(e, false, 7, 3, 0)),            // 9
                (Mpi, Some(19), compact(16, e, 2, &six(compact_before()))), // 10
                (Mpi, Some(20), compact(16, e, 2, &six(compact_after()))), // 11
                end(21),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let counts: Vec<_> = changes(t)
            .iter()
            .map(|(i, d)| {
                (
                    *i,
                    d.unit_version,
                    d.part_count,
                    d.lowered,
                    d.raised,
                    d.zeroed,
                    d.left_zero,
                    d.state_changed,
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                (2, 1, 7, 2, 2, 1, 1, 1),
                (5, 2, 7, 2, 2, 1, 1, 1),
                (7, 2, 6, 2, 2, 1, 1, 1),
                (11, 2, 6, 2, 2, 1, 1, 1),
            ]
        );
        // Version change (4) and part-count change (6) reset the baseline; a
        // new episode starts one without a reset.
        assert_eq!(issue(t, TimelineIssue::DamageBaselineReset), 2);
        let targets: Vec<_> = changes(t)
            .iter()
            .map(|(_, d)| (d.target.entity, d.target.resolved, d.target.owner_slot))
            .collect();
        assert_eq!(targets[0], (e, Ok(episode(e, 0)), Some(3)));
        assert_eq!(targets[3], (e, Ok(episode(e, 9)), Some(3)));
        assert!(
            t.events
                .iter()
                .filter(|e| matches!(e.kind, GameplayKind::DamageChanged(_)))
                .all(|e| e.provenance == Provenance::Reconstructed && e.repeat_of.is_none())
        );
    }
}

#[test]
fn hit_detail_compares_exact_pre_hit_hp_with_the_post_hit_grade() {
    for format in FORMATS {
        let parts = every_kind(format);
        let r = run(&parts);
        let detail = hits(timeline(&r))[0].detail.unwrap();
        assert_eq!(detail.mission_seconds, 12.0);
        assert_eq!(detail.projectile_uid, 99);
        assert_eq!(detail.part_count, 8);
        assert_eq!((detail.parts_reduced, detail.parts_zeroed), (2, 1));
        assert_eq!(issue(timeline(&r), TimelineIssue::HitContextDetail), 0);
    }
}

#[test]
fn hit_detail_skips_and_counts_a_grade_above_fifteen() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let parts = [
            Hp::Damaged(Some(0x8000), Some(16)), // no such grade: skipped
            Hp::Damaged(Some(0x8000), Some(2)),  // reduced
        ];
        let packets = vec![
            (Ecs, Some(10), create(V, true, 7, 3, 0)),
            (Mpi, Some(11), hit(V, 0xFFFF, 0xFFFF, 1.0, 5, &parts)),
            end(12),
        ];
        let r = run(&[part(format, 0, SERVER_PLAYER_NO, packets)]);
        let t = timeline(&r);
        let detail = hits(t)[0].detail.unwrap();
        assert_eq!((detail.part_count, detail.parts_reduced), (2, 1));
        assert_eq!(issue(t, TimelineIssue::HitContextDetail), 1);
    }
}

// ---------------------------------------------------------------------------
// Limits.

#[test]
fn enabling_the_timeline_does_not_fail_a_successful_reconstruction() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let a = EntityId(90 << 10);
        let mut packets = vec![(Ecs, Some(10), create(a, true, 7, 3, 0))];
        // Snapshots for three IDs that were never created in the recording.
        for index in 91..94 {
            let ghost = EntityId(index << 10);
            packets.push((Mpi, Some(11), compact(16, ghost, 1, &compact_before())));
        }
        // A different second snapshot of one of them is not compared either.
        packets.push((
            Mpi,
            Some(11),
            compact(16, EntityId(91 << 10), 1, &compact_after()),
        ));
        packets.push(end(12));
        let parts = [part(format, 0, SERVER_PLAYER_NO, packets)];
        let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let options = Options {
            max_entities: 2,
            ..Options::default()
        };
        let plain = reconstruct(&rec, options.clone()).unwrap();
        let with = reconstruct(
            &rec,
            Options {
                max_timeline_events: 100,
                ..options
            },
        )
        .unwrap();
        assert_eq!(with.coverage, plain.coverage);
        // Snapshots without a live episode have no known subject: they are
        // missing context, never a baseline or a comparison.
        let t = with.timeline.unwrap();
        assert_eq!(t.issues.get(&TimelineIssue::DamageWithoutEpisode), Some(&4));
        assert!(
            !t.events
                .iter()
                .any(|e| matches!(e.kind, GameplayKind::DamageChanged(_)))
        );
    }
}

#[test]
fn event_cap_keeps_the_prefix_and_counts_the_rest() {
    for format in FORMATS {
        let parts = every_kind(format);
        let full = run_with(&parts, every_kind_options(1000));
        let capped = run_with(&parts, every_kind_options(5));
        let (full, capped_t) = (timeline(&full), timeline(&capped));
        assert_eq!(capped_t.events[..], full.events[..5]);
        assert_eq!(capped_t.omitted_events, full.events.len() as u64 - 5);
        assert_eq!(capped_t.issues, full.issues);
        assert_eq!(capped_t.players, full.players);
        // The ledger cap does not drop lifecycle mirrors.
        let no_ledger = run_with(
            &parts,
            Options {
                max_events: 0,
                ..every_kind_options(1000)
            },
        );
        assert!(no_ledger.events.is_empty());
        assert_eq!(timeline(&no_ledger).events, full.events);
    }
}

#[test]
fn a_record_keeps_nothing_that_can_belong_to_another_account() {
    let vars = |slot, account, team, score| PlayerVars {
        account,
        name: b"x",
        team,
        score: Some(score),
        ..PlayerVars::new(slot)
    };
    for format in FORMATS {
        use PacketType::Mpi;
        let set = |time, vars: PlayerVars| (Mpi, Some(time), players(&[vars]));
        let first = vec![
            set(10, vars(3, Some(1001), Some(1), 100)),
            set(10, vars(4, Some(1002), Some(1), 200)),
            set(10, vars(5, Some(1003), Some(2), 300)),
            next(3),
        ];
        let second = vec![
            // The accounts of all slots are unknown here.
            set(1000, vars(3, None, Some(2), 7)),
            set(
                1000,
                PlayerVars {
                    stat: Some([5; 24]),
                    ..vars(4, None, Some(2), 8)
                },
            ),
            set(1000, vars(5, None, Some(1), 9)),
            next(7),
        ];
        let third = vec![
            set(2000, vars(3, None, Some(2), 11)),
            set(2010, vars(3, Some(1004), None, 12)),
            set(2010, vars(4, Some(1002), None, 13)),
            set(2020, vars(5, None, None, 14)),
            end(3000),
        ];
        let parts = [(0, first), (3, second), (7, third)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
        let options = Options {
            max_timeline_events: 1000,
            ..Options::default()
        };
        let report = reconstruct(&recording.unwrap(), options).unwrap();
        assert_eq!(report.part_gaps.len(), 2);
        let timeline = report.timeline.unwrap();
        let known = timeline.players.iter().map(|p| {
            let score = p.stats.get(&Stat::Score).copied();
            (p.slot.0, p.account_id, p.team, score, p.displaced)
        });
        assert_eq!(
            known.collect::<Vec<_>>(),
            [
                (3, Some(1001), Some(1), Some(100), true),
                // Its team was recorded before the account.
                (3, Some(1004), None, Some(12), false),
                // Recorded again, so the values since then are its own.
                (4, Some(1002), Some(1), Some(13), false),
                // Never recorded again.
                (5, Some(1003), Some(2), Some(300), false),
            ]
        );
        assert!(!timeline.players[2].stats.contains_key(&Stat::Kills));
    }
}

#[test]
fn statistics_of_an_unknown_account_are_compared_only_with_each_other() {
    let kills = |time, account, kills| {
        let vars = PlayerVars {
            account,
            name: b"x",
            kills_deaths: Some((kills, 0)),
            ..PlayerVars::new(3)
        };
        (PacketType::Mpi, Some(time), players(&[vars]))
    };
    for format in FORMATS {
        // The last one is first seen after the missing part.
        for before in [Some(Some(1001)), Some(None), None] {
            let first = before.map(|account| kills(10, account, 3));
            let parts = [
                (0, first.into_iter().chain([next(3)]).collect()),
                (
                    3,
                    vec![kills(1010, None, 9), kills(1020, None, 10), next(7)],
                ),
                (
                    7,
                    vec![
                        kills(2010, None, 10),
                        kills(2020, Some(1002), 12),
                        end(3000),
                    ],
                ),
            ];
            let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
            let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
            let options = Options {
                max_timeline_events: 1000,
                ..Options::default()
            };
            let report = reconstruct(&recording.unwrap(), options).unwrap();
            let timeline = report.timeline.unwrap();
            let changes = timeline.events.iter().filter_map(|e| match e.kind {
                GameplayKind::StatChanged { before, after, .. } => Some((before, after)),
                _ => None,
            });
            assert_eq!(changes.collect::<Vec<_>>(), [(9, 10)]);
            let known = timeline.players.iter();
            let known = known.map(|p| (p.account_id, p.stats[&Stat::Kills], p.displaced));
            let first = before.map(|account| (account, 3, true));
            let expected: Vec<_> = first.into_iter().chain([(Some(1002), 12, false)]).collect();
            assert_eq!(known.collect::<Vec<_>>(), expected);
        }
    }
}

#[test]
fn displaced_player_records_share_the_event_budget() {
    for format in FORMATS {
        use PacketType::Mpi;
        let mut packets: Vec<Packet> = (1..=5)
            .map(|n| {
                let vars = PlayerVars {
                    account: Some(100 * n),
                    kills_deaths: Some((n as i16, 0)),
                    ..PlayerVars::new(3)
                };
                (Mpi, Some(10 + n as u32), players(&[vars]))
            })
            .collect();
        packets.push(end(20));
        let r = run_with(
            &[part(format, 0, SERVER_PLAYER_NO, packets)],
            Options {
                // Each record counts with its statistics. All but the score.
                max_timeline_events: 2 * Stat::ALL.len() + 1,
                ..Options::default()
            },
        );
        let t = timeline(&r);
        assert_eq!(issue(t, TimelineIssue::AccountChanged), 4);
        assert_eq!(issue(t, TimelineIssue::PlayerRecordOmitted), 2);
        let summary: Vec<_> = t
            .players
            .iter()
            .map(|p| {
                (
                    p.account_id,
                    p.displaced,
                    p.stats.get(&Stat::Kills).copied(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            [
                (Some(100), true, Some(1)),
                (Some(200), true, Some(2)),
                (Some(500), false, Some(5)),
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Player histories and field mappings.

#[test]
fn player_history_selects_credited_owned_and_statistic_entries_of_one_slot() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let x = EntityId(100 << 10);
        let snap = |slot, kills| PlayerVars {
            kills_deaths: Some((kills, 0)),
            ..PlayerVars::new(slot)
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(x, true, 7, 6, 0)),            // 0
                (Mpi, Some(11), players(&[snap(6, 0), snap(5, 0)])),  // 1
                (Mpi, Some(12), players(&[snap(6, 1), snap(5, 3)])),  // 2
                (Mpi, Some(13), status(x, 0)),                        // 3
                (Mpi, Some(14), kill_by(3, 7, 0xFFFF)),               // 4
                (Mpi, Some(14), hit(x, 0xFFFF, 0xFFFF, 1.0, 1, &[])), // 5
                (Mpi, Some(15), status(x, 2)),                        // 6
                (Ecs, Some(16), destroy(x)),                          // 7
                end(17),
            ],
        );
        let r = run(&[p0]);
        let t = timeline(&r);
        let history = |slot| -> Vec<(u64, &'static str)> {
            t.player_history(PlayerSlot(slot))
                .map(|e| (e.at.stream_packet_index, label(&e.kind)))
                .collect()
        };
        // Slot 6 owns `x`. The kill is credited to slot 3 without a hint.
        assert_eq!(
            history(6),
            [
                (0, "identified"),
                (2, "stat changed"),
                (3, "status"),
                (4, "kill"),
                (5, "hit"),
                (6, "status"),
                (6, "died"),
                (7, "removed"),
            ]
        );
        assert_eq!(history(5), [(2, "stat changed")]);
        assert_eq!(history(3), [(4, "kill")]);
        let slot_stats = |slot| -> Vec<u16> {
            t.player_history(PlayerSlot(slot))
                .filter_map(|e| match e.kind {
                    GameplayKind::StatChanged { slot, .. } => Some(slot.0),
                    _ => None,
                })
                .collect()
        };
        assert_eq!((slot_stats(6), slot_stats(5)), (vec![6], vec![5]));
        let removal = lifecycle(t).into_iter().find(|l| l.0 == 7).unwrap();
        assert_eq!(removal.2, Some(6));
    }
}

#[test]
fn every_statistic_reads_its_own_member() {
    for format in FORMATS {
        use PacketType::Mpi;
        let snapshot = |base: i32| PlayerVars {
            stat: Some(std::array::from_fn(|k| base + k as i32 + 1)),
            ..PlayerVars::new(2)
        };
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(10), players(&[snapshot(0)])),
                (Mpi, Some(11), players(&[snapshot(100)])),
                end(12),
            ],
        );
        let r = run(&[p0]);
        // Member index in the var-39 wire order.
        let member = [
            (Stat::Kills, 0),
            (Stat::TeamKills, 1),
            (Stat::Deaths, 2),
            (Stat::GroundKills, 3),
            (Stat::HumanKills, 4),
            (Stat::NavalKills, 5),
            (Stat::AiKills, 6),
            (Stat::AiGroundKills, 7),
            (Stat::AiNavalKills, 8),
            (Stat::Assists, 10),
            (Stat::CaptureZone, 11),
            (Stat::DamageZone, 12),
            (Stat::DestroyZone, 13),
            (Stat::SpawnScore, 14),
            (Stat::ScoutKills, 17),
            (Stat::AwardDamage, 18),
            (Stat::AirSevereDamage, 20),
            (Stat::ShipSevereDamage, 21),
            (Stat::MissileEvades, 22),
            (Stat::ShellInterceptions, 23),
        ];
        let expected: Vec<_> = member
            .iter()
            .map(|&(stat, k)| (1, 2, stat, k + 1, k + 101))
            .collect();
        assert_eq!(stats(timeline(&r)), expected);
    }
}

#[test]
fn results_keys_map_to_their_statistics() {
    let keys = [
        ("score", Stat::Score),
        ("kills", Stat::Kills),
        ("teamKills", Stat::TeamKills),
        ("deaths", Stat::Deaths),
        ("groundKills", Stat::GroundKills),
        ("humanKills", Stat::HumanKills),
        ("navalKills", Stat::NavalKills),
        ("aiKills", Stat::AiKills),
        ("aiGroundKills", Stat::AiGroundKills),
        ("aiNavalKills", Stat::AiNavalKills),
        ("assists", Stat::Assists),
        ("captureZone", Stat::CaptureZone),
        ("damageZone", Stat::DamageZone),
        ("awardDamage", Stat::AwardDamage),
        ("missileEvades", Stat::MissileEvades),
        ("shellIntgerceptions", Stat::ShellInterceptions),
    ];
    let mut ints: Vec<(&str, i32)> = keys
        .iter()
        .enumerate()
        .map(|(i, &(key, _))| (key, 10 * (i as i32 + 1)))
        .collect();
    ints.push(("team", 2));
    ints.push(("unknownCounter", 7));
    for format in FORMATS {
        let p0 = with_results(
            part(format, 0, SERVER_PLAYER_NO, vec![end(1)]),
            &results_blk(&[("42", &ints)]),
        );
        let rec = Recording::open([&p0[..]], Limits::default()).unwrap();
        let r = reconstruct(&rec, Options::default()).unwrap();
        let expected = ResultRow {
            user_id: Some(42),
            team: Some(2),
            values: keys
                .iter()
                .enumerate()
                .map(|(i, &(_, stat))| (stat, 10 * (i as i32 + 1)))
                .collect(),
        };
        assert_eq!(
            r.final_results(&rec).unwrap(),
            Some(FinalResults {
                part: 0,
                is_final: true,
                status: None,
                rows: vec![expected],
                omitted_rows: 0,
            })
        );
    }
}

// ---------------------------------------------------------------------------
// Repeat window and compact ranges.

#[test]
fn repeat_window_overflow_is_counted_and_never_marks() {
    use wrpl_reconstruct::timeline::REPEAT_WINDOW_MESSAGES;
    for format in FORMATS {
        use PacketType::Mpi;
        let distinct = REPEAT_WINDOW_MESSAGES + 1;
        let mut packets: Vec<Packet> = (0..distinct)
            .map(|i| (Mpi, Some(20), kill_by(i as i32, 7, 0xFFFF)))
            .collect();
        packets.push((Mpi, Some(20), kill_by(0, 7, 0xFFFF)));
        packets.push((Mpi, Some(20), kill_by(distinct as i32 - 1, 7, 0xFFFF)));
        packets.push(end(21));
        let r = run_with(
            &[part(format, 0, SERVER_PLAYER_NO, packets)],
            Options {
                max_timeline_events: distinct + 10,
                ..Options::default()
            },
        );
        let t = timeline(&r);
        assert_eq!(t.events.len(), distinct + 2);
        let marked: Vec<_> = t
            .events
            .iter()
            .filter(|e| e.repeat_of.is_some())
            .map(|e| (e.at.stream_packet_index, e.repeat_of))
            .collect();
        // The first message is a repeat target. The one beyond the window is not.
        assert_eq!(marked, [(distinct as u64, Some(0))]);
        assert_eq!(issue(t, TimelineIssue::RepeatWindowFull), 2);
    }
}

#[test]
fn compact_levels_compare_hp_ranges() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let e = EntityId(110 << 10);
        let levels = [
            None,          // 1: baseline (exactly full)
            Some((15, 1)), // 2: full is inside grade 15: state only
            None,          // 3: state only
            Some((15, 0)), // 4: no change at all
            Some((14, 0)), // 5: lowered
            Some((15, 0)), // 6: raised
            Some((2, 0)),  // 7: lowered
            Some((1, 0)),  // 8: lowered
            Some((2, 0)),  // 9: raised
            Some((0, 0)),  // 10: lowered, zeroed
            Some((1, 0)),  // 11: raised, left zero
            None,          // 12: raised
        ];
        let mut packets = vec![(Ecs, Some(10), create(e, true, 7, 3, 0))];
        for (i, level) in levels.iter().enumerate() {
            packets.push((Mpi, Some(11 + i as u32), compact(16, e, 1, &[*level])));
        }
        packets.push(end(30));
        let r = run(&[part(format, 0, SERVER_PLAYER_NO, packets)]);
        let counts: Vec<_> = changes(timeline(&r))
            .iter()
            .map(|(i, d)| {
                (
                    *i,
                    d.lowered,
                    d.raised,
                    d.zeroed,
                    d.left_zero,
                    d.state_changed,
                )
            })
            .collect();
        assert_eq!(
            counts,
            [
                (2, 0, 0, 0, 0, 1),
                (3, 0, 0, 0, 0, 1),
                (5, 1, 0, 0, 0, 0),
                (6, 0, 1, 0, 0, 0),
                (7, 1, 0, 0, 0, 0),
                (8, 1, 0, 0, 0, 0),
                (9, 0, 1, 0, 0, 0),
                (10, 1, 0, 1, 0, 0),
                (11, 0, 1, 0, 1, 0),
                (12, 0, 1, 0, 0, 0),
            ]
        );
    }
}

/// A Kill whose projectile name (field 10) makes the payload large.
fn kill_named(name: &[u8]) -> Vec<u8> {
    let name = Bits::of(&string(name));
    mpi(id::KILL, &table(&[(1, i32f(3)), (3, u16f(7)), (10, name)]))
}

#[test]
fn repeat_window_byte_cap_is_counted_and_never_marks() {
    use wrpl_reconstruct::timeline::{REPEAT_WINDOW_BYTES, REPEAT_WINDOW_MESSAGES};
    // `part` writes at most a two-byte size prefix: packets below 8 KiB.
    let name = |i: usize| {
        let mut name = vec![b'n'; 8_000];
        name[..8].copy_from_slice(&(i as u64).to_le_bytes());
        name
    };
    let len = kill_named(&name(0)).len();
    // Messages that fit the byte cap, far below the message cap.
    let fit = REPEAT_WINDOW_BYTES / len;
    assert!(fit + 3 < REPEAT_WINDOW_MESSAGES / 8);
    for format in FORMATS {
        use PacketType::Mpi;
        let mut packets: Vec<Packet> = (0..fit + 3)
            .map(|i| (Mpi, Some(20), kill_named(&name(i))))
            .collect();
        packets.push((Mpi, Some(20), kill_named(&name(0))));
        packets.push((Mpi, Some(20), kill_named(&name(fit + 1))));
        // A new clock starts an empty window: its byte count starts at zero.
        packets.push((Mpi, Some(21), kill_named(&name(0))));
        packets.push((Mpi, Some(21), kill_named(&name(0))));
        packets.push(end(22));
        let r = run(&[part(format, 0, SERVER_PLAYER_NO, packets)]);
        let t = timeline(&r);
        assert_eq!(t.events.len(), fit + 7);
        let marked: Vec<_> = t
            .events
            .iter()
            .filter(|e| e.repeat_of.is_some())
            .map(|e| (e.at.stream_packet_index, e.repeat_of))
            .collect();
        assert_eq!(
            marked,
            [
                (fit as u64 + 3, Some(0)),
                (fit as u64 + 6, Some(fit as u64 + 5))
            ]
        );
        // Three messages beyond the cap and the late repeat.
        assert_eq!(issue(t, TimelineIssue::RepeatWindowFull), 4);
    }
}

#[test]
fn text_beyond_the_budget_ends_the_timeline() {
    use wrpl_reconstruct::timeline::TEXT_BYTES;
    let name = |i: usize| {
        let mut name = vec![b'n'; 8_000];
        name[..8].copy_from_slice(&(i as u64).to_le_bytes());
        name
    };
    let fit = TEXT_BYTES / 8_000;
    let mut packets: Vec<Packet> = (0..=fit)
        .map(|i| (PacketType::Mpi, Some(i as u32), kill_named(&name(i))))
        .collect();
    // Small enough to fit, but the entries are a complete prefix.
    packets.push((PacketType::Mpi, Some(90_000), award(3, b"x", 1, 1, 1)));
    packets.push(end(90_001));
    let options = Options {
        max_timeline_events: 10_000,
        ..Options::default()
    };
    let r = run_with(&[part(FORMATS[0], 0, SERVER_PLAYER_NO, packets)], options);
    let t = timeline(&r);
    assert_eq!((t.events.len(), t.omitted_events), (fit, 2));
    assert_eq!(issue(t, TimelineIssue::TextBudget), 1);
}

/// Live vehicles, each with compact snapshots of `MAX_COMPACT_PARTS` parts,
/// that together exceed `DAMAGE_BASELINE_PARTS`.
const MAX_COMPACT_PARTS: usize = i16::MAX as usize;

fn budget_vehicles() -> Vec<EntityId> {
    use wrpl_reconstruct::timeline::DAMAGE_BASELINE_PARTS;
    let fit = DAMAGE_BASELINE_PARTS / MAX_COMPACT_PARTS;
    (0..fit + 2)
        .map(|i| EntityId((200 + i as u32) << 10))
        .collect()
}

/// Full snapshot, or one with its first part at grade 14.
fn large_compact(entity: EntityId, lowered: bool) -> Vec<u8> {
    let mut parts = vec![None; MAX_COMPACT_PARTS];
    if lowered {
        parts[0] = Some((14, 0));
    }
    compact(16, entity, 1, &parts)
}

/// Creates every vehicle, then sends each a full snapshot.
fn budget_prefix(vehicles: &[EntityId]) -> Vec<Packet> {
    use PacketType::{Ecs, Mpi};
    let mut packets = Vec::new();
    for (i, &v) in vehicles.iter().enumerate() {
        packets.push((Ecs, Some(10), create(v, i == 0, 100 + i as u16, 3, 0)));
    }
    for &v in vehicles {
        packets.push((Mpi, Some(11), large_compact(v, false)));
    }
    packets
}

fn changed_entities(t: &Timeline) -> Vec<EntityId> {
    changes(t).iter().map(|(_, d)| d.target.entity).collect()
}

#[test]
fn compact_baselines_beyond_the_budget_are_not_kept() {
    for format in FORMATS {
        use PacketType::Mpi;
        let vehicles = budget_vehicles();
        let (first, over) = (vehicles[0], vehicles[vehicles.len() - 2]);
        let mut packets = budget_prefix(&vehicles);
        // Within the budget: replacing a baseline frees its old levels.
        packets.push((Mpi, Some(12), large_compact(first, true)));
        // Beyond it: the first snapshot was not kept, so nothing compares.
        packets.push((Mpi, Some(12), large_compact(over, true)));
        packets.push(end(13));
        let r = run(&[part(format, 0, SERVER_PLAYER_NO, packets)]);
        let t = timeline(&r);
        assert_eq!(changed_entities(t), [first]);
        assert_eq!(changes(t)[0].1.lowered, 1);
        // Two first snapshots and the second one of `over`.
        assert_eq!(issue(t, TimelineIssue::DamageBaselineBudget), 3);
    }
}

#[test]
fn removed_entities_release_their_compact_budget() {
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let vehicles = budget_vehicles();
        let last = vehicles[vehicles.len() - 1];
        let mut packets = budget_prefix(&vehicles);
        packets.push((Ecs, Some(12), destroy(vehicles[0])));
        packets.push((Ecs, Some(12), destroy(vehicles[1])));
        packets.push((Mpi, Some(13), large_compact(last, false)));
        packets.push((Mpi, Some(14), large_compact(last, true)));
        packets.push(end(15));
        let r = run(&[part(format, 0, SERVER_PLAYER_NO, packets)]);
        let t = timeline(&r);
        assert_eq!(changed_entities(t), [last]);
        assert_eq!(issue(t, TimelineIssue::DamageBaselineBudget), 2);
    }
}

/// Client part health in `0xD0FE`: unchanged, zero, or explicit exact HP.
#[derive(Clone, Copy)]
enum ClientHp {
    Unchanged,
    Zero,
    Damaged(Option<u16>, Option<u16>),
}

/// `0xD0FE` to `recipient` with a version-5 client context stream
/// (`ClientHitContextData` layout). `truncated` stops after the version.
fn client_hit(
    recipient: EntityId,
    role: u8,
    time: f32,
    uid: u32,
    parts: &[ClientHp],
    truncated: bool,
) -> Vec<u8> {
    let mut s = Bits::default();
    let floats = |s: &mut Bits, values: &[f32]| {
        values.iter().for_each(|v| s.bytes(&v.to_le_bytes()));
    };
    s.bytes(&10u16.to_le_bytes());
    if !truncated {
        s.bytes(&time.to_le_bytes());
        s.bytes(&uid.to_le_bytes());
        s.put(0, 1); // test properties
        // offender, victim, object, offender object, weapon, ammo, ammo type
        for name in [b"pa".as_slice(), b"pb", b"oa", b"ob", b"w", b"a", b"t"] {
            s.bytes(&leb(name.len() as u32));
            s.bytes(name);
        }
        s.bytes(&[0; 8]); // bullet set, ammo number
        s.put(0, 1); // belt
        floats(&mut s, &[0.0, 0.0, 0.0, 0.0, 1.0, 0.0]); // place, direction
        s.bytes(&[0; 24]); // the victim's axes
        floats(&mut s, &[700.0, 510.0]); // speed, travel
        s.bytes(&[0; 8]); // piercing, seed
        s.bytes(&[role]);
        s.bytes(&[0; 20]); // stability
        s.bytes(&[0]); // no turrets
        s.bytes(&leb(parts.len() as u32));
        for &p in parts {
            match p {
                ClientHp::Unchanged => s.put(0, 1),
                ClientHp::Zero => s.put(0b11, 2),
                ClientHp::Damaged(pre, post) => {
                    s.put(0b10, 2);
                    for hp in [pre, post] {
                        s.put(u32::from(hp.is_some()), 1);
                        if let Some(hp) = hp {
                            s.bytes(&hp.to_le_bytes());
                        }
                    }
                }
            }
        }
        s.put(0, 1); // just explosion
        s.put(0, 2); // support gun, legacy flag
        s.bytes(&[0]); // empty spawner object
        floats(&mut s, &[500.0, 0.0, 0.0]); // shot distance, penetration, damage
        s.bytes(&[0]); // no penetration table
        s.put(0, 2); // sabot, second
        s.bytes(&[0]); // no enabled bits
        floats(&mut s, &[800.0, -5.0, 60.0, 0.0]); // start, from the last hit
    }
    let mut stream = Bits::of(&leb(s.len));
    stream.bytes(&s.bytes);
    mpi_to(
        &unit_object(0, recipient),
        id::CLIENT_HIT_CONTEXT,
        &table(&[(1, stream)]),
    )
}

#[test]
fn client_hit_context_keeps_exact_hp_and_the_native_role() {
    use wrpl_reconstruct::timeline::{ClientDamageRole, ClientHit};
    let parts = [
        ClientHp::Unchanged,
        ClientHp::Zero,
        // Inside one grade: only exact HP shows the reduction.
        ClientHp::Damaged(Some(0xF800), Some(0xF000)),
        ClientHp::Damaged(Some(0x8000), Some(0)),
        ClientHp::Damaged(None, None),
    ];
    for format in FORMATS {
        use PacketType::{Ecs, Mpi};
        let packets = vec![
            (Ecs, Some(10), create(V, true, 7, 3, 0)),
            (Mpi, Some(11), client_hit(V, 1, 61.5, 900, &parts, false)),
            (Mpi, Some(11), client_hit(V, 1, 61.5, 900, &parts, false)),
            (Mpi, Some(12), client_hit(V, 0, 62.0, 901, &[], false)),
            (Mpi, Some(13), client_hit(V, 7, 62.5, 902, &[], false)),
            (Mpi, Some(14), client_hit(V, 1, 63.0, 903, &[], true)),
            end(15),
        ];
        let r = run(&[part(format, 0, 3, packets)]);
        let t = timeline(&r);
        let entries: Vec<(u64, &ClientHit, Option<u64>)> = t
            .events
            .iter()
            .filter_map(|e| match &e.kind {
                GameplayKind::ClientHit(c) => Some((e.at.stream_packet_index, c, e.repeat_of)),
                _ => None,
            })
            .collect();
        assert_eq!(entries.len(), 5);
        for (_, c, _) in &entries {
            assert_eq!(c.recipient.entity, V);
            assert_eq!(c.recipient.resolved, Ok(episode(V, 0)));
            assert_eq!(c.recipient.owner_slot, Some(3));
        }
        let d = entries[0].1.detail.unwrap();
        assert_eq!(d.role, ClientDamageRole::Victim);
        assert_eq!(d.mission_seconds, 61.5);
        assert_eq!(d.projectile_uid, 900);
        assert_eq!(d.part_count, 5);
        assert_eq!((d.parts_reduced, d.parts_zeroed), (2, 1));
        let f = d.flight;
        assert_eq!(
            (f.is_explosion, f.direction),
            (Some(false), [0.0, 1.0, 0.0])
        );
        assert_eq!(
            (f.speed, f.distance_from_launch),
            (Some(700.0), Some(500.0))
        );
        let start = f.start.unwrap();
        assert_eq!(
            (start.horizontal_speed, start.vertical_speed),
            (800.0, -5.0)
        );
        assert_eq!(start.altitude, 60.0);
        let exact = entries[0].1.parts.iter();
        let exact: Vec<_> = exact
            .map(|p| (p.part, p.before.exact(), p.after.exact()))
            .collect();
        assert_eq!(
            exact,
            [(2, Some(0xF800), Some(0xF000)), (3, Some(0x8000), Some(0)),]
        );
        // An identical message at the same clock is a repeat.
        assert_eq!(entries[1].2, Some(1));
        let roles: Vec<_> = entries[2..4]
            .iter()
            .map(|(_, c, _)| c.detail.unwrap().role)
            .collect();
        assert_eq!(
            roles,
            [ClientDamageRole::Offender, ClientDamageRole::Unset(7)]
        );
        // An undecodable stream keeps the entry without detail or role.
        assert_eq!(entries[4].1.detail, None);
        assert_eq!(issue(t, TimelineIssue::HitContextDetail), 1);
        // The recipient's owner and episode select every entry.
        let client = |e: &&GameplayEvent| matches!(e.kind, GameplayKind::ClientHit(_));
        assert_eq!(t.player_history(PlayerSlot(3)).filter(client).count(), 5);
        assert_eq!(t.player_history(PlayerSlot(4)).filter(client).count(), 0);
        assert_eq!(t.episode_history(episode(V, 0)).filter(client).count(), 5);
    }
}
