//! Tests of world state, lifecycle, associations, tracks and seek entry on
//! synthetic recordings.

use wrpl::ecs::EntityId;
use wrpl::mpi::id;
use wrpl::recording::{Recording, StreamOutcome, TimestampOrigin};
use wrpl::version::{FORMAT_18C2D, FORMAT_18C37};
use wrpl::{Error, HEADER_LEN, Limits, PacketType, SERVER_PLAYER_NO};
use wrpl_reconstruct::{
    Association, AssociationGap, CurrentClaim, CutoffStatus, EntityGap, EventKind, Freshness,
    GroundSource, Issue, Metric, Motion, Options, PlayerSlot, Provenance, RecordingError,
    RemovalState, StateScope, Summary, Track, UnitState, reconstruct, replay_time,
};

mod support;
use support::*;

#[test]
fn ordinary_visibility_episodes_and_current_vehicle_evidence() {
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        use PacketType::{AircraftSmall, Ecs, Mpi};
        let eid = EntityId(9 << 10);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(5), owned(3, eid)), // pending until `eid` is created
                (Ecs, Some(10), create(eid, true, 7, 3, 0)),
                (AircraftSmall, None, aircraft(format, 7)),
                (Mpi, Some(15), owned(3, eid)),
                (Mpi, None, status(eid, 2)),
                (Mpi, None, status(eid, 2)),
                next(1),
            ],
        );
        let p1 = part(
            format,
            1,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(15), destroy(eid)),
                (Ecs, Some(20), create(eid, false, 7, 3, 0)),
                (Ecs, None, create(eid, false, 6, 8, 0)), // duplicate cannot overwrite
                next(3),
            ],
        );
        let p2 = part(
            format,
            2,
            SERVER_PLAYER_NO,
            vec![(Mpi, Some(20), owned(3, eid)), next(3)],
        );
        let p3 = part(format, 3, SERVER_PLAYER_NO, vec![end(20)]);
        let options = Options {
            summary_times_ms: vec![21, 20, 10, 14, 14],
            ..Options::default()
        };
        let run = |parts| {
            reconstruct(
                &Recording::open(parts, Limits::default()).unwrap(),
                options.clone(),
            )
            .unwrap()
        };
        let permuted = run([&p1[..], &p3, &p2, &p0]);
        let r = run([&p0[..], &p1, &p2, &p3]);
        assert_eq!(r.coverage, permuted.coverage);
        assert_eq!(r.events, permuted.events);
        assert_eq!(r.summaries, permuted.summaries);
        assert_eq!(r.completion.visited_parts, [0, 1, 3]);
        assert_eq!(r.completion.seek_anchors_present, [2]);
        assert_eq!(r.coverage.metrics[&Metric::EntityCreated], 2);
        assert_eq!(r.coverage.metrics[&Metric::EntityRemovedAcrossParts], 1);
        // First observed dead: the death instant is not in the recording.
        assert_eq!(r.coverage.metrics[&Metric::VehicleFirstObservedDead], 1);
        assert!(!r.coverage.metrics.contains_key(&Metric::VehicleDied));
        assert_eq!(r.coverage.metrics[&Metric::AircraftSampleResolved], 1);
        assert_eq!(r.coverage.metrics[&Metric::PlayerRefResolved], 1);
        assert_eq!(r.coverage.metrics[&Metric::PlayerRefUnresolved], 1);
        assert_eq!(r.coverage.metrics[&Metric::PlayerRefBoundOnCreation], 1);
        assert_eq!(r.coverage.issues[&Issue::DuplicateEntityCreation].count, 1);
        assert_eq!(r.summaries[0].state.unwrap().vehicles_with_aircraft, 1);
        assert_eq!(r.summaries[0].state.unwrap().resolved_associations, 1);
        assert_eq!(r.summaries[0].state.unwrap().unresolved_associations, 0);
        assert_eq!(r.summaries[2].state.unwrap().unresolved_associations, 1);
        assert_eq!(r.summaries[3].status, CutoffStatus::BeyondObservedTime);
        assert_eq!(
            r.final_state.player(PlayerSlot(3)).map(|p| p.association),
            Some(Association::Unresolved(AssociationGap::EpisodeEnded))
        );
        let vehicle = r.final_state.entity(eid).unwrap().vehicle.as_ref().unwrap();
        assert_eq!(vehicle.unit_index.unwrap().value.get(), 7);
        assert!(vehicle.aircraft.is_none() && vehicle.state.is_none());
        // The recreated episode's claim is newer than the slot's last ref.
        assert_eq!(r.final_state.summary.conflicting_current_claims, 1);
        assert!(
            r.events
                .windows(2)
                .all(|pair| pair[0].at.stream_packet_index <= pair[1].at.stream_packet_index)
        );
        assert!(r.events.iter().any(|e| matches!(
            e.value,
            EventKind::UnitStatusObserved {
                state: UnitState::Dead,
                ..
            }
        ) && e.provenance == Provenance::Observed));
    }
}

#[test]
fn pending_player_refs_bind_only_to_the_next_creation_of_their_full_id() {
    use PacketType::{Ecs, Mpi};
    let forward = EntityId(20 << 10);
    let (older, newer) = (EntityId(21 << 10), EntityId(21 << 10 | 1));
    let (cleared, stale, other_owner) =
        (EntityId(22 << 10), EntityId(23 << 10), EntityId(24 << 10));
    let shared = EntityId(25 << 10);
    let (first_gen, second_gen) = (EntityId(26 << 10), EntityId(26 << 10 | 1));
    let p0 = part(
        FORMAT_18C2D,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, Some(1), create(stale, true, 4, 4, 0)),
            (Ecs, Some(2), destroy(stale)),
            (Ecs, Some(2), create(first_gen, false, 8, 8, 0)),
            (Ecs, Some(2), destroy(first_gen)),
            (Ecs, Some(3), create(second_gen, false, 9, 8, 0)),
            (Ecs, Some(3), destroy(second_gen)),
            (Ecs, Some(3), create(older, false, 2, 2, 0)),
            (Mpi, Some(5), owned(1, forward)),
            (Mpi, Some(5), owned(2, newer)), // another generation is live
            (Mpi, Some(5), owned(3, cleared)),
            (Mpi, Some(5), owned(4, stale)), // names the removed generation
            (Mpi, Some(5), owned(5, other_owner)),
            (Mpi, Some(5), owned(6, shared)),
            (Mpi, Some(5), owned(7, shared)),
            (Mpi, Some(5), owned(8, first_gen)), // ended before a later generation
            (Mpi, Some(6), owned(3, EntityId(0))),
            (Ecs, Some(7), destroy(older)),
            (Ecs, Some(8), create(older, false, 2, 2, 0)), // not the referenced ID
            (Ecs, Some(9), destroy(older)),
            (Ecs, Some(10), create(forward, false, 1, 1, 0)),
            (Ecs, Some(10), create(newer, false, 2, 2, 0)),
            (Ecs, Some(10), create(cleared, false, 3, 3, 0)),
            (Ecs, Some(10), create(stale, false, 4, 4, 0)),
            (Ecs, Some(10), create(other_owner, false, 5, 6, 0)),
            (Ecs, Some(10), create(shared, false, 6, 6, 0)),
            (Ecs, Some(10), create(first_gen, false, 8, 8, 0)),
            end(10),
        ],
    );
    let run = |max_events| {
        let options = Options {
            max_events,
            ..Options::default()
        };
        reconstruct(
            &Recording::open([&p0[..]], Limits::default()).unwrap(),
            options,
        )
        .unwrap()
    };
    let r = run(Options::default().max_events);
    let associations = |r: &wrpl_reconstruct::Report| {
        (1..=8)
            .map(|slot| {
                r.final_state
                    .player(PlayerSlot(slot))
                    .map(|p| p.association)
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let resolved = |e| Association::Resolved(r.final_state.entity(e).unwrap().episode);
    let gap = |gap| Association::Unresolved(AssociationGap::EntityAtObservation(gap));
    assert_eq!(
        associations(&r),
        [
            resolved(forward),
            resolved(newer),
            Association::Cleared,
            gap(EntityGap::Removed),
            Association::Unresolved(AssociationGap::DifferentOwner),
            resolved(shared),
            Association::Unresolved(AssociationGap::DifferentOwner),
            gap(EntityGap::DifferentGeneration),
        ]
    );
    assert_eq!(r.coverage.metrics[&Metric::PlayerRefUnresolved], 8);
    assert_eq!(r.coverage.metrics[&Metric::PlayerRefBoundOnCreation], 5);
    assert_eq!(r.final_state.summary.resolved_associations, 3);
    assert_eq!(r.final_state.summary.unresolved_associations, 4);
    let mut created = None;
    let mut bound = Vec::new();
    for event in &r.events {
        match event.value {
            EventKind::EntityCreated(episode) => created = Some(episode),
            EventKind::OwnedUnitBound { slot, episode } => {
                assert_eq!(Some(episode), created);
                assert_eq!(event.provenance, Provenance::Reconstructed);
                bound.push((slot.0, episode.entity));
            }
            _ => created = None,
        }
    }
    assert_eq!(
        bound,
        [
            (1, forward),
            (2, newer),
            (5, other_owner),
            (6, shared),
            (7, shared)
        ]
    );
    // Event retention is a ledger cap, not a state gate.
    let capped = run(0);
    assert!(capped.events.is_empty() && capped.coverage.omitted_events > 0);
    assert_eq!(associations(&capped), associations(&r));
    assert_eq!(capped.coverage.metrics, r.coverage.metrics);
}

#[test]
fn creation_time_current_claims_are_ordered_against_later_player_refs() {
    use PacketType::{Ecs, Mpi};
    let (first, second, other) = (EntityId(30 << 10), EntityId(31 << 10), EntityId(32 << 10));
    let p0 = part(
        FORMAT_18C2D,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, Some(1), create(first, true, 1, 1, 3)),
            (Ecs, Some(1), create(other, false, 3, 2, 3)), // slot 2 never refs
            (Mpi, Some(2), owned(1, first)),
            (Mpi, Some(3), status(first, 2)),
            (Mpi, Some(5), status(first, 4)),
            (Ecs, Some(5), create(second, false, 2, 1, 3)),
            (Mpi, Some(6), owned(1, second)),
            end(7),
        ],
    );
    let r = reconstruct(
        &Recording::open([&p0[..]], Limits::default()).unwrap(),
        Options {
            summary_times_ms: vec![4, 5],
            ..Options::default()
        },
    )
    .unwrap();
    let claims = |s: Summary| {
        (
            s.resolved_associations,
            s.superseded_current_claims,
            s.unreferenced_current_claims,
            s.conflicting_current_claims,
        )
    };
    // Status 4 alone does not end the association. The newer vehicle's
    // creation-time claim is not newer player-side evidence.
    assert_eq!(claims(r.summaries[0].state.unwrap()), (1, 0, 1, 0));
    assert_eq!(claims(r.summaries[1].state.unwrap()), (1, 0, 1, 1));
    assert_eq!(claims(r.final_state.summary), (1, 1, 1, 0));
    let claim = |id| r.final_state.entity(id).unwrap().current_claim;
    assert_eq!(claim(first), Some(CurrentClaim::Superseded));
    assert_eq!(claim(second), Some(CurrentClaim::Matched));
    assert_eq!(claim(other), Some(CurrentClaim::Unreferenced));
    assert_eq!(
        r.final_state.player(PlayerSlot(2)).map(|p| p.association),
        None
    );
    let first = r
        .final_state
        .entity(first)
        .unwrap()
        .vehicle
        .as_ref()
        .unwrap();
    assert_eq!(first.state.unwrap().value, UnitState::Exploded);
    assert!(first.is_owner_current.unwrap().value);
}

