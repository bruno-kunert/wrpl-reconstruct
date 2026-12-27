//! What a recording says about its mission: objectives, tickets, captures and
//! the result.
//!
//! Usage: `mission_timeline PART.wrpl...`

use std::error::Error;

use wrpl_reconstruct::mission::{MissionEvent, MissionGap, ObjectiveKind, OutcomeGap, Team};
use wrpl_reconstruct::wrpl::{Limits, recording::Recording};
use wrpl_reconstruct::{Moment, Options, RecordingError, reconstruct};

fn main() -> Result<(), Box<dyn Error>> {
    let paths = std::env::args_os().skip(1);
    if paths.len() == 0 {
        return Err("usage: mission_timeline PART.wrpl...".into());
    }
    let recording = Recording::from_paths(paths, Limits::default())
        .map_err(|e| RecordingError::from(e).to_string())?;
    // Without the timeline, captures have no players and there is no result.
    let options = Options {
        max_mission_events: 1_000_000,
        max_timeline_events: 1_000_000,
        ..Options::default()
    };
    let report = reconstruct(&recording, options).map_err(|e| e.to_string())?;
    let mission = report.mission.as_ref().ok_or("requested above")?;

    println!("mission {}", mission.setup.name.escape_ascii());
    for objective in &mission.objectives {
        let area = match &objective.kind {
            ObjectiveKind::CaptureZone(zone) => zone.area(),
            _ => continue,
        };
        // `None` for a zone whose area was not recorded.
        let place = area.map(|a| (a.shape, a.center));
        println!("{} is a capture zone, {place:?}", objective.id);
    }

    // The state at a time uses nothing that was recorded later.
    let moment = Moment::Time(3 * 60_000);
    for team in Team::BOTH {
        match mission.team_at(team, moment) {
            Ok(state) => {
                let tickets = state.tickets.map(|t| (t.value, t.time_ms()));
                println!("team {team} after 3 min: tickets and their time {tickets:?}");
            }
            Err(MissionGap::NotObserved) => println!("team {team}: nothing recorded yet"),
            Err(gap) => println!("team {team}: not known, {gap:?}"),
        }
    }

    let clock = |ms: Option<u32>| f64::from(ms.unwrap_or(0)) / 1000.0;
    for event in &mission.events {
        match event.value {
            // The first value has no change. It can be older than the recording.
            MissionEvent::Owner(id, change) if change.before.is_some() => {
                let owner = change
                    .after
                    .map_or("neutral".to_owned(), |t| format!("team {t}"));
                println!("{:9.3} {id} is now {owner}", clock(event.time_ms()));
            }
            MissionEvent::Status(id, change) if change.before.is_some() => {
                println!("{:9.3} {id} is {:?}", clock(event.time_ms()), change.after);
            }
            MissionEvent::Session(change) => {
                println!("{:9.3} phase {:?}", clock(event.time_ms()), change.after);
            }
            _ => {}
        }
    }

    let combat = report.combat();
    let players = combat.players().ok_or("requested above")?;
    for capture in players.captures().unwrap_or_default() {
        let slots: Vec<_> = capture.credited.iter().map(|p| p.slot.0).collect();
        println!(
            "{} captured for team {}, credited slots {slots:?}{}",
            capture.zone,
            capture.team,
            match (capture.ambiguous, capture.incomplete) {
                (true, true) => ", ambiguous, credits can be missing",
                (true, false) => ", ambiguous",
                (false, true) => ", credits can be missing",
                (false, false) => "",
            }
        );
    }

    let results = report.final_results(&recording)?;
    let outcome = players.outcome(results.as_ref());
    for (team, at) in &outcome.without_tickets {
        println!(
            "team {team} had no tickets left at packet {}",
            at.stream_packet_index
        );
    }
    match outcome.winner() {
        Ok(team) => println!("team {team} won"),
        Err(OutcomeGap::NotRecorded) => println!("no winner recorded"),
        Err(OutcomeGap::Conflict) => println!("contradicting records of the winner"),
    }
    if !report.is_clean() {
        println!("incomplete: {:?}", report.completion.outcome);
    }
    Ok(())
}
