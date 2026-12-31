//! Serializes a [`Report`] into the static page `page.html`.
//!
//! The page receives JSON in an inert script element and inserts it as text
//! only. Names and chat keep readable Unicode. Other replay bytes are
//! ASCII-escaped.

#[path = "counts.rs"]
mod counts;
#[path = "story.rs"]
mod story;

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::{self, Display, Write as _};
use std::io::{self, Write};

use counts::Counts;
use story::Story;
use wrpl_reconstruct::stats::{FinalResults, PlayerRecord, ResultRow, Stat};
use wrpl_reconstruct::wrpl::recording::{PartSource, Recording, StreamOutcome};
use wrpl_reconstruct::{
    Association, CutoffStatus, Episode, Freshness, GroundSource, Issue, Motion, Options,
    PositionFrame, Provenance, Report, Track, WorldState,
};

const PAGE: &str = include_str!("page.html");
/// Snapshots are requested up to this time. Later requests than the end of the
/// recording cost nothing.
const LAST_SNAPSHOT_MS: u32 = 4 * 60 * 60 * 1000;
/// Intervals between samples that the page reports as gaps.
const GAP_MS: u32 = 5_000;
/// Coordinates beyond this are not drawn. Positions are unchecked wire values.
const MAX_METRES: f32 = 1e8;
/// Limit on player records in the page. Current ones and those with a results
/// row are always kept and are bounded themselves.
const MAX_PLAYERS: usize = 4096;
/// Limit on the size of the page. The largest validated recording needs 5 MB,
/// and 18 MB with a world state every second.
pub const MAX_BYTES: usize = 64 << 20;

/// The limits bound the memory for the page. The largest validated
/// recording needs about 14,000 entries, 630,000 samples, and 53,000 states
/// every 30 seconds or 1,600,000 every second.
pub fn options(every_s: u32) -> Options {
    let step = every_s.saturating_mul(1000);
    Options {
        snapshot_times_ms: (step..=LAST_SNAPSHOT_MS).step_by(step as usize).collect(),
        // Shorter intervals need more, which their user accepts.
        max_snapshot_states: (7_500_000 / every_s as usize).clamp(250_000, 2_000_000),
        max_events: 0,
        max_track_points: 3_000_000,
        max_timeline_events: 100_000,
        ..Options::default()
    }
}

/// Passes on at most `left` bytes. The write that would exceed them fails, so
/// a page is never cut off silently.
struct Budget<W> {
    out: W,
    max: usize,
    left: usize,
}

impl<W: Write> Write for Budget<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.len() > self.left {
            let error = format!(
                "the page would exceed its limit of {} bytes, a longer --every interval gives fewer world states",
                self.max
            );
            return Err(io::Error::new(io::ErrorKind::FileTooLarge, error));
        }
        let written = self.out.write(data)?;
        self.left -= written;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// Fails if the page would have more than `max_bytes`. `out` then holds an
/// incomplete page. `names` includes recorded player names and chat text.
pub fn write<S: PartSource>(
    out: &mut impl Write,
    recording: &Recording<S>,
    report: &Report,
    names: bool,
    max_bytes: usize,
) -> Result<(), Box<dyn Error>> {
    let out = &mut Budget {
        out,
        max: max_bytes,
        left: max_bytes,
    };
    let (head, tail) = PAGE.split_once("@DATA@").ok_or("page has no data slot")?;
    let results = report.final_results(recording);
    let results = results.map_err(|e| format!("reading the results: {e}"))?;
    let players = Players::new(report, results.as_ref());
    let mut vehicles = Vehicles::new(report);
    out.write_all(head.as_bytes())?;
    write!(
        out,
        "{{\"end\":{},\"names\":{}",
        Num(last_ms(report)),
        u8::from(names)
    )?;
    write_overview(out, recording, report, players.omitted)?;
    let story = Story::new(report, &mut vehicles, names);
    story.write(out)?;
    Counts::new(report, &story.spawns()).write(out)?;
    let holders = story.holders_at(&snapshot_times(report));
    write_tracks(out, report, &mut vehicles)?;
    write_snapshots(out, report, &mut vehicles, holders)?;
    players.write(out, results.as_ref(), names)?;
    vehicles.write(out, report)?;
    write!(out, "}}")?;
    out.write_all(tail.as_bytes())?;
    Ok(())
}