#[test]
fn claim_order_uses_the_latest_owner_observation_and_packet_order() {
    use PacketType::{Ecs, Mpi};
    let (older, newer) = (EntityId(33 << 10), EntityId(34 << 10));
    let run = |reobserve: bool| {
        let mut packets = vec![
            (Ecs, Some(1), create(older, true, 1, 1, 3)),
            (Ecs, Some(1), create(newer, false, 2, 1, 3)),
            (Mpi, Some(2), owned(1, newer)),
            // Same owner refreshed after the ref: the claim is newer again.
            (
                Ecs,
                Some(3),
                update_storage(older, fields(&[(13, &1i32.to_le_bytes(), 32)])),
            ),
        ];
        if reobserve {
            // Same replay time, later packet: the player side is newer.
            packets.push((Mpi, Some(3), owned(1, newer)));
        }
        packets.push(end(3));
        let p0 = part(FORMAT_18C2D, 0, SERVER_PLAYER_NO, packets);
        let r = reconstruct(
            &Recording::open([&p0[..]], Limits::default()).unwrap(),
            Options::default(),
        )
        .unwrap();
        let entity = r.final_state.entity(older).unwrap();
        assert!(
            entity
                .vehicle
                .as_ref()
                .unwrap()
                .is_owner_current
                .unwrap()
                .value
        );
        entity.current_claim
    };
    assert_eq!(run(false), Some(CurrentClaim::Conflicting));
    assert_eq!(run(true), Some(CurrentClaim::Superseded));
}

#[test]
fn lifecycle_states_do_not_end_existence_ownership_or_association() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    let format = FORMAT_18C2D;
    let (tank, alive, silent) = (EntityId(40 << 10), EntityId(41 << 10), EntityId(42 << 10));
    let p0 = part(
        format,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, Some(1), create(tank, true, 1, 1, 3)),
            (Ecs, Some(1), create(alive, false, 2, 2, 3)),
            (Ecs, Some(1), create(silent, false, 3, 3, 3)),
            (Mpi, Some(2), owned(1, tank)),
            (Mpi, Some(2), status(tank, 0)),
            (Mpi, Some(2), status(alive, 1)),
            (Mpi, Some(3), status(tank, 2)),
            (AircraftSmall, Some(4), aircraft(format, 1)), // motion after death
            (Mpi, Some(5), status(tank, 0)),
            (Mpi, Some(6), status(tank, 3)),
            (Mpi, Some(7), status(tank, 7)), // unknown value, still dead natively
            (Ecs, Some(8), destroy(alive)),
            (Ecs, Some(8), destroy(silent)),
            (Ecs, Some(9), destroy(tank)),
            end(9),
        ],
    );
    let r = reconstruct(
        &Recording::open([&p0[..]], Limits::default()).unwrap(),
        Options {
            summary_times_ms: vec![2, 3, 5, 7],
            ..Options::default()
        },
    )
    .unwrap();
    let view = |s: Summary| {
        (
            s.live_vehicles,
            s.vehicles_alive,
            s.vehicles_dead,
            s.vehicles_without_state,
            s.resolved_associations,
        )
    };
    let samples: Vec<_> = r.summaries.iter().map(|s| view(s.state.unwrap())).collect();
    // A dead tank stays a live entity, owned and currently associated.
    assert_eq!(
        samples,
        [
            (3, 2, 0, 1, 1),
            (3, 1, 1, 1, 1),
            (3, 2, 0, 1, 1),
            (3, 1, 1, 1, 1)
        ]
    );
    assert_eq!(view(r.final_state.summary), (0, 0, 0, 0, 0));
    // Every change is an event, including one between two dead states.
    let states: Vec<_> = r
        .entity_history(tank)
        .filter_map(|e| match e.value {
            EventKind::UnitStatusObserved { state, .. } => Some(state.wire()),
            _ => None,
        })
        .collect();
    assert_eq!(states, [0, 2, 0, 3, 7]);
    #[derive(Debug, PartialEq)]
    enum Life {
        Died(UnitState),
        Revived(UnitState),
        Removed(RemovalState),
    }
    let lifecycle: Vec<_> = r
        .events
        .iter()
        .filter_map(|e| {
            let (entity, life) = match e.value {
                EventKind::VehicleDied { episode, state } => (episode.entity, Life::Died(state)),
                EventKind::VehicleRevived { episode, state } => {
                    (episode.entity, Life::Revived(state))
                }
                EventKind::VehicleRemoved { episode, state } => {
                    (episode.entity, Life::Removed(state))
                }
                _ => return None,
            };
            Some((e.at.time_ms, entity, life))
        })
        .collect();
    assert_eq!(
        lifecycle,
        [
            (3, tank, Life::Died(UnitState::Dead)),
            (5, tank, Life::Revived(UnitState::Alive)),
            (6, tank, Life::Died(UnitState::Destroyed)),
            (8, alive, Life::Removed(RemovalState::Alive)),
            (8, silent, Life::Removed(RemovalState::NoState)),
            (9, tank, Life::Removed(RemovalState::Dead)),
        ]
    );
    // Each vehicle removal immediately precedes its entity removal.
    assert!(r.events.windows(2).all(|pair| match pair[0].value {
        EventKind::VehicleRemoved { episode, .. } =>
            pair[1].value == EventKind::EntityRemoved(episode),
        _ => true,
    }));
    for (metric, count) in [
        (Metric::VehicleDied, 2),
        (Metric::VehicleRevived, 1),
        (Metric::VehicleRemovedDead, 1),
        (Metric::VehicleRemovedAlive, 1),
        (Metric::VehicleRemovedWithoutState, 1),
        (Metric::AircraftSampleResolved, 1),
    ] {
        assert_eq!(r.coverage.metrics[&metric], count, "{metric:?}");
    }
    assert!(UnitState::from_wire(7).is_dead() && !UnitState::ReadyToDie.is_dead());
}

fn positions(track: &Track) -> Vec<(Option<u32>, f32)> {
    track
        .points
        .iter()
        .map(|p| match p.motion {
            Motion::Aircraft(a) => (replay_time(p.at), a.position[0]),
            Motion::Ground(_) => panic!("unexpected ground point"),
        })
        .collect()
}

#[test]
fn world_state_and_tracks_follow_generations_parts_deaths_and_players() {
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        use PacketType::{AircraftSmall, Ecs, Mpi};
        let first = EntityId(50 << 10);
        let second = EntityId(50 << 10 | 1);
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(1), create(first, true, 1, 1, 0)),
                (Mpi, Some(1), owned(1, first)),
                (Mpi, Some(1), status(first, 0)),
                (
                    AircraftSmall,
                    Some(2),
                    aircraft_at(format, 1, [10.0, 0.0, 0.0]),
                ),
                (Mpi, Some(3), status(first, 3)),
                (
                    AircraftSmall,
                    Some(4),
                    aircraft_at(format, 1, [11.0, 0.0, 0.0]),
                ),
                (Ecs, Some(5), destroy(first)),
                (Ecs, Some(5), create(second, false, 1, 1, 0)),
                next(1),
            ],
        );
        let p1 = part(
            format,
            1,
            SERVER_PLAYER_NO,
            vec![
                (
                    AircraftSmall,
                    Some(6),
                    aircraft_at(format, 1, [12.0, 0.0, 0.0]),
                ),
                (Mpi, Some(7), owned(1, second)),
                (
                    AircraftSmall,
                    Some(8),
                    aircraft_at(format, 9, [99.0, 0.0, 0.0]),
                ),
                end(8),
            ],
        );
        let options = Options {
            snapshot_times_ms: vec![4, 6, 7, 8],
            max_track_points: 100,
            ..Options::default()
        };
        let run = |parts: [&[u8]; 2]| {
            reconstruct(
                &Recording::open(parts, Limits::default()).unwrap(),
                options.clone(),
            )
            .unwrap()
        };
        let r = run([&p0, &p1]);
        let reversed = run([&p1, &p0]);
        assert_eq!(r.snapshots, reversed.snapshots);
        assert_eq!(r.tracks, reversed.tracks);
        // One track per episode. A destroyed aircraft keeps receiving motion,
        // and the next generation of the same ECS slot gets its own track.
        let tracks: Vec<_> = r.tracks.iter().map(|t| t.episode.entity).collect();
        assert_eq!(tracks, [first, second]);
        assert_eq!(positions(&r.tracks[0]), [(Some(2), 10.0), (Some(4), 11.0)]);
        assert_eq!(positions(&r.tracks[1]), [(Some(6), 12.0)]);
        assert_eq!(r.tracks[1].points[0].at.part_number, 1);
        assert_eq!(r.coverage.metrics[&Metric::AircraftSampleUnresolved], 1);
        assert_eq!(r.coverage.omitted_track_points, 0);

        let world = |ms| r.snapshot(ms).unwrap().state.as_ref().unwrap();
        let at4 = world(4);
        let dead = at4.entity(first).unwrap();
        let v = dead.vehicle.as_ref().unwrap();
        assert_eq!(v.state.map(|o| o.value), Some(UnitState::Destroyed));
        assert_eq!(v.aircraft.unwrap().value.position, [11.0, 0.0, 0.0]);
        assert_eq!(v.aircraft.unwrap().freshness(4), Freshness::AtCutoff);
        assert_eq!(
            v.state.unwrap().freshness(4),
            Freshness::LastKnown { age_ms: 1 }
        );
        assert_eq!(v.state.unwrap().provenance, Provenance::Observed);
        assert_eq!(dead.current_claim, Some(CurrentClaim::Matched));
        assert_eq!(
            at4.player(PlayerSlot(1)).unwrap().association,
            Association::Resolved(dead.episode)
        );
        // After the generation change the old ref no longer resolves. The new
        // episode has no motion until its first sample.
        let at6 = world(6);
        assert!(at6.entities.iter().all(|e| e.episode.entity != first));
        let next_gen = at6.entity(second).unwrap();
        assert_eq!(
            at6.player(PlayerSlot(1)).unwrap().association,
            Association::Unresolved(AssociationGap::EpisodeEnded)
        );
        assert_eq!(next_gen.current_claim, Some(CurrentClaim::Conflicting));
        assert_eq!(
            next_gen
                .vehicle
                .as_ref()
                .unwrap()
                .aircraft
                .unwrap()
                .freshness(6),
            Freshness::AtCutoff
        );
        let at7 = world(7);
        let v = at7.entity(second).unwrap().vehicle.as_ref().unwrap();
        assert_eq!(
            at7.player(PlayerSlot(1)).unwrap().association,
            Association::Resolved(at7.entity(second).unwrap().episode)
        );
        assert_eq!(
            v.aircraft.unwrap().freshness(7),
            Freshness::LastKnown { age_ms: 1 }
        );
        assert_eq!(*world(8), r.final_state);
        // Histories: every event naming each full ID, and the slot's refs.
        let kinds = |id| {
            r.entity_history(id)
                .map(|e| {
                    format!("{:?}", e.value)
                        .split([' ', '('])
                        .next()
                        .unwrap()
                        .to_owned()
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            kinds(first),
            [
                "EntityCreated",
                "VehicleIdentified",
                "UnitIndexChanged",
                "OwnerClaimChanged",
                "OwnedUnitObserved",
                "UnitStatusObserved",
                "UnitStatusObserved",
                "VehicleDied",
                "VehicleRemoved",
                "EntityRemoved"
            ]
        );
        assert_eq!(kinds(second).last().unwrap(), "OwnedUnitObserved");
        let refs: Vec<_> = r
            .player_history(PlayerSlot(1))
            .map(|e| e.value.entity())
            .collect();
        assert_eq!(refs, [Some(first), Some(second)]);
    }
}

