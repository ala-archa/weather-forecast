//! Whether an outing has really met strong wind and cold, each of them at one place.
//!
//! Each of the two is told by itself: neither waits for the other or for the marks of
//! precipitation. Together they are counted by `core::at_least`.

use super::isoc::{WindHour, strongest_gust};
use super::truth::Truth;
use crate::core::EventLimits;
use crate::domain::{Interval, UtcHour, UtcInstant};

/// Changes together with the place of the cold and the rules of completeness. The limits
/// are told beside it.
pub const LOCAL_FACTS_VERSION: &str = "local-facts-2";

const HOUR_S: i64 = 3600;

/// How often the temperature is looked at. The two ways give different facts, they are
/// never one series.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColdStep {
    /// At the edges of the blocks of the ensemble, 5 in twelve hours.
    ThreeHours,
    /// 13 in twelve hours.
    Hour,
}

impl ColdStep {
    fn hours(self) -> i64 {
        match self {
            Self::ThreeHours => 3,
            Self::Hour => 1,
        }
    }
}

/// What the measurements tell about one event in a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fact {
    pub window: Interval,
    /// Measurements with the event.
    pub confirmed: usize,
    pub usable: usize,
    pub expected: usize,
    /// All that was expected is here and usable.
    pub is_complete: bool,
    /// The strongest gust or the lowest temperature of a complete window. An event is
    /// often known without it.
    pub extreme: Option<f64>,
    /// When all measurements that were used here were available.
    pub ready_at: Option<UtcInstant>,
}

impl Fact {
    /// One measurement is enough for a yes, only a complete window without any is a no.
    pub fn outcome(&self) -> Option<bool> {
        match (self.confirmed > 0, self.is_complete) {
            (true, _) => Some(true),
            (false, true) => Some(false),
            (false, false) => None,
        }
    }
}

/// Cold by the temperatures of one point at both ends of the window and between them.
/// Nothing when the window does not consist of whole steps.
///
/// A temperature between two windows belongs to both of them, so the parts of a day are
/// not to be added up: the day has a fact of its own.
pub fn cold_fact(
    window: Interval,
    step: ColdStep,
    truths: &[Truth],
    limits: EventLimits,
) -> Option<Fact> {
    let moments = hours_of(window, step.hours())?;
    let found: Vec<_> = moments
        .iter()
        .map(|&time| only(truths.iter().filter(|one| one.until == time.start().into())))
        .collect();
    let values: Vec<f64> = found
        .iter()
        .flatten()
        .filter_map(|one| one.value.ok())
        .collect();
    let is_complete = values.len() == moments.len();
    let lowest = values.iter().copied().reduce(f64::min);
    Some(Fact {
        window,
        confirmed: values
            .iter()
            .filter(|&&value| limits.is_cold(value))
            .count(),
        usable: values.len(),
        expected: moments.len(),
        is_complete,
        extreme: lowest.filter(|_| is_complete),
        ready_at: found.iter().flatten().filter_map(|one| one.ready_at).max(),
    })
}

/// Wind by the hours of one instrument. Nothing when the window is not made of whole
/// hours.
///
/// A strong gust counts in an hour that is not full too: the messages that are lost could
/// only have told of a stronger one.
pub fn wind_fact(window: Interval, hours: &[WindHour], limits: EventLimits) -> Option<Fact> {
    let ends = hours_of(window, 1)?;
    let ends = ends.get(1..)?;
    let found: Vec<WindHour> = ends
        .iter()
        .filter_map(|&end| only(hours.iter().filter(|one| one.end == end)))
        .copied()
        .collect();
    let gusts = found.iter().filter_map(|one| one.gust);
    let strongest = strongest_gust(&found).filter(|_| found.len() == ends.len());
    Some(Fact {
        window,
        confirmed: gusts.filter(|&gust| limits.is_wind(gust)).count(),
        usable: found.iter().filter(|one| one.is_full()).count(),
        expected: ends.len(),
        is_complete: strongest.is_some(),
        extreme: strongest,
        ready_at: found.iter().map(|one| one.ready_at).max(),
    })
}

/// Both ends of the window and every step between them.
fn hours_of(window: Interval, step: i64) -> Option<Vec<UtcHour>> {
    let step_s = step * HOUR_S;
    if window.duration_s() % step_s != 0 {
        return None;
    }
    let first = UtcHour::try_from(window.start()).ok()?;
    (0..=window.duration_s() / step_s)
        .map(|number| first.checked_add(number * step).ok())
        .collect()
}

/// Two answers for one hour are none: nobody has decided between them.
fn only<T>(mut found: impl Iterator<Item = T>) -> Option<T> {
    let first = found.next();
    first.filter(|_| found.next().is_none())
}
