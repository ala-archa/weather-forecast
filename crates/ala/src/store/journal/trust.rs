use std::time::Duration;

use super::{ClockState, Period};
use crate::domain::UtcInstant;

/// A clock that went on without being set differs from the monotonic one by less.
const MAX_DRIFT_NS: u128 = 2_000_000_000;

/// Times that a good clock showed, as far as the journal knows.
///
/// A measurement is judged by the clock at its own time. The clock during the reading
/// may be good again.
#[derive(Debug, Default)]
pub(super) struct Trust {
    good: Vec<(UtcInstant, UtcInstant)>,
    bad: Vec<(UtcInstant, UtcInstant)>,
}

impl Trust {
    /// Takes periods in the order of time.
    pub(super) fn new(periods: &[Period]) -> Self {
        let mut trust = Self::default();
        for (index, period) in periods.iter().enumerate() {
            let (Some(from), Some(to)) = period.shown else {
                continue;
            };
            let before = index.checked_sub(1).and_then(|index| periods.get(index));
            if period.clock == ClockState::Trusted {
                trust.good.push((from, to));
                // The clock also went on while the program was started again.
                if let Some(before) = before
                    && let Some(end) = before.shown.1
                    && is_same_clock(before, period, end, from)
                {
                    trust.good.push((end, from));
                }
            } else {
                // It was changed at some time between two readings.
                let after = periods.get(index + 1);
                let lead = before.map_or(Duration::ZERO, |before| pause(before, period));
                let tail = after.map_or(Duration::ZERO, |after| pause(period, after));
                let seconds = |time: Duration| i64::try_from(time.as_secs()).unwrap_or(i64::MAX);
                let from = from.shifted(-seconds(lead) - 1).unwrap_or(from);
                let to = to.shifted(seconds(tail).saturating_add(1)).unwrap_or(to);
                trust.bad.push((from, to));
            }
        }
        trust
    }

    /// Whether only a good clock could have shown this time.
    pub(super) fn covers(&self, time: UtcInstant) -> bool {
        let is_in = |spans: &[(UtcInstant, UtcInstant)]| {
            spans.iter().any(|(from, to)| (*from..=*to).contains(&time))
        };
        is_in(&self.good) && !is_in(&self.bad)
    }
}

/// Time without readings, zero when the machine was started in between.
fn pause(before: &Period, after: &Period) -> Duration {
    if before.boot == after.boot {
        after.since_boot.0.saturating_sub(before.since_boot.1)
    } else {
        Duration::ZERO
    }
}

fn is_same_clock(before: &Period, after: &Period, end: UtcInstant, from: UtcInstant) -> bool {
    let passed = i128::try_from(pause(before, after).as_nanos()).unwrap_or(i128::MAX);
    before.clock == ClockState::Trusted
        && before.boot == after.boot
        && (from.nanos_since(end) - passed).unsigned_abs() <= MAX_DRIFT_NS
}