#[test]
fn untimed_samples_missing_context_and_track_caps_stay_explicit() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    let format = FORMAT_18C2D;
    let unit = EntityId(60 << 10);
    let raw = motion();
    let delta = zero_delta(&raw);
    let p0 = part(
        format,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, None, create(unit, true, 1, -1, 0)),
            (AircraftSmall, None, aircraft_at(format, 1, [1.0, 0.0, 0.0])),
            // A delta whose base was never recorded: no motion, no track point.
            (Mpi, Some(3), ground(format, id::GROUND_SYNC, 81, 1, &delta)),
            (
                AircraftSmall,
                Some(5),
                aircraft_at(format, 1, [2.0, 0.0, 0.0]),
            ),
            end(5),
        ],
    );
    let r = reconstruct(
        &Recording::open([&p0[..]], Limits::default()).unwrap(),
        Options {
            snapshot_times_ms: vec![4, 5, 9],
            max_track_points: 1,
            ..Options::default()
        },
    )
    .unwrap();
    // The untimed first sample is kept with its default clock marked.
    let track = &r.tracks[0];
    assert_eq!(positions(track), [(None, 1.0)]);
    assert_eq!(
        track.points[0].at.timestamp_origin,
        TimestampOrigin::InitialPartDefault
    );
    assert_eq!(r.coverage.omitted_track_points, 1);
    assert_eq!(r.coverage.issues[&Issue::MissingGroundBase].count, 1);
    let at4 = r.snapshot(4).unwrap();
    assert_eq!(at4.status, CutoffStatus::IncludesUntimedPackets);
    let v = at4.state.as_ref().unwrap().entity(unit).unwrap();
    let v = v.vehicle.as_ref().unwrap();
    assert_eq!(v.aircraft.unwrap().freshness(4), Freshness::Untimed);
    assert!(v.ground_f074.is_none() && v.state.map(|o| o.value).is_none());
    // The cap limits retained points, not world state.
    let at5 = r.snapshot(5).unwrap().state.as_ref().unwrap();
    let v = at5.entity(unit).unwrap().vehicle.as_ref().unwrap();
    assert_eq!(v.aircraft.unwrap().value.position, [2.0, 0.0, 0.0]);
    // A cutoff beyond the recording gets no state.
    let after = r.snapshot(9).unwrap();
    assert_eq!(after.status, CutoffStatus::BeyondObservedTime);
    assert!(after.state.is_none());
}

#[test]
fn track_filters_id_reuse_and_unlocatable_snapshots() {
    use PacketType::{AircraftSmall, Ecs};
    let format = FORMAT_18C2D;
    let (kept, other) = (EntityId(70 << 10), EntityId(71 << 10));
    let base = vec![
        (Ecs, Some(1), create(kept, true, 1, -1, 0)),
        (Ecs, Some(1), create(other, false, 2, -1, 0)),
        (
            AircraftSmall,
            Some(2),
            aircraft_at(format, 1, [1.0, 0.0, 0.0]),
        ),
        (
            AircraftSmall,
            Some(2),
            aircraft_at(format, 2, [2.0, 0.0, 0.0]),
        ),
        (Ecs, Some(3), destroy(kept)),
        // The same full ID opens a new episode with its own track.
        (Ecs, Some(4), create(kept, false, 1, -1, 0)),
        (
            AircraftSmall,
            Some(5),
            aircraft_at(format, 1, [3.0, 0.0, 0.0]),
        ),
    ];
    let options = Options {
        snapshot_times_ms: vec![2, 5],
        max_track_points: 100,
        track_entities: Some([kept].into()),
        ..Options::default()
    };
    let run = |packets: Vec<Packet>| {
        let p0 = part(format, 0, SERVER_PLAYER_NO, packets);
        reconstruct(
            &Recording::open([&p0[..]], Limits::default()).unwrap(),
            options.clone(),
        )
    };
    let r = run([base.clone(), vec![end(5)]].concat()).unwrap();
    assert_eq!(r.tracks.len(), 2);
    assert!(r.tracks.iter().all(|t| t.episode.entity == kept));
    assert_ne!(r.tracks[0].episode, r.tracks[1].episode);
    assert_eq!(positions(&r.tracks[0]), [(Some(2), 1.0)]);
    assert_eq!(positions(&r.tracks[1]), [(Some(5), 3.0)]);
    // Filtering limits retained tracks, not world state.
    let at2 = r.snapshot(2).unwrap().state.as_ref().unwrap();
    let other_state = at2.entity(other).unwrap().vehicle.as_ref().unwrap();
    assert_eq!(
        other_state.aircraft.unwrap().value.position,
        [2.0, 0.0, 0.0]
    );

    // A clock that goes back from 5 to 2 ms withdraws the snapshot at 2 ms, which was
    // taken before. The one at 5 ms has what followed.
    let regressed =
        run([base.clone(), vec![(Ecs, Some(2), destroy(other)), end(5)]].concat()).unwrap();
    let at2 = regressed.snapshot(2).unwrap();
    assert_eq!(
        (at2.status, at2.state.is_none()),
        (CutoffStatus::ClockRegression, true)
    );
    let at5 = regressed.snapshot(5).unwrap().state.as_ref().unwrap();
    assert!(at5.entity(other).is_none() && at5.entity(kept).is_some());
    assert_eq!(regressed.regressed_times(), std::slice::from_ref(&(2..5)));
    // A stream that ends without its continuation has an incomplete tail.
    let incomplete = run([base.clone(), vec![next(1)]].concat()).unwrap();
    let at5 = incomplete.snapshot(5).unwrap();
    assert_eq!(at5.status, CutoffStatus::IncompleteTail);
    assert!(at5.state.is_none());
    // Cloned snapshot states are bounded in total.
    let p0 = part(format, 0, SERVER_PLAYER_NO, [base, vec![end(5)]].concat());
    let limited = reconstruct(
        &Recording::open([&p0[..]], Limits::default()).unwrap(),
        Options {
            max_snapshot_states: 3,
            ..options
        },
    );
    assert!(matches!(
        limited.map_err(|e| e.cause),
        Err(Error::LimitExceeded { .. })
    ));
}

#[test]
fn wire_delta_can_use_unbound_base_but_not_another_streams_history() {
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        use PacketType::{Ecs, Mpi};
        let raw = motion();
        let delta = zero_delta(&raw);
        let a = EntityId(1 << 10);
        let b = EntityId(2 << 10);
        let p0 = part(
            format,
            0,
            0,
            vec![
                (Mpi, Some(10), ground(format, id::GROUND_SYNC, 80, 0, &raw)),
                (Ecs, None, create(a, true, 7, -1, 3)),
                next(1),
            ],
        );
        let p1 = part(
            format,
            1,
            0,
            vec![
                (
                    Mpi,
                    Some(10),
                    ground(format, id::CLIENT_GROUND_SYNC, 81, 1, &delta),
                ),
                (Mpi, None, ground(format, id::GROUND_SYNC, 81, 1, &delta)),
                (
                    Mpi,
                    None,
                    ground(format, id::CLIENT_GROUND_SYNC, 80, 0, &raw),
                ),
                (Ecs, Some(11), create(b, false, 7, -1, 3)),
                (Mpi, None, ground(format, id::GROUND_SYNC, 82, 1, &delta)),
                (Ecs, Some(12), destroy(a)),
                (Mpi, None, ground(format, id::GROUND_SYNC, 83, 1, &delta)),
                (
                    Mpi,
                    Some(13),
                    ground(format, id::CLIENT_GROUND_SYNC, 81, 1, &delta),
                ),
                end(13),
            ],
        );
        let recording = Recording::open([p1, p0], Limits::default()).unwrap();
        let r = reconstruct(
            &recording,
            Options {
                max_events: 2,
                ..Options::default()
            },
        )
        .unwrap();
        assert_eq!(r.coverage.issues[&Issue::MissingGroundBase].count, 1);
        assert_eq!(r.coverage.issues[&Issue::UnitIndexUnbound].count, 1);
        assert_eq!(r.coverage.issues[&Issue::UnitIndexAmbiguous].count, 2); // binding and sample
        assert_eq!(r.coverage.metrics[&Metric::GroundSampleResolved], 4);
        assert_eq!(r.coverage.metrics[&Metric::GroundSampleUnresolved], 2);
        assert!(r.final_state.entity(a).is_none());
        let v = r.final_state.entity(b).unwrap().vehicle.as_ref().unwrap();
        let g = v.ground_f074.unwrap();
        assert_eq!(g.value.source, GroundSource::F074);
        assert_eq!(g.at.time_ms, 12);
        assert_eq!(g.provenance, Provenance::Reconstructed);
        assert_eq!(
            g.value.position,
            wrpl::ground_sync::Position::Absolute([4.0, 5.0, 6.0])
        );
        let g = v.ground_f073.unwrap();
        assert_eq!(g.value.source, GroundSource::F073);
        assert_eq!(g.at.time_ms, 13); // the sample at 10 belonged to the removed episode
        assert_eq!(g.provenance, Provenance::Reconstructed);
        assert_eq!(r.events.len(), 2);
        assert!(r.coverage.omitted_events > 0);
    }
}