/// The latest recorded time. The last packet clock can be earlier when the
/// clock goes backwards.
fn last_ms(report: &Report) -> Option<u32> {
    let events = report.timeline.iter().flat_map(|t| &t.events);
    let points = report.tracks.iter().flat_map(|t| &t.points);
    events
        .filter_map(|e| e.time_ms())
        .chain(points.filter_map(|p| p.time_ms()))
        .chain(report.final_state.summary.through_ms)
        .max()
}

fn clock_regressed(report: &Report) -> bool {
    let issues = &report.coverage.issues;
    issues.contains_key(&Issue::ClockRegression)
}

/// A JSON string that is also inert inside an HTML script element.
struct Text<T>(T);

impl<T: AsRef<str>> Display for Text<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_char('"')?;
        for c in self.0.as_ref().chars() {
            match c {
                '"' | '\\' | '<' | '>' | '&' | '\u{7f}'..='\u{ffff}' | '\0'..='\x1f' => {
                    write!(f, "\\u{:04x}", c as u32)?;
                }
                _ => f.write_char(c)?,
            }
        }
        f.write_char('"')
    }
}

/// `null` for an unavailable value.
struct Num<T>(Option<T>);

impl<T: Display> Display for Num<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.0 {
            Some(v) => write!(f, "{v}"),
            None => write!(f, "null"),
        }
    }
}

fn list<T: Display>(items: impl IntoIterator<Item = T>) -> String {
    let mut out = String::from("[");
    for (i, item) in items.into_iter().enumerate() {
        let comma = if i == 0 { "" } else { "," };
        // Writing to a string cannot fail.
        let _ = write!(out, "{comma}{item}");
    }
    out.push(']');
    out
}

/// Writes a JSON list item by item. Lists that grow with the recording use it,
/// so that the size limit ends them before they are complete in memory.
fn write_list<W: Write, T>(
    out: &mut W,
    items: impl IntoIterator<Item = T>,
    mut write_item: impl FnMut(&mut W, T) -> io::Result<()>,
) -> io::Result<()> {
    write!(out, "[")?;
    for (i, item) in items.into_iter().enumerate() {
        if i > 0 {
            write!(out, ",")?;
        }
        write_item(out, item)?;
    }
    write!(out, "]")
}

/// Replay bytes as printable ASCII.
fn bytes(raw: &[u8]) -> String {
    raw.escape_ascii().to_string()
}

/// A name or message as Unicode text. Control and invisible formatting
/// characters, which could reorder or hide text, are escaped. Bytes that are
/// not UTF-8 are escaped as a whole.
fn readable(raw: &[u8]) -> String {
    let Ok(text) = std::str::from_utf8(raw) else {
        return bytes(raw);
    };
    let mut shown = String::new();
    for c in text.chars() {
        match c {
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{ffa0}'
            | '\u{feff}'
            | '\u{fff9}'..='\u{fffb}'
            | '\u{e0000}'..='\u{e007f}' => shown.extend(c.escape_unicode()),
            c if c.is_control() => shown.extend(c.escape_unicode()),
            c => shown.push(c),
        }
    }
    shown
}

/// A recorded player name without the native account platform marker.
fn player_name(raw: &[u8]) -> String {
    let markers = [&b"@psn"[..], b"@live", b"@steam", b"@googleplay"];
    let name = markers.iter().find_map(|m| raw.strip_suffix(*m));
    readable(name.unwrap_or(raw))
}

fn or_unavailable<T: Display>(value: Option<T>) -> String {
    value.map_or("unavailable".to_owned(), |v| v.to_string())
}

/// Page indices of the episodes the report names.
struct Vehicles(BTreeMap<Episode, usize>);

