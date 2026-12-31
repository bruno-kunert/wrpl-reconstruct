//! Which times of the packet clock name one state.
//!
//! A time names one if the packets with a clock up to it all come before those with
//! a later one. The state is then the one after the first group. Packets are never
//! sorted by their clock.

use std::ops::Range;
use std::sync::Arc;

use crate::{CutoffStatus, Moment, PartGap};

/// Beyond this, the last range grows over the known times before it. That only
/// refuses more, and bounds what a crafted recording can make of its clock.
const MAX_REGRESSED: usize = 1024;

/// What the pass learned about the packet clock.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Clock {
    /// The clock of a seek entry.
    pub(crate) entered_ms: Option<u32>,
    /// The highest one. The last can be lower.
    pub(crate) highest_ms: Option<u32>,
    /// The times over which the clock goes back, in order and apart: each is
    /// before a packet and also not before a later one.
    pub(crate) regressed: Arc<Vec<Range<u32>>>,
    /// The missing parts, once the recording is walked.
    pub(crate) gaps: Arc<Vec<PartGap>>,
}

/// Why a time names no state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TimeGap {
    /// In or on both sides of a missing part, or before a seek entry.
    MissingPart,
    Regressed,
}

impl Clock {
    /// The clock of the next packet.
    pub(crate) fn tick(&mut self, time: u32) {
        let highest = self.highest_ms.map_or(time, |highest| highest.max(time));
        self.highest_ms = Some(highest);
        if time == highest {
            return;
        }
        let ranges = Arc::make_mut(&mut self.regressed);
        let mut start = time;
        while let Some(last) = ranges.pop_if(|last| last.end >= time) {
            start = start.min(last.start);
        }
        match ranges.get_mut(MAX_REGRESSED - 1) {
            Some(last) => last.end = highest,
            None => ranges.push(start..highest),
        }
    }

    pub(crate) fn is_before_entry(&self, time: u32) -> bool {
        self.entered_ms.is_some_and(|entered| time < entered)
    }

    /// Whether a moment can name a state. A packet always does. This is the one
    /// rule for every lookup by time, in the same order of reasons.
    pub(crate) fn check(&self, at: Moment) -> Result<(), TimeGap> {
        let Moment::Time(time) = at else {
            return Ok(());
        };
        if self.is_before_entry(time) || self.gaps.iter().any(|gap| at.is_in_gap(gap)) {
            return Err(TimeGap::MissingPart);
        }
        match at.is_regressed(&self.regressed) {
            true => Err(TimeGap::Regressed),
            false => Ok(()),
        }
    }

    /// Why a cutoff has no state, apart from an incomplete end.
    pub(crate) fn refusal(&self, time: u32) -> Option<CutoffStatus> {
        if self.is_before_entry(time) {
            return Some(CutoffStatus::BeforeEntry);
        }
        match self.highest_ms {
            None => return Some(CutoffStatus::NoReplayTime),
            Some(highest) if highest < time => return Some(CutoffStatus::BeyondObservedTime),
            Some(_) => {}
        }
        match self.check(Moment::Time(time)) {
            Ok(()) => None,
            Err(TimeGap::MissingPart) => Some(CutoffStatus::MissingPart),
            Err(TimeGap::Regressed) => Some(CutoffStatus::ClockRegression),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn many_ranges_stay_few_and_refuse_every_open_time() {
        let mut clock = Clock::default();
        let steps = 3 * MAX_REGRESSED as u32;
        // Each step goes back over [10 n + 5, 10 n + 8).
        (0..steps).for_each(|n| [8, 5].iter().for_each(|ms| clock.tick(10 * n + ms)));
        assert_eq!(clock.regressed.len(), MAX_REGRESSED);
        let is_open = |ms| Moment::Time(ms).is_regressed(&clock.regressed);
        for n in 0..steps {
            assert!((5..8).all(|ms| is_open(10 * n + ms)));
            // Exact up to the limit.
            let is_exact = n + 1 < MAX_REGRESSED as u32;
            assert!(!is_exact || !is_open(10 * n + 4) && !is_open(10 * n + 8));
        }
        assert!(!is_open(10 * steps - 2));
        // Back to the start, everything is open.
        clock.tick(0);
        let [all] = &clock.regressed[..] else {
            panic!("{:?}", clock.regressed);
        };
        assert_eq!(*all, 0..10 * steps - 2);
    }
}