#[test]
fn replication_omissions_preserve_evidence_but_malformed_fields_withdraw_it() {
    use PacketType::{AircraftSmall, Ecs, Mpi};
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let entity = EntityId(1 << 10);
        let update = |values: &[_]| update_storage(entity, fields(values));
        let p0 = part(
            format,
            0,
            0,
            vec![
                (Ecs, Some(10), create(entity, true, 7, 3, 0)),
                (Mpi, None, owned(3, entity)),
                (Ecs, Some(20), update(&[(3, &[0], 8)])), // index and owner omitted
                (AircraftSmall, None, aircraft(format, 7)),
                (
                    Ecs,
                    Some(30),
                    update(&[(0, &[7], 8), (13, &[3], 8), (14, &[0x80], 1)]),
                ),
                (AircraftSmall, None, aircraft(format, 7)),
                (
                    Ecs,
                    Some(40),
                    update(&[(0, &7u32.to_le_bytes(), 32), (13, &3i32.to_le_bytes(), 32)]),
                ),
                (Ecs, Some(50), update(&[(14, &[0x80], 1)])),
                (Ecs, Some(60), update(&[(14, &[0x80], 8)])), // present but not a single bit
                end(60),
            ],
        );
        let r = reconstruct(
            &Recording::open([p0], Limits::default()).unwrap(),
            Options {
                summary_times_ms: vec![20, 30, 40, 50, 60],
                ..Options::default()
            },
        )
        .unwrap();
        let resolved: Vec<_> = r
            .summaries
            .iter()
            .map(|s| s.state.unwrap().resolved_associations)
            .collect();
        assert_eq!(resolved, [1, 0, 0, 1, 0]);
        assert_eq!(r.coverage.issues[&Issue::MalformedUnitIndex].count, 1);
        assert_eq!(r.coverage.issues[&Issue::MalformedOwnerSlot].count, 1);
        assert_eq!(r.coverage.issues[&Issue::MalformedOwnerCurrent].count, 1);
        assert_eq!(r.coverage.metrics[&Metric::AircraftSampleResolved], 1);
        assert_eq!(r.coverage.metrics[&Metric::AircraftSampleUnresolved], 1);
        assert_eq!(r.coverage.metrics[&Metric::VehicleStorageUpdated], 5);
        let v = r
            .final_state
            .entity(entity)
            .unwrap()
            .vehicle
            .as_ref()
            .unwrap();
        assert_eq!(v.aircraft.unwrap().at.time_ms, 20);
        assert_eq!(v.unit_index.unwrap().value.get(), 7);
        assert!(v.is_owner_current.is_none());
    }
}

#[test]
fn untimed_cutoff_diagnostics_distinguish_state_gaps_and_ignored_packets() {
    use PacketType::{Ecs, Mpi};
    let format = FORMAT_18C2D;
    let run = |prefix| {
        let first = (Mpi, None, mpi(id::REFLECTABLES_UNCOMPRESSED, &[0, 0]));
        let p0 = part(format, 0, 0, [vec![first], prefix, vec![end(10)]].concat());
        reconstruct(
            &Recording::open([p0], Limits::default()).unwrap(),
            Options {
                summary_times_ms: vec![5, 10],
                ..Options::default()
            },
        )
        .unwrap()
    };
    let no_update = run(vec![]);
    assert!(
        no_update
            .summaries
            .iter()
            .all(|s| s.status == CutoffStatus::ObservedPrefix)
    );
    assert!(
        !no_update
            .coverage
            .issues
            .contains_key(&Issue::UntimedStatePacket)
    );
    let state = run(vec![(Ecs, None, create(EntityId(1 << 10), true, 7, -1, 0))]);
    assert!(
        state
            .summaries
            .iter()
            .all(|s| s.status == CutoffStatus::IncludesUntimedPackets)
    );
    assert_eq!(state.summaries[0].state.unwrap().live_vehicles, 1);
    assert_eq!(state.coverage.issues[&Issue::UntimedStatePacket].count, 1);
    let gap = run(vec![(
        Mpi,
        None,
        mpi(id::REFLECTABLES_UNCOMPRESSED, &[1, 0]),
    )]);
    assert_eq!(
        gap.summaries[0].status,
        CutoffStatus::IncludesUntimedPackets
    );
    assert_eq!(
        gap.coverage.issues[&Issue::UntimedStatePacket]
            .first
            .packet_index_in_part,
        1
    );
    assert_eq!(gap.coverage.issues[&Issue::ReflectionDecode].count, 1);
}

#[test]
fn reports_incomplete_and_regressing_clocks_without_extrapolation() {
    let format = FORMAT_18C2D;
    let eid = EntityId(1 << 10);
    let run = |packets, max_entities| {
        reconstruct(
            &Recording::open(
                [part(format, 0, SERVER_PLAYER_NO, packets)],
                Limits::default(),
            )
            .unwrap(),
            Options {
                summary_times_ms: vec![0, 10, 20],
                max_entities,
                ..Options::default()
            },
        )
    };
    let p = run(
        vec![
            (PacketType::Ecs, None, create(eid, true, 7, 3, 0)),
            (PacketType::StartMarker, Some(10), vec![]),
            next(1),
        ],
        1,
    )
    .unwrap();
    assert_eq!(
        p.completion.outcome,
        StreamOutcome::MissingContinuation {
            from_part: 0,
            target_part: 1
        }
    );
    assert_eq!(p.summaries[0].status, CutoffStatus::IncludesUntimedPackets);
    assert_eq!(p.summaries[0].state.unwrap().through_ms, None);
    assert_eq!(p.summaries[1].status, CutoffStatus::IncompleteTail);
    assert_eq!(p.summaries[2].status, CutoffStatus::BeyondObservedTime);
    let r = run(
        vec![
            (PacketType::StartMarker, Some(20), vec![]),
            (PacketType::Ecs, Some(10), create(eid, true, 7, 3, 0)),
            end(20),
            (PacketType::Ecs, None, destroy(eid)),
        ],
        1,
    )
    .unwrap();
    // Nothing is before 10 ms, 10 ms is before one packet and after another, and at 20 ms
    // all are past.
    let found = r.summaries.iter();
    let found: Vec<_> = found
        .map(|s| (s.status, s.state.map(|s| s.live_entities)))
        .collect();
    let prefix = CutoffStatus::ObservedPrefix;
    assert_eq!(
        found,
        [
            (prefix, Some(0)),
            (CutoffStatus::ClockRegression, None),
            (prefix, Some(1))
        ]
    );
    assert!(r.final_state.entity(eid).is_some());
    assert_eq!(r.coverage.issues[&Issue::AfterPartBoundary].count, 1);
    let limited = run(
        vec![
            (PacketType::Ecs, Some(10), create(eid, true, 7, 3, 0)),
            (PacketType::Ecs, None, destroy(eid)),
            (
                PacketType::Ecs,
                None,
                create(EntityId(2 << 10), false, 7, 3, 0),
            ),
            end(10),
        ],
        1,
    );
    assert!(matches!(
        limited.map_err(|e| e.cause),
        Err(Error::LimitExceeded {
            what: "reconstruction ECS slots",
            limit: 1,
            ..
        })
    ));
}

#[test]
fn unresolvable_ground_records_change_nothing_and_wire_history_crosses_generations() {
    use PacketType::{Ecs, Mpi};
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let raw = motion();
        let delta = zero_delta(&raw);
        // Valid RLE for a single byte: too short for a unit state.
        let short = [0b0000_0110, 0xde];
        let (first, second) = (EntityId(5 << 10), EntityId(5 << 10 | 1));
        let packets = vec![
            // Recorded before the creation that binds its index. Still a wire
            // base.
            (Mpi, Some(10), ground(format, id::GROUND_SYNC, 80, 0, &raw)),
            (Ecs, Some(11), create(first, true, 7, -1, 3)),
            (Ecs, None, update_storage(first, fields(&[(4, &[8], 8)]))),
            (
                Mpi,
                Some(12),
                ground(format, id::GROUND_SYNC, 81, 1, &delta),
            ),
            (
                Mpi,
                Some(13),
                ground(format, id::GROUND_SYNC, 90, 2, &delta),
            ),
            (
                Mpi,
                Some(14),
                ground(format, id::GROUND_SYNC, 82, 1, &short),
            ),
            (Ecs, Some(15), destroy(first)),
            (Ecs, Some(16), create(second, false, 7, -1, 3)),
            (
                Mpi,
                Some(17),
                ground(format, id::GROUND_SYNC, 83, 2, &delta),
            ),
            end(17),
        ];
        let p0 = part(format, 0, SERVER_PLAYER_NO, packets);
        let options = Options {
            max_track_points: 16,
            snapshot_times_ms: vec![14],
            ..Options::default()
        };
        let r = reconstruct(
            &Recording::open([&p0[..]], Limits::default()).unwrap(),
            options.clone(),
        )
        .unwrap();
        for issue in [
            Issue::UnitIndexUnbound,
            Issue::MissingGroundBase,
            Issue::GroundDecode,
        ] {
            assert_eq!(r.coverage.issues[&issue].count, 1, "{issue:?}");
        }
        assert_eq!(r.coverage.metrics[&Metric::GroundSampleResolved], 2);
        assert_eq!(r.coverage.metrics[&Metric::GroundSampleUnresolved], 1);
        // One point per generation. The second resolves against a base
        // recorded while the first generation held the index.
        let times: Vec<_> = r
            .tracks
            .iter()
            .map(|t| {
                let p = &t.points[..];
                assert_eq!(p.len(), 1);
                assert_eq!(p[0].provenance, Provenance::Reconstructed);
                (t.episode.entity, p[0].at.time_ms)
            })
            .collect();
        assert_eq!(times, [(first, 12), (second, 17)]);
        // Version 9 disagrees with the stored version 8. This does not
        // discard a recorded sample, and the new episode has no stored version.
        let at14 = r.snapshot(14).unwrap().state.as_ref().unwrap();
        let v = at14.entity(first).unwrap().vehicle.as_ref().unwrap();
        assert_eq!(v.unit_version.unwrap().value, 8);
        let g = v.ground_f074.unwrap();
        assert_eq!((g.value.unit_version, g.at.time_ms), (9, 12));
        let v = r
            .final_state
            .entity(second)
            .unwrap()
            .vehicle
            .as_ref()
            .unwrap();
        assert!(v.unit_version.is_none());
        let g = v.ground_f074.unwrap();
        assert_eq!(
            g.value.position,
            wrpl::ground_sync::Position::Absolute([4.0, 5.0, 6.0])
        );
        assert_eq!(g.at.time_ms, 17);
        // The wire history budget is a hard limit.
        let limited = reconstruct(
            &Recording::open(
                [&p0[..]],
                Limits {
                    max_ground_history: 64,
                    ..Limits::default()
                },
            )
            .unwrap(),
            options,
        );
        assert!(matches!(
            limited.map_err(|e| e.cause),
            Err(Error::LimitExceeded {
                what: "ground sync history",
                ..
            })
        ));
    }
}

