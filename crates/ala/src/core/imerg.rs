//! Water of an hour from the archive of IMERG V07, only to compare with the past.
//!
//! No source of the forecast has this name and no snapshot can hold it.

use crate::domain::{Interval, UtcHour};

const HALF_S: i64 = 1800;

/// Runs of the same observations, they are never put together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImergSeries {
    Early,
    Late,
    Final,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Water {
    /// Mean intensity, as in `Grid/precipitation`.
    MmPerHour(f64),
    /// Sum of the whole interval.
    Mm(f64),
}

/// One half-hourly value with all that must agree.
#[derive(Debug, Clone, PartialEq)]
pub struct HalfHour {
    pub time: Interval,
    pub series: ImergSeries,
    /// As the file gives it, `V07B` for instance.
    pub version: String,
    pub is_good: bool,
    pub water: Water,
}

/// Millimetres in an hour. Absent unless exactly its two halves are there, both good and
/// from the same series and version.
pub fn water_of_hour(hour: UtcHour, parts: &[HalfHour]) -> Option<f64> {
    let whole = Interval::hour(hour).ok()?;
    let [one, other] = parts else { return None };
    let (first, second) = if one.time.start() <= other.time.start() {
        (one, other)
    } else {
        (other, one)
    };
    let is_same = first.series == second.series && first.version == second.version;
    let is_half = |part: &HalfHour| part.time.duration_s() == HALF_S;
    let is_whole = first.time.start() == whole.start()
        && second.time.end() == whole.end()
        && is_half(first)
        && is_half(second);
    if !is_same || !is_whole {
        return None;
    }
    Some(millimetres(first)? + millimetres(second)?)
}

fn millimetres(part: &HalfHour) -> Option<f64> {
    let mm = match part.water {
        Water::MmPerHour(rate) => rate * part.time.duration_s() as f64 / 3600.0,
        Water::Mm(sum) => sum,
    };
    // The mark of a gap is below zero.
    (part.is_good && mm.is_finite() && mm >= 0.0).then_some(mm)
}