impl Vehicles {
    fn new(report: &Report) -> Self {
        let episodes = report.vehicles.iter().map(|v| v.episode);
        Self(episodes.enumerate().map(|(i, e)| (e, i)).collect())
    }

    fn index(&mut self, episode: Episode) -> usize {
        let next = self.0.len();
        *self.0.entry(episode).or_insert(next)
    }

    fn get(&self, episode: Episode) -> Option<usize> {
        self.0.get(&episode).copied()
    }

    /// `[id, model, type, owner slot]` in index order.
    fn write(self, out: &mut impl Write, report: &Report) -> io::Result<()> {
        let mut episodes: Vec<_> = self.0.into_iter().collect();
        episodes.sort_by_key(|&(_, index)| index);
        write!(out, ",\"vehicles\":")?;
        write_list(out, episodes, |out, (episode, _)| {
            let info = report.vehicle(episode);
            let model = info.and_then(|v| v.model.as_deref());
            write!(
                out,
                "[{},{},{},{}]",
                Text(episode.to_string()),
                Num(model.map(|m| Text(bytes(m)))),
                Num(info.and_then(|v| v.unit_type).map(|t| Text(unit_type(t)))),
                Num(info.and_then(|v| v.owner_slot).filter(|&o| o >= 0)),
            )
        })
    }
}

fn unit_type(raw: u8) -> String {
    let name = match raw {
        0 => "aircraft",
        1 => "barrage balloon",
        3 => "tank or rail wagon",
        4 => "light vehicle",
        5 => "ship",
        8 => "fortification",
        _ => return raw.to_string(),
    };
    format!("{raw} ({name})")
}

fn write_overview<S: PartSource>(
    out: &mut impl Write,
    recording: &Recording<S>,
    report: &Report,
    omitted_players: usize,
) -> io::Result<()> {
    let identity = recording.identity();
    let recorder = (!identity.is_server()).then_some(identity.player_no);
    let done = &report.completion;
    let first = recording.parts().next().map(|p| p.header());
    let parts: Vec<u16> = recording.parts().map(|p| p.part_number()).collect();
    let tracks: usize = report.tracks.iter().map(|t| t.points.len()).sum();
    let rows = [
        ("Format", format!("{:#x}", identity.version)),
        ("Game version", identity.game_version.to_string()),
        (
            "Recorder",
            recorder.map_or("server".to_owned(), |slot| format!("client, slot {slot}")),
        ),
        (
            "Level",
            or_unavailable(
                first
                    .map(|h| h.level())
                    .filter(|l| !l.is_empty())
                    .map(bytes),
            ),
        ),
        (
            "Mission",
            or_unavailable(
                first
                    .map(|h| h.mission_name())
                    .filter(|m| !m.is_empty())
                    .map(bytes),
            ),
        ),
        ("Parts supplied", format!("{parts:?}")),
        ("Parts visited", format!("{:?}", done.visited_parts)),
        ("Traversal", format!("{:?}", done.outcome)),
        ("Vehicles identified", report.vehicles.len().to_string()),
        ("Movement samples", tracks.to_string()),
    ];
    let rows = rows.map(|(label, value)| format!("[{},{}]", Text(label), Text(value)));
    write!(out, ",\"recorder\":{}", Num(recorder))?;
    write!(out, ",\"overview\":{}", list(rows))?;

    let mut warnings = Vec::new();
    for gap in &report.part_gaps {
        warnings.push(format!(
            "Parts between {} and {} are missing. No identity from before them is known after them.",
            gap.from_part, gap.to_part
        ));
    }
    if done.outcome != StreamOutcome::Completed || !done.unvisited_ordinary_parts.is_empty() {
        warnings.push(format!(
            "Incomplete recording ({:?}, unvisited parts {:?}). Everything after the last visited packet is missing.",
            done.outcome, done.unvisited_ordinary_parts,
        ));
    }
    let anomalies = done.anomalies.len() as u64 + done.omitted_anomalies;
    if anomalies > 0 {
        warnings.push(format!("Stream anomalies: {anomalies}."));
    }
    if clock_regressed(report) {
        warnings.push(
            "The packet clock goes backwards. The times that it goes back over have no world state, and ages in the final one are undefined."
                .to_owned(),
        );
    }
    let timeline = report.timeline.as_ref();
    for (count, what) in [
        (timeline.map_or(0, |t| t.omitted_events), "timeline entries"),
        (omitted_players as u64, "replaced player records"),
        (report.coverage.omitted_track_points, "movement samples"),
        (report.coverage.omitted_vehicles, "vehicle descriptions"),
    ] {
        if count > 0 {
            warnings.push(format!("{count} {what} omitted beyond the report limit."));
        }
    }
    let end = report.final_state.summary.through_ms;
    if end.is_some_and(|end| end > LAST_SNAPSHOT_MS) {
        warnings.push("No world states after 4 hours, except the final one.".to_owned());
    }
    let mut refused = BTreeMap::<String, u32>::new();
    for s in &report.snapshots {
        if s.state.is_none() && s.status != CutoffStatus::BeyondObservedTime {
            *refused.entry(format!("{:?}", s.status)).or_default() += 1;
        }
    }
    for (status, _) in refused {
        warnings.push(format!("No world state at requested times: {status}."));
    }
    write!(out, ",\"warnings\":{}", list(warnings.iter().map(Text)))?;

    let issues = report.coverage.issues.iter();
    let issues = issues.map(|(issue, d)| format!("[{},{}]", Text(format!("{issue:?}")), d.count));
    let gaps = timeline.into_iter().flat_map(|t| &t.issues);
    let gaps = gaps.map(|(issue, n)| format!("[{},{n}]", Text(format!("timeline {issue:?}"))));
    write!(out, ",\"issues\":{}", list(issues.chain(gaps)))
}