/// Parts 0, 1 (ordinary prefix), 2 (seek snapshot at 30 ms) and 3 (successor).
/// Vehicle `a` (index 7, owner slot 3) exists before the entry and is
/// removed after it. `b` and `d` are created after it, `d` with a player ref
/// in the prefix and the snapshot that precedes its creation.
fn seek_recording(format: u32) -> [Vec<u8>; 4] {
    use PacketType::{AircraftSmall, Ecs, Mpi, StartMarker};
    let (a, b, d) = (EntityId(60 << 10), EntityId(61 << 10), EntityId(62 << 10));
    let raw = motion();
    let delta = zero_delta(&raw);
    let p0 = part(
        format,
        0,
        SERVER_PLAYER_NO,
        vec![
            (Ecs, Some(10), create(a, true, 7, 3, 0)),
            (Mpi, None, owned(3, a)),
            (Mpi, None, status(a, 0)),
            (AircraftSmall, Some(11), aircraft(format, 7)),
            next(1),
        ],
    );
    let p1 = part(
        format,
        1,
        SERVER_PLAYER_NO,
        vec![
            (Mpi, Some(20), ground(format, id::GROUND_SYNC, 80, 0, &raw)),
            (Mpi, Some(25), status(a, 2)),
            (Mpi, None, owned(5, d)),
            (
                Mpi,
                Some(30),
                ground(format, id::GROUND_SYNC, 81, 1, &delta),
            ),
            next(3),
        ],
    );
    // The bulk export at the rotation instant: reflected state only.
    let p2 = part(
        format,
        2,
        SERVER_PLAYER_NO,
        vec![
            (Mpi, Some(30), owned(3, a)),
            (Mpi, None, status(a, 2)),
            (Mpi, None, owned(5, d)),
            (StartMarker, Some(30), vec![]),
            next(3),
        ],
    );
    let p3 = part(
        format,
        3,
        SERVER_PLAYER_NO,
        vec![
            // Template 0 was defined in part 0.
            (Ecs, Some(30), create(b, false, 8, 4, 0)),
            (Mpi, None, owned(4, b)),
            (Mpi, None, status(b, 0)),
            (AircraftSmall, Some(31), aircraft(format, 7)),
            // Base 81 was recorded before the entry.
            (Mpi, None, ground(format, id::GROUND_SYNC, 82, 1, &delta)),
            (Mpi, Some(32), ground(format, id::GROUND_SYNC, 90, 0, &raw)),
            (Mpi, None, ground(format, id::GROUND_SYNC, 91, 1, &delta)),
            (Mpi, Some(33), status(a, 0)),
            (Ecs, Some(34), destroy(a)),
            (Mpi, None, status(a, 1)),
            (Ecs, Some(35), create(d, false, 9, 5, 0)),
            end(36),
        ],
    );
    [p0, p1, p2, p3]
}

#[test]
fn seek_entry_initializes_reflected_state_and_reports_missing_context() {
    use wrpl_reconstruct::{Boundary, Entry, reconstruct_from_seek};
    let (a, b, d) = (EntityId(60 << 10), EntityId(61 << 10), EntityId(62 << 10));
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let parts = seek_recording(format);
        let rec = Recording::open(parts.iter().map(|p| &p[..]), Limits::default()).unwrap();
        let entry = Boundary::PartStart(3);
        let after_b = Boundary::AfterPacket { part: 3, index: 0 };
        let options = Options {
            summary_times_ms: vec![5, 30, 36],
            boundaries: vec![
                Boundary::PartEnd(3),
                after_b,
                entry,
                Boundary::PartStart(1),
                Boundary::AfterPacket { part: 3, index: 99 },
            ],
            ..Options::default()
        };
        let ordinary = reconstruct(&rec, options.clone()).unwrap();
        let seek = reconstruct_from_seek(&rec, 2, options.clone()).unwrap();

        // Boundary requests are sorted and deduplicated. Unreached ones have
        // no state. They do not change any other output.
        let plain = reconstruct(&rec, Options::default()).unwrap();
        assert_eq!(ordinary.events, plain.events);
        assert_eq!(ordinary.coverage, plain.coverage);
        assert_eq!(ordinary.entry, Entry::Ordinary);
        let reached = |r: &wrpl_reconstruct::Report| -> Vec<(Boundary, bool)> {
            r.boundaries
                .iter()
                .map(|b| (b.boundary, b.state.is_some()))
                .collect()
        };
        assert_eq!(
            reached(&ordinary),
            [
                (Boundary::PartStart(1), true),
                (entry, true),
                (after_b, true),
                (Boundary::AfterPacket { part: 3, index: 99 }, false),
                (Boundary::PartEnd(3), true),
            ]
        );
        assert_eq!(
            reached(&seek),
            [
                (Boundary::PartStart(1), false),
                (entry, true),
                (after_b, true),
                (Boundary::AfterPacket { part: 3, index: 99 }, false),
                (Boundary::PartEnd(3), true),
            ]
        );
        let Entry::Seek(info) = seek.entry else {
            panic!("expected a seek entry");
        };
        assert_eq!((info.anchor_part, info.time_ms), (2, Some(30)));
        // The successor's first packet follows the snapshot's five.
        assert_eq!(info.continuation_packet, Some(5));
        assert_eq!(seek.completion.visited_parts, [2, 3]);
        assert_eq!(seek.completion.unvisited_ordinary_parts, [0, 1]);
        // Unvisited parts before the anchor are expected in a seek entry, but
        // its state is partial: never a clean complete reconstruction.
        assert!(!ordinary.is_partial());
        assert!(!seek.is_clean() && seek.is_partial());
        assert!(seek.visited_stream_is_clean());
        assert!(!seek.completion.is_clean_complete());
        // Every state carries its scope.
        let partial = StateScope::SinceSeekEntry { anchor_part: 2 };
        assert_eq!(seek.final_state.summary.scope, partial);
        assert!(
            seek.summaries
                .iter()
                .filter_map(|s| s.state)
                .all(|s| s.scope == partial)
        );
        assert!(
            seek.boundaries
                .iter()
                .filter_map(|b| b.state.as_ref())
                .all(|w| w.summary.scope == partial)
        );
        assert_eq!(ordinary.final_state.summary.scope, StateScope::FromStart);
        assert!(
            ordinary
                .boundaries
                .iter()
                .filter_map(|b| b.state.as_ref())
                .all(|w| w.summary.scope == StateScope::FromStart)
        );

        // At the entry boundary the snapshot supplies the ordinary player refs
        // and the latest reflected lifecycle, keyed by full ECS ID, but no
        // episode, vehicle or association.
        let state = |r: &wrpl_reconstruct::Report, b: Boundary| {
            r.boundaries
                .iter()
                .find(|s| s.boundary == b)
                .and_then(|s| s.state.clone())
                .unwrap()
        };
        let (o, s) = (state(&ordinary, entry), state(&seek, entry));
        let refs = |w: &wrpl_reconstruct::WorldState| -> Vec<(u16, EntityId)> {
            w.players
                .iter()
                .map(|p| (p.slot.0, p.owned_unit.value))
                .collect()
        };
        assert_eq!(refs(&s), refs(&o));
        assert_eq!(refs(&s), [(3, a), (5, d)]);
        let vehicle = o.entity(a).unwrap().vehicle.as_ref().unwrap();
        assert_eq!(vehicle.state.unwrap().value, UnitState::Dead);
        assert!(vehicle.ground_f074.is_some() && vehicle.aircraft.is_some());
        assert!(s.entities.is_empty());
        assert_eq!(s.unattached.len(), 1);
        assert_eq!(s.unattached[0].entity, a);
        assert_eq!(s.unattached[0].episode, None);
        assert_eq!(s.unattached[0].state.value, UnitState::Dead);
        assert_eq!(
            s.player(PlayerSlot(3)).unwrap().association,
            Association::Unresolved(AssociationGap::EntityAtObservation(EntityGap::BeforeEntry))
        );
        assert_eq!(o.summary.resolved_associations, 1);
        assert_eq!(s.summary.resolved_associations, 0);

        // A creation after the entry opens the same episode in both traversals.
        let (o, s) = (state(&ordinary, after_b), state(&seek, after_b));
        let created = |w: &wrpl_reconstruct::WorldState| -> Vec<(EntityId, u16, u64)> {
            w.entities
                .iter()
                .map(|e| {
                    let c = e.created;
                    (e.episode.entity, c.part_number, c.packet_index_in_part)
                })
                .collect()
        };
        assert_eq!(created(&s), [(b, 3, 0)]);
        assert!(created(&o).contains(&(b, 3, 0)));
        // ...but its construction is not decoded, unlike the ordinary one.
        assert!(o.entity(b).unwrap().vehicle.is_some());
        assert!(s.entity(b).unwrap().vehicle.is_none());

        // End of the recording.
        let w = state(&seek, Boundary::PartEnd(3));
        assert_eq!(
            w.entities
                .iter()
                .map(|e| e.episode.entity)
                .collect::<Vec<_>>(),
            [b, d]
        );
        // `b`'s status is kept with its episode. `a`'s ended with its removal.
        assert_eq!(w.unattached.len(), 1);
        assert_eq!(
            (w.unattached[0].entity, w.unattached[0].state.value),
            (b, UnitState::Alive)
        );
        assert!(w.unattached[0].episode.is_some());
        // Ordinary traversal binds the pending ref to `d`'s first creation.
        // The seek entry cannot tell that creation from a reuse of an ID
        // removed before the entry, so the ref stays missing context.
        let bound = |r: &wrpl_reconstruct::Report| {
            r.events
                .iter()
                .any(|e| matches!(e.value, EventKind::OwnedUnitBound { .. }))
        };
        assert!(bound(&ordinary) && !bound(&seek));
        assert_eq!(
            seek.final_state
                .player(PlayerSlot(5))
                .map(|p| p.association),
            Some(Association::Unresolved(
                AssociationGap::EntityAtObservation(EntityGap::BeforeEntry)
            ))
        );
        assert!(seek.final_state.entity(d).is_some());
        assert!(seek.final_state.entity(a).is_none());
        let metric = |m| seek.coverage.metrics.get(&m).copied().unwrap_or(0);
        let issue = |i| seek.coverage.issues.get(&i).map_or(0, |c| c.count);
        assert_eq!(metric(Metric::PreEntryEntityRemoved), 1);
        assert_eq!(metric(Metric::UnattachedStatusObserved), 3);
        assert_eq!(metric(Metric::AircraftSampleResolved), 0);
        assert_eq!(metric(Metric::GroundSampleResolved), 0);
        assert_eq!(issue(Issue::EcsRegistryBeforeEntry), 2);
        // The aircraft body and two resolvable ground records lack a binding.
        assert_eq!(issue(Issue::UnitIndexBeforeEntry), 3);
        assert_eq!(issue(Issue::GroundBaseBeforeEntry), 1);
        assert_eq!(issue(Issue::EntityRemoved), 1);
        assert_eq!(issue(Issue::ReferenceIdentityBeforeEntry), 1);
        for absent in [
            Issue::EntityNotObserved,
            Issue::UnobservedRemoval,
            Issue::MissingGroundBase,
            Issue::UnitIndexUnbound,
        ] {
            assert_eq!(issue(absent), 0, "{absent:?}");
        }
        // The ordinary reference resolves the same records.
        let metric = |m| ordinary.coverage.metrics.get(&m).copied().unwrap_or(0);
        assert_eq!(metric(Metric::GroundSampleResolved), 5);
        assert_eq!(metric(Metric::AircraftSampleResolved), 2);

        // Clock cutoffs before the snapshot are not located. The rest are.
        let statuses: Vec<_> = seek.summaries.iter().map(|s| s.status).collect();
        assert_eq!(
            statuses,
            [
                CutoffStatus::BeforeEntry,
                CutoffStatus::ObservedPrefix,
                CutoffStatus::ObservedPrefix
            ]
        );
        assert!(seek.summaries[0].state.is_none());
        assert_eq!(seek.summaries[2].state.unwrap().live_entities, 2);

        // Only a present seek snapshot can be entered.
        for anchor in [0, 1, 3, 4] {
            assert!(matches!(
                reconstruct_from_seek(&rec, anchor, Options::default()).map_err(|e| e.cause),
                Err(Error::BadLayout(_))
            ));
        }
    }
}

