//! A return later than planned: whether the longer outing would choose another date, and
//! what begins only after the planned end. Research only.

use super::limits::{are_shares, exceeds};

/// Share of either of two events as if they had nothing to do with each other. Outings of
/// different lengths are compared by it, the fits of the mark are not the same for them.
pub fn either_independent(one: f64, other: f64) -> Option<f64> {
    are_shares(&[one, other]).then_some(1.0 - (1.0 - one) * (1.0 - other))
}

/// Whether the second date is better by more than the margin. The margin itself is not
/// enough here, in [`super::choose_date`] it is: these are two protocols.
pub fn is_second_better(shares: [Option<f64>; 2], margin: f64) -> Option<bool> {
    let [first, second] = [shares[0]?, shares[1]?];
    are_shares(&[first, second, margin]).then(|| exceeds(first - second, margin))
}

/// Bad weather in the last part of an outing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Onset {
    /// It was bad before that already, so nothing could begin.
    Before,
    Began,
    Quiet,
    Unknown,
}

impl Onset {
    /// `passed` is about the whole time from the start of the outing. With only a part of
    /// it the weather that has come back would count as new.
    pub fn of(passed: Option<bool>, last: Option<bool>) -> Self {
        match (passed, last) {
            (Some(true), _) => Self::Before,
            (Some(false), Some(true)) => Self::Began,
            (Some(false), Some(false)) => Self::Quiet,
            (None, _) | (_, None) => Self::Unknown,
        }
    }
}