fn reconstructed(provenance: Provenance) -> u8 {
    u8::from(provenance == Provenance::Reconstructed)
}

/// `[vehicle, samples, drawable, gaps, longest gap ms, times, x, z, flags]`.
/// Times are differences in ms, coordinates differences in 0.1 m. A flag digit
/// is `2 * carrier + reconstructed`.
fn write_tracks(out: &mut impl Write, report: &Report, vehicles: &mut Vehicles) -> io::Result<()> {
    write!(out, ",\"tracks\":")?;
    write_list(out, &report.tracks, |out, track| {
        write_track(out, track, vehicles)
    })
}

fn write_track(out: &mut impl Write, track: &Track, vehicles: &mut Vehicles) -> io::Result<()> {
    let decimetres = |v: f32| (f64::from(v) * 10.0).round() as i64;
    let points: Vec<_> = track
        .points
        .iter()
        .filter_map(|p| {
            let [x, _, z] = p.motion.pose().position;
            let flag = 2 * carrier(&p.motion).0 + reconstructed(p.provenance);
            // False for NaN as well.
            [x, z]
                .iter()
                .all(|v| v.abs() <= MAX_METRES)
                .then(|| (p.time_ms(), decimetres(x), decimetres(z), flag))
        })
        .collect();
    let (mut gaps, mut longest) = (0, 0);
    for pair in points.windows(2) {
        if let (Some(a), Some(b)) = (pair[0].0, pair[1].0) {
            let gap = b.saturating_sub(a);
            gaps += u32::from(gap > GAP_MS);
            longest = longest.max(gap);
        }
    }
    // Drop the inner samples of a standstill: they would draw the same dot.
    let same = |a: usize, b: usize| {
        let (a, b) = (&points[a], &points[b]);
        (a.1, a.2, a.3) == (b.1, b.2, b.3)
    };
    let drawn: Vec<_> = (0..points.len())
        .filter(|&i| i == 0 || i + 1 == points.len() || !same(i - 1, i) || !same(i, i + 1))
        .map(|i| points[i])
        .collect();
    write!(
        out,
        "[{},{},{},{gaps},{longest}",
        vehicles.index(track.episode),
        track.points.len(),
        points.len(),
    )?;
    let mut write_deltas = |values: &mut dyn Iterator<Item = Option<i64>>| {
        let mut last = 0;
        write!(out, ",")?;
        write_list(out, values, |out, value| {
            let delta = value.map(|v| v - std::mem::replace(&mut last, v));
            write!(out, "{}", Num(delta))
        })
    };
    write_deltas(&mut drawn.iter().map(|p| p.0.map(i64::from)))?;
    write_deltas(&mut drawn.iter().map(|p| Some(p.1)))?;
    write_deltas(&mut drawn.iter().map(|p| Some(p.2)))?;
    let flags: String = drawn.iter().map(|p| char::from(b'0' + p.3)).collect();
    write!(out, ",{}]", Text(flags))
}