#[test]
fn seek_entry_tail_and_history_gaps_stay_explicit() {
    use wrpl_reconstruct::{Boundary, reconstruct_from_seek};
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let [p0, p1, p2, p3] = seek_recording(format);
        let options = Options {
            summary_times_ms: vec![31],
            snapshot_times_ms: vec![31],
            ..Options::default()
        };
        // Without its successor, the snapshot's state is all there is. A
        // cutoff after it falls in an incomplete tail.
        let alone = Recording::open([&p2[..]], Limits::default()).unwrap();
        let r = reconstruct_from_seek(&alone, 2, options.clone()).unwrap();
        assert_eq!(
            r.completion.outcome,
            StreamOutcome::MissingContinuation {
                from_part: 2,
                target_part: 3
            }
        );
        assert_eq!(r.summaries[0].status, CutoffStatus::BeyondObservedTime);
        assert_eq!(r.final_state.summary.player_slots, 2);
        assert_eq!(r.final_state.unattached.len(), 1);
        // The snapshot budget counts players and unattached states too.
        let bounded = |max_snapshot_states| {
            let options = Options {
                boundaries: vec![Boundary::PartEnd(2)],
                max_snapshot_states,
                ..Options::default()
            };
            reconstruct_from_seek(&alone, 2, options)
        };
        assert!(bounded(3).is_ok());
        assert!(matches!(
            bounded(2).map_err(|e| e.cause),
            Err(Error::LimitExceeded { .. })
        ));
        // A clock that goes back withdraws the cutoffs that it goes over, not the
        // reason for cutoffs before the entry.
        let regressing = part(
            format,
            3,
            SERVER_PLAYER_NO,
            vec![
                (PacketType::StartMarker, Some(40), vec![]),
                (PacketType::StartMarker, Some(35), vec![]),
                end(41),
            ],
        );
        let regressed = reconstruct_from_seek(
            &Recording::open([&p2[..], &regressing], Limits::default()).unwrap(),
            2,
            Options {
                summary_times_ms: vec![5, 32, 35, 40],
                ..Options::default()
            },
        )
        .unwrap();
        let cutoffs: Vec<_> = regressed
            .summaries
            .iter()
            .map(|s| (s.status, s.state.is_some()))
            .collect();
        assert_eq!(
            cutoffs,
            [
                (CutoffStatus::BeforeEntry, false),
                (CutoffStatus::ObservedPrefix, true),
                (CutoffStatus::ClockRegression, false),
                (CutoffStatus::ObservedPrefix, true)
            ]
        );
        // Earlier parts change nothing in a seek entry.
        let all = Recording::open([&p0[..], &p1, &p2, &p3], Limits::default()).unwrap();
        let without_prefix = Recording::open([&p2[..], &p3], Limits::default()).unwrap();
        let x = reconstruct_from_seek(&all, 2, options.clone()).unwrap();
        let y = reconstruct_from_seek(&without_prefix, 2, options.clone()).unwrap();
        assert_eq!(x.events, y.events);
        assert_eq!(x.summaries, y.summaries);
        assert_eq!(x.snapshots, y.snapshots);
        assert_eq!(x.coverage, y.coverage);
        assert_eq!(x.completion.unvisited_ordinary_parts, [0, 1]);
        assert!(y.completion.unvisited_ordinary_parts.is_empty());
        // An ordinary traversal of the same parts stops at the missing part 0
        // and never enters the snapshot.
        let r = reconstruct(&without_prefix, options).unwrap();
        assert_eq!(
            r.completion.outcome,
            StreamOutcome::MissingStartPart { expected: 0 }
        );
        assert_eq!(r.final_state.summary.player_slots, 0);
    }
}

#[test]
fn seek_entry_bounds_unattached_state_and_never_rebinds_removed_ids() {
    use PacketType::{Ecs, Mpi, StartMarker};
    use wrpl_reconstruct::{Entry, reconstruct_from_seek};
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let x = EntityId(70 << 10);
        let (old, new) = (EntityId(80 << 10), EntityId(80 << 10 | 1));
        // An untimed snapshot: its refs and three statuses have no clock. A
        // stray timed packet after its link is ignored, clock included.
        let p2 = part(
            format,
            2,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, None, owned(5, x)),
                (Mpi, None, owned(6, old)),
                (Mpi, None, status(x, 0)),
                (Mpi, None, status(EntityId(71 << 10), 0)),
                (Mpi, None, status(EntityId(72 << 10), 2)),
                (StartMarker, None, vec![]),
                next(3),
                (Mpi, Some(500), status(x, 1)),
            ],
        );
        let p3 = part(
            format,
            3,
            SERVER_PLAYER_NO,
            vec![
                // `x` existed before the entry. Its removal ends the pending
                // ref, so the reuse of the same full ID does not bind it.
                (Ecs, Some(50), destroy(x)),
                (Ecs, Some(51), create(x, true, 3, 5, 0)),
                // The same holds after a newer generation of the slot appeared.
                (Ecs, None, create(new, false, 4, 6, 0)),
                (Ecs, None, destroy(old)),
                (Ecs, None, destroy(new)),
                (Ecs, None, create(old, false, 4, 6, 0)),
                end(52),
            ],
        );
        let rec = Recording::open([&p2[..], &p3], Limits::default()).unwrap();
        let options = Options {
            summary_times_ms: vec![10, 52],
            ..Options::default()
        };
        let r = reconstruct_from_seek(&rec, 2, options.clone()).unwrap();
        assert!(matches!(r.entry, Entry::Seek(e) if e.time_ms.is_none()));
        // The stray packet and the clock join are boundary anomalies.
        assert!(!r.visited_stream_is_clean());
        assert!(r.completion.anomalies.iter().any(|a| matches!(
            a,
            wrpl::recording::BoundaryAnomaly::PacketAfterBoundary { part: 2, .. }
        )));
        assert!(
            !r.events
                .iter()
                .any(|e| matches!(e.value, EventKind::OwnedUnitBound { .. }))
        );
        assert_eq!(
            r.final_state.player(PlayerSlot(5)).map(|p| p.association),
            Some(Association::Unresolved(
                AssociationGap::EntityAtObservation(EntityGap::BeforeEntry)
            ))
        );
        assert_eq!(
            r.final_state.player(PlayerSlot(6)).map(|p| p.association),
            Some(Association::Unresolved(
                AssociationGap::EntityAtObservation(EntityGap::BeforeEntry)
            ))
        );
        assert_eq!(r.coverage.metrics[&Metric::PreEntryEntityRemoved], 2);
        assert!(!r.coverage.issues.contains_key(&Issue::UnobservedRemoval));
        // The removals identified both refs, so the reuses are not ambiguous.
        assert!(
            !r.coverage
                .issues
                .contains_key(&Issue::ReferenceIdentityBeforeEntry)
        );
        // Without a snapshot clock, an early cutoff is an untimed prefix
        // that includes the snapshot, not a cutoff before the entry.
        assert_eq!(r.summaries[0].status, CutoffStatus::IncludesUntimedPackets);
        assert_eq!(r.summaries[0].state.unwrap().player_slots, 2);
        assert_eq!(r.summaries[1].state.unwrap().live_entities, 2);
        // Retained unattached statuses share the entity limit.
        let limited = reconstruct_from_seek(
            &rec,
            2,
            Options {
                max_entities: 2,
                ..options.clone()
            },
        );
        assert!(matches!(
            limited.map_err(|e| e.cause),
            Err(Error::LimitExceeded {
                what: "reconstruction unattached statuses",
                ..
            })
        ));
        // A seek entry without its successor is not clean.
        let alone = Recording::open([&p2[..]], Limits::default()).unwrap();
        assert!(
            !reconstruct_from_seek(&alone, 2, options)
                .unwrap()
                .visited_stream_is_clean()
        );
    }
}

/// Full-ID reuse across a seek entry. `x` is referenced while live in the
/// prefix, removed before the entry and re-created after it. `y` is first
/// created after the entry. `z` is referenced only after the entry, before
/// its creation. `w`'s generation 0 is created and removed after the entry
/// and its generation 1 is referenced and then created.
#[test]
fn seek_entry_never_binds_refs_whose_identity_predates_the_entry() {
    use PacketType::{Ecs, Mpi, StartMarker};
    use wrpl_reconstruct::reconstruct_from_seek;
    let (x, y, z) = (EntityId(90 << 10), EntityId(91 << 10), EntityId(92 << 10));
    let (w0, w1) = (EntityId(93 << 10), EntityId(93 << 10 | 1));
    let before =
        Association::Unresolved(AssociationGap::EntityAtObservation(EntityGap::BeforeEntry));
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let p0 = part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![
                (Ecs, Some(10), create(x, true, 3, 1, 0)),
                (Mpi, None, owned(1, x)),
                (Mpi, None, owned(2, y)),
                (Ecs, Some(15), destroy(x)),
                next(1),
            ],
        );
        let p1 = part(format, 1, SERVER_PLAYER_NO, vec![next(3)]);
        // The export repeats the stale ref to the removed `x`.
        let p2 = part(
            format,
            2,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(20), owned(1, x)),
                (Mpi, None, owned(2, y)),
                (StartMarker, Some(20), vec![]),
                next(3),
            ],
        );
        let p3 = part(
            format,
            3,
            SERVER_PLAYER_NO,
            vec![
                (Mpi, Some(21), owned(3, z)),
                (Ecs, Some(22), create(w0, false, 6, 4, 0)),
                (Ecs, None, destroy(w0)),
                (Mpi, None, owned(4, w1)),
                (Ecs, Some(25), create(x, false, 4, 1, 0)),
                (Ecs, None, create(y, false, 5, 2, 0)),
                (Ecs, None, create(z, false, 7, 3, 0)),
                (Ecs, None, create(w1, false, 6, 4, 0)),
                // A ref observed while its ID is live names that episode.
                (Mpi, Some(26), owned(3, z)),
                end(27),
            ],
        );
        let rec = Recording::open([&p0[..], &p1, &p2, &p3], Limits::default()).unwrap();
        let ordinary = reconstruct(&rec, Options::default()).unwrap();
        let seek = reconstruct_from_seek(&rec, 2, Options::default()).unwrap();
        let bound = |r: &wrpl_reconstruct::Report| -> Vec<(u16, EntityId)> {
            r.events
                .iter()
                .filter_map(|e| match e.value {
                    EventKind::OwnedUnitBound { slot, episode } => Some((slot.0, episode.entity)),
                    _ => None,
                })
                .collect()
        };
        // The reference never binds the reuse of `x`. It binds the first
        // creations of `y`, `z` and `w1`.
        assert_eq!(bound(&ordinary), [(2, y), (3, z), (4, w1)]);
        assert_eq!(
            ordinary
                .final_state
                .player(PlayerSlot(1))
                .map(|p| p.association),
            Some(Association::Unresolved(AssociationGap::EpisodeEnded))
        );
        let w1_episode = ordinary.final_state.entity(w1).unwrap().episode;
        assert_eq!(
            ordinary
                .final_state
                .player(PlayerSlot(4))
                .map(|p| p.association),
            Some(Association::Resolved(w1_episode))
        );
        // The seek entry binds none of them, `x` included, whose ordinary
        // reference is to the removed episode.
        assert!(bound(&seek).is_empty());
        for slot in [1, 2] {
            assert_eq!(
                seek.final_state
                    .player(PlayerSlot(slot))
                    .map(|p| p.association),
                Some(before)
            );
        }
        // Generation order since the entry does not establish identity.
        assert_eq!(
            seek.final_state
                .player(PlayerSlot(4))
                .map(|p| p.association),
            Some(Association::Unresolved(
                AssociationGap::EntityAtObservation(EntityGap::DifferentGeneration)
            ))
        );
        // A fresh observation of `z` while it is live names that episode.
        let z_episode = seek.final_state.entity(z).unwrap().episode;
        assert!(seek.events.iter().any(|e| matches!(
            e.value,
            EventKind::OwnedUnitObserved { slot: PlayerSlot(3), episode: Some(ep), .. }
                if ep == z_episode
        )));
        assert_eq!(
            seek.final_state
                .player(PlayerSlot(3))
                .map(|p| p.association),
            Some(Association::Unresolved(AssociationGap::MissingUnitStorage))
        );
        let issue = |i| seek.coverage.issues.get(&i).map_or(0, |c| c.count);
        assert_eq!(issue(Issue::ReferenceIdentityBeforeEntry), 4);
        assert_eq!(
            seek.coverage.metrics.get(&Metric::PlayerRefBoundOnCreation),
            None
        );
        let first = seek.coverage.issues[&Issue::ReferenceIdentityBeforeEntry].first;
        assert_eq!((first.part_number, first.packet_index_in_part), (3, 4));
        // The ordinary reference is unaffected by the seek rule.
        assert_eq!(
            ordinary
                .coverage
                .issues
                .get(&Issue::ReferenceIdentityBeforeEntry),
            None
        );
    }
}