fn carrier(motion: &Motion) -> (u8, &'static str) {
    match motion {
        Motion::Aircraft(_) => (0, "aircraft"),
        Motion::Ground(g) => match g.source {
            GroundSource::F074 => (1, "ground F074"),
            GroundSource::F073 => (2, "ground F073"),
        },
    }
}

/// Requested times with a state, in the order of the written snapshots.
fn snapshot_times(report: &Report) -> Vec<u32> {
    let located = report.snapshots.iter().filter(|s| s.state.is_some());
    located.map(|s| s.requested_ms).collect()
}

/// `holders` counts the slot holders up to each snapshot, the final state last.
fn write_snapshots(
    out: &mut impl Write,
    report: &Report,
    vehicles: &mut Vehicles,
    holders: Vec<usize>,
) -> io::Result<()> {
    write!(out, ",\"snapshots\":[")?;
    let mut holders = holders.into_iter();
    let mut next = || holders.next().unwrap_or_default();
    for s in &report.snapshots {
        if let Some(state) = &s.state {
            let (at, status) = (Some(s.requested_ms), format!("{:?}", s.status));
            write_state(out, at, &status, state, vehicles, true, next())?;
            write!(out, ",")?;
        }
    }
    let end = &report.final_state;
    write_state(
        out,
        end.summary.through_ms,
        "End of traversal",
        end,
        vehicles,
        !clock_regressed(report),
        next(),
    )?;
    write!(out, "]")
}

/// `[ms, status, counts, vehicles, players, holders]`. Ages are in ms, `null` for a
/// value from a packet without a clock and `-1` without an ordered clock.
fn write_state(
    out: &mut impl Write,
    at_ms: Option<u32>,
    status: &str,
    state: &WorldState,
    vehicles: &mut Vehicles,
    ordered_clock: bool,
    holders: usize,
) -> io::Result<()> {
    // `at_ms` is only absent when every retained value is untimed as well.
    let age = |freshness| match freshness {
        Freshness::Untimed => None,
        _ if !ordered_clock => Some(-1),
        Freshness::AtCutoff => Some(0),
        Freshness::LastKnown { age_ms } => Some(i64::from(age_ms)),
    };
    let cutoff = at_ms.unwrap_or(0);
    let s = &state.summary;
    let counts = [
        s.live_entities,
        s.live_vehicles,
        s.vehicles_alive,
        s.vehicles_dead,
        s.vehicles_without_state,
        s.vehicles_without_motion,
    ];
    let mut rows = Vec::new();
    for (e, v) in state.vehicles() {
        let motion = v.motion().map(|m| {
            let pose = m.value.pose();
            let position = pose
                .position
                .map(|c| Num(c.is_finite().then(|| format!("{c:.1}"))));
            format!(
                "[{},{},{},{},{}]",
                Text(carrier(&m.value).1),
                list(position),
                u8::from(pose.frame == PositionFrame::DatumRelativeHeight),
                reconstructed(m.provenance),
                Num(age(m.freshness(cutoff))),
            )
        });
        let life = v.state.map(|o| {
            format!(
                "[{},{}]",
                Text(format!("{:?}", o.value)),
                Num(age(o.freshness(cutoff)))
            )
        });
        rows.push(format!(
            "[{},{},{},{},{}]",
            vehicles.index(e.episode),
            Num(v.owner_slot.map(|o| o.value).filter(|&o| o >= 0)),
            Num(life),
            Num(e.current_claim.map(|c| Text(format!("{c:?}")))),
            list(motion),
        ));
    }
    let players = state.players.iter().map(|p| {
        let (what, vehicle) = match p.association {
            Association::Resolved(episode) => ("Resolved".to_owned(), Some(episode)),
            Association::Cleared => ("No vehicle".to_owned(), None),
            Association::Unresolved(gap) => (format!("Unresolved: {gap:?}"), None),
        };
        format!(
            "[{},{},{},{}]",
            p.slot.0,
            Text(what),
            Num(vehicle.map(|e| vehicles.index(e))),
            Num(age(p.owned_unit.freshness(cutoff))),
        )
    });
    write!(
        out,
        "[{},{},{},{},{},{holders}]",
        Num(at_ms),
        Text(status),
        list(counts),
        list(rows),
        list(players),
    )
}