#[test]
fn cli_marks_seek_reports_partial() {
    use std::process::Command;
    let dir = std::env::temp_dir().join(format!("wrpl-reconstruct-cli-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let paths: Vec<std::path::PathBuf> = seek_recording(FORMAT_18C2D)
        .iter()
        .enumerate()
        .map(|(i, bytes)| {
            let path = dir.join(format!("{i:04}.wrpl"));
            std::fs::write(&path, bytes).unwrap();
            path
        })
        .collect();
    let run = |args: &[&str], parts: &[std::path::PathBuf]| {
        let out = Command::new(env!("CARGO_BIN_EXE_wrpl-reconstruct"))
            .args(args)
            .args(parts)
            .output()
            .unwrap();
        (out.status.code(), String::from_utf8(out.stdout).unwrap())
    };
    // A seek entry whose visited parts are clean exits 4, not 0, and every
    // summary line names its scope.
    let (code, text) = run(&["--seek-entry", "2", "--at-ms", "36"], &paths);
    assert_eq!(code, Some(4));
    assert!(text.contains(" clean=false "));
    assert!(text.contains("seek visited_clean=true"));
    let summaries: Vec<&str> = text
        .lines()
        .filter(|l| l.starts_with("sample ") || l.starts_with("final "))
        .collect();
    assert_eq!(summaries.len(), 2);
    assert!(
        summaries
            .iter()
            .all(|l| l.contains(" scope=since_seek_part:2 "))
    );
    // Ordinary output carries no scope marker. This fixture's ordinary chain
    // has a boundary timestamp gap, so it is anomalous.
    let (code, text) = run(&["--at-ms", "36"], &paths);
    assert_eq!(code, Some(3));
    assert!(!text.contains("scope="));
    // A seek entry without its successor is anomalous.
    let (code, text) = run(&["--seek-entry", "2"], &paths[2..3]);
    assert_eq!(code, Some(3));
    assert!(text.contains("seek visited_clean=false"));
    std::fs::remove_dir_all(&dir).unwrap();
}

/// A second part of several compressed blocks.
fn two_parts(format: u32) -> [Vec<u8>; 2] {
    let mut noise = 1_u32;
    let mut packets: Vec<Packet> = (0..4_000)
        .map(|i| {
            let data = (0..64).map(|_| {
                noise = noise.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (noise >> 24) as u8
            });
            (PacketType::Chat, Some(1_000 + i), data.collect())
        })
        .collect();
    packets.push(end(5_000));
    [
        part(
            format,
            0,
            SERVER_PLAYER_NO,
            vec![(PacketType::StartMarker, Some(1_000), vec![]), next(1)],
        ),
        part(format, 1, SERVER_PLAYER_NO, packets),
    ]
}

#[test]
fn nothing_from_before_a_missing_part_is_live_after_it() {
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        use PacketType::{AircraftSmall, Ecs, Mpi};
        let [a, b, c] = [9, 10, 11].map(|i| EntityId(i << 10));
        let raw = motion();
        let of = |recorder: i32, to: u16| {
            let first = vec![
                (Ecs, Some(10), create(a, true, 6, 3, 0)),
                (Mpi, Some(20), owned(3, a)),
                (Mpi, Some(30), ground(format, id::GROUND_SYNC, 80, 0, &raw)),
                next(to),
            ];
            let after = vec![
                (PacketType::ReplayHeaderInfo, None, class_sync()),
                (AircraftSmall, Some(1000), aircraft(format, 6)),
                (Mpi, Some(1000), status(a, 2)),
                (
                    Mpi,
                    Some(1000),
                    ground(format, id::GROUND_SYNC, 81, 1, &zero_delta(&raw)),
                ),
                // The ID can belong to another vehicle now.
                (Ecs, Some(1010), create(a, false, 6, 4, 0)),
                (AircraftSmall, Some(1020), aircraft(format, 6)),
                // A template that the missing part can have defined.
                (
                    Ecs,
                    Some(1030),
                    create_projectile(b, true, &rocket(a, 19, true, [0.0; 3], 1.0)),
                ),
                (Ecs, Some(1040), destroy(c)),
                end(1050),
            ];
            let parts = [
                part(format, 0, recorder, first),
                part(format, to, recorder, after),
            ];
            let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
            let options = Options {
                snapshot_times_ms: vec![20, 30, 999, 1000, 1050],
                max_track_points: 100,
                ..Options::default()
            };
            reconstruct(&recording.unwrap(), options).unwrap()
        };
        for (recorder, to) in [(SERVER_PLAYER_NO, 1), (5, 1)] {
            let whole = of(recorder, to);
            assert!(whole.reached_end() && whole.part_gaps.is_empty());
            assert_eq!(
                whole.snapshot(999).unwrap().status,
                CutoffStatus::ObservedPrefix
            );
            assert_eq!(whole.final_state.summary.scope, StateScope::FromStart);
            assert_eq!(whole.tracks[0].points.len(), 2);
            assert_eq!(
                whole.coverage.issues[&Issue::DuplicateEntityCreation].count,
                1
            );
        }
        for (recorder, to) in [(SERVER_PLAYER_NO, 3), (SERVER_PLAYER_NO, 7), (5, 2), (5, 7)] {
            let report = of(recorder, to);
            assert!(!report.is_clean() && !report.reached_end());
            assert_eq!(report.part_gaps.len(), 1);
            let state = |ms| report.snapshot(ms).unwrap().state.as_ref().unwrap();
            for before in [20, 30] {
                assert_eq!(state(before).summary.scope, StateScope::FromStart);
                assert_eq!(state(before).summary.resolved_associations, 1);
            }
            let between = report.snapshot(999).unwrap();
            assert_eq!(between.status, CutoffStatus::MissingPart);
            assert!(between.state.is_none());
            let after = state(1000);
            let scope = StateScope::SinceMissingPart { part: to };
            assert_eq!(after.summary.scope, scope);
            assert_eq!((after.summary.live_entities, after.players.len()), (0, 0));
            assert_eq!(after.unattached[0].entity, a);
            let issues = &report.coverage.issues;
            for issue in [
                Issue::UnitIndexBeforeEntry,
                Issue::EntityBeforeEntry,
                Issue::GroundBaseBeforeEntry,
                Issue::EcsRegistryBeforeEntry,
            ] {
                assert_eq!(issues[&issue].count, 1, "{issue:?}");
            }
            assert_eq!(report.coverage.metrics[&Metric::PreEntryEntityRemoved], 1);
            // The second creation is another vehicle, not a duplicate.
            assert!(!issues.contains_key(&Issue::DuplicateEntityCreation));
            let owners = report.vehicles.iter().map(|v| v.owner_slot);
            assert_eq!(owners.collect::<Vec<_>>(), [Some(3), Some(4)]);
            assert_eq!(report.tracks.len(), 1);
            assert_eq!(report.tracks[0].episode, report.vehicles[1].episode);
        }
    }
}

#[test]
fn an_empty_part_between_two_gaps_leaves_both_open() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let parts = [
            (0, vec![head(20), next(3)]),
            (3, vec![next(7)]),
            (7, vec![head(1000), end(2000)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
        let options = Options {
            snapshot_times_ms: vec![20, 500, 1000],
            ..Options::default()
        };
        let report = reconstruct(&recording.unwrap(), options).unwrap();
        let gaps = report.part_gaps.iter().map(|g| (g.last_ms, g.next_ms));
        assert_eq!(gaps.collect::<Vec<_>>(), [(Some(20), Some(1000)); 2]);
        let status = report.snapshots.iter().map(|s| s.status);
        assert_eq!(
            status.collect::<Vec<_>>(),
            [
                CutoffStatus::ObservedPrefix,
                CutoffStatus::MissingPart,
                CutoffStatus::ObservedPrefix,
            ]
        );
    }
}

#[test]
fn a_cutoff_on_both_sides_of_a_missing_part_has_no_state() {
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    let cases = [
        (1, 100, CutoffStatus::ObservedPrefix),
        (3, 100, CutoffStatus::MissingPart),
        (3, 101, CutoffStatus::ObservedPrefix),
    ];
    for (format, (to, clock, status)) in [FORMAT_18C2D, FORMAT_18C37]
        .into_iter()
        .flat_map(|f| cases.map(|c| (f, c)))
    {
        let before = vec![head(0), head(99), head(100), head(100), next(to)];
        let after = vec![head(clock), end(200)];
        let parts = [(0, before), (to, after)];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
        let options = Options {
            summary_times_ms: vec![99, 100, 102],
            snapshot_times_ms: vec![100],
            ..Options::default()
        };
        let report = reconstruct(&recording.unwrap(), options).unwrap();
        let prefix = CutoffStatus::ObservedPrefix;
        let found = report.summaries.iter().map(|s| s.status);
        assert_eq!(found.collect::<Vec<_>>(), [prefix, status, prefix]);
        assert_eq!(report.snapshots[0].status, status);
        let has_state = report.snapshots[0].state.is_some();
        assert_eq!(has_state, status == prefix);
    }
}

#[test]
fn a_time_before_a_seek_entry_keeps_its_reason_across_a_missing_part() {
    use wrpl_reconstruct::{Moment, reconstruct_from_seek};
    let head = |time| (PacketType::ReplayHeaderInfo, Some(time), class_sync());
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        // The clock goes back below the entry, and 5 ms is on both sides of the gap.
        let parts = [
            (0, vec![head(0), next(1)]),
            (1, vec![head(1), next(3)]),
            (2, vec![head(10), next(3)]),
            (3, vec![head(5), next(7)]),
            (7, vec![head(5), end(20)]),
        ];
        let parts = parts.map(|(n, packets)| part(format, n, SERVER_PLAYER_NO, packets));
        let recording = Recording::open(parts.iter().map(|p| &p[..]), Limits::default());
        let options = Options {
            summary_times_ms: vec![5, 10, 15],
            snapshot_times_ms: vec![5, 10, 15],
            max_world_changes: 100,
            max_track_points: 100,
            ..Options::default()
        };
        let report = reconstruct_from_seek(&recording.unwrap(), 2, options).unwrap();
        assert_eq!(report.part_gaps.len(), 1);
        // 10 ms is on both sides of the gap too. At 15 ms, all of that is past.
        let reasons = [
            CutoffStatus::BeforeEntry,
            CutoffStatus::MissingPart,
            CutoffStatus::ObservedPrefix,
        ];
        assert_eq!([0, 1, 2].map(|i| report.summaries[i].status), reasons);
        assert_eq!([0, 1, 2].map(|i| report.snapshots[i].status), reasons);
        let found = [5, 10, 15].map(|ms| report.world_at(Moment::Time(ms)));
        assert_eq!(found[0], Err(reasons[0]));
        assert_eq!(found[1], Err(reasons[1]));
        let after = found[2].as_ref().unwrap();
        let scope = StateScope::SinceMissingPart { part: 7 };
        assert_eq!(after.summary.scope, scope);
    }
}

#[test]
fn a_cut_off_part_is_named_and_never_passes_as_complete() {
    for format in [FORMAT_18C2D, FORMAT_18C37] {
        let [p0, p1] = two_parts(format);
        let open =
            |p1: &[u8]| Recording::open([p0.clone(), p1.to_vec()], Limits::default()).map(|_| ());
        let run = |p1: &[u8]| {
            let rec = Recording::open([&p0[..], p1], Limits::default()).unwrap();
            reconstruct(&rec, Options::default())
        };
        let complete = run(&p1).unwrap();
        assert!(complete.reached_end());

        let cuts = (HEADER_LEN..p1.len()).step_by(4_999);
        let ends = [HEADER_LEN + 1, HEADER_LEN + 5, p1.len() - 5, p1.len() - 1];
        let mut inside = 0;
        for cut in cuts.chain(ends) {
            let error = run(&p1[..cut]).unwrap_err();
            assert_eq!(error.part, Some(1), "{cut}: {error}");
            assert!(error.is_truncated(), "{cut}: {error}");
            let last = error.last_packet.unwrap();
            inside += u32::from(last.part_number == 1);
            let text = error.to_string();
            assert!(text.starts_with("part 1: "), "{text}");
            assert!(text.contains("the file may be cut off"), "{text}");
            let last = format!("last packet read: part {} packet", last.part_number);
            assert!(text.contains(&last), "{text}");
        }
        // Later cuts fail after packets of the part itself.
        assert!(inside > 0);

        // A cut inside the header or before a section fails while opening.
        let complete = with_results(p1.clone(), &[1, 2, 3]);
        for short in [&p1[..100], &complete[..p1.len() - 1]] {
            let error = RecordingError::from(open(short).unwrap_err());
            assert!(error.is_truncated(), "{error}");
        }

        // Damaged data of full length is not called truncated.
        let mut damaged = p1.clone();
        damaged[HEADER_LEN + 4..HEADER_LEN + 40].fill(0xff);
        let error = run(&damaged).unwrap_err();
        assert_eq!(error.part, Some(1));
        assert!(!error.is_truncated(), "{error}");
    }
}

#[test]
fn cli_names_a_cut_off_part_without_its_path() {
    use std::process::Command;
    let base = std::env::temp_dir();
    let dir = base.join(format!("wrpl-reconstruct-secret-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let [p0, p1] = two_parts(FORMAT_18C37);
    let (first, second) = (dir.join("a.wrpl"), dir.join("b.wrpl"));
    std::fs::write(&first, &p0).unwrap();
    let run = |bytes: &[u8], code: i32| {
        std::fs::write(&second, bytes).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_wrpl-reconstruct"))
            .args([&first, &second])
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(code));
        assert_eq!(out.stdout.is_empty(), code == 1);
        let text = String::from_utf8(out.stderr).unwrap();
        assert!(
            !text.contains("secret") && !text.contains(".wrpl"),
            "{text}"
        );
        text
    };
    let text = run(&p1[..p1.len() - 1], 1);
    assert!(
        text.contains("reconstructing recording: part 1: "),
        "{text}"
    );
    assert!(text.contains("the file may be cut off"), "{text}");
    let text = run(&p1[..100], 1);
    assert!(
        text.contains("opening input 2 of 2: truncated header"),
        "{text}"
    );
    // All packets are there, but the results after them are cut off.
    for results in [&[][..], &[1]] {
        let text = run(&with_results(p1.clone(), results), 3);
        assert!(text.contains("reading results: part 1: "), "{text}");
        assert!(text.contains("the file may be cut off"), "{text}");
    }
    // The error of the recording is not blamed on another faulty input.
    std::fs::write(&second, &p1[..100]).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_wrpl-reconstruct"))
        .args([&first, &first, &second])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stderr).unwrap();
    assert!(
        text.contains("opening recording: recording contains duplicate part number 0"),
        "{text}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn an_unsupported_format_is_named_with_the_supported_ones() {
    let p0 = part(0x18C40, 0, SERVER_PLAYER_NO, vec![end(1)]);
    let recording = Recording::open([&p0[..]], Limits::default()).unwrap();
    let error = reconstruct(&recording, Options::default()).unwrap_err();
    let text = error.to_string();
    assert_eq!(
        text,
        "unsupported recording format, supported are 0x18C2D and 0x18C37"
    );
    // The text covers the cause. A chain would repeat it with input bytes.
    assert!(std::error::Error::source(&error).is_none());
}

#[test]
fn cli_lists_undecodable_and_omitted_entries_with_every_history() {
    use std::process::Command;
    let base = std::env::temp_dir();
    let path = base.join(format!("wrpl-reconstruct-history-{}", std::process::id()));
    // A Kill that does not decode.
    let packets = vec![(PacketType::Mpi, Some(1), mpi(id::KILL, &[0xff])), end(2)];
    std::fs::write(&path, part(FORMAT_18C37, 0, SERVER_PLAYER_NO, packets)).unwrap();
    for args in [&["--timeline"][..], &["--player", "3"], &["--gameplay"]] {
        let out = Command::new(env!("CARGO_BIN_EXE_wrpl-reconstruct"))
            .args(args)
            .arg(&path)
            .output()
            .unwrap();
        let text = String::from_utf8(out.stdout).unwrap();
        for line in [
            "gameplay entries=0 omitted=0 repeats=0",
            "gameplay issue MessageDecode count=1",
        ] {
            assert!(text.lines().any(|l| l == line), "{args:?}: {text}");
        }
    }
    std::fs::remove_file(&path).unwrap();
}