/// Player records and results rows, joined by account. Account ids are not
/// written.
struct Players<'a> {
    /// The written records with their row.
    records: Vec<(&'a PlayerRecord, Option<&'a ResultRow>)>,
    omitted: usize,
    /// Rows without a record, and further rows of one account.
    unjoined: Vec<&'a ResultRow>,
}

impl<'a> Players<'a> {
    fn new(report: &'a Report, results: Option<&'a FinalResults>) -> Self {
        let timeline = report.timeline.as_ref();
        let all: &[PlayerRecord] = timeline.map_or(&[], |t| &t.players);
        let rows = results.map_or(&[][..], |r| &r.rows);
        let joined = results.zip(timeline).map(|(r, t)| r.join(t));
        let joined = joined.unwrap_or_else(|| vec![None; rows.len()]);
        let mut row_of = vec![None; all.len()];
        let mut unjoined = Vec::new();
        for (row, record) in rows.iter().zip(joined) {
            match record {
                Some(record) if row_of[record].is_none() => row_of[record] = Some(row),
                _ => unjoined.push(row),
            }
        }
        let needed = |p: &PlayerRecord, row: Option<&ResultRow>| !p.displaced || row.is_some();
        let records = all.iter().zip(row_of);
        let always = records.clone().filter(|&(p, row)| needed(p, row)).count();
        let mut spare = MAX_PLAYERS.saturating_sub(always);
        let records: Vec<_> = records
            .filter(|&(p, row)| {
                let keep = needed(p, row) || spare > 0;
                spare -= usize::from(keep && !needed(p, row));
                keep
            })
            .collect();
        Self {
            omitted: all.len() - records.len(),
            records,
            unjoined,
        }
    }

    /// `[slot, team, displaced, reflected values, results values, name]` per
    /// record.
    fn write(
        &self,
        out: &mut impl Write,
        results: Option<&FinalResults>,
        names: bool,
    ) -> io::Result<()> {
        let values = |of: &BTreeMap<Stat, i32>| {
            list(Stat::ALL.iter().map(|stat| Num(of.get(stat).copied())))
        };
        let stats = Stat::ALL.iter().map(|s| Text(format!("{s:?}")));
        write!(out, ",\"stats\":{},\"players\":", list(stats))?;
        write_list(out, &self.records, |out, &(p, row)| {
            let name = p.name.as_deref().filter(|n| names && !n.is_empty());
            write!(
                out,
                "[{},{},{},{},{},{}]",
                p.slot.0,
                Num(p.team),
                u8::from(p.displaced),
                values(&p.stats),
                Num(row.map(|r| values(&r.values))),
                Num(name.map(|n| Text(player_name(n)))),
            )
        })?;
        let unjoined = self.unjoined.iter();
        let unjoined = list(unjoined.map(|r| format!("[{},{}]", Num(r.team), values(&r.values))));
        let results = results.map(|r| {
            let last = u8::from(r.is_final);
            let (kept, omitted) = (r.rows.len(), r.omitted_rows);
            format!("[{},{last},{kept},{unjoined},{omitted}]", r.part)
        });
        write!(out, ",\"results\":{}", Num(results))
    }
}
