//! What is left of the daily forecasts when the last ones have not come. Research only.
//!
//! Shares are those of the day when each forecast was made, nothing is worked out again.
//! Members and sums of different runs are never put together, only their shares are.

use super::limits::{are_shares, exact_sum};

/// Ways to use the forecasts that are left.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Remembered {
    /// Forecasts that are left.
    pub count: usize,
    /// The newest one, the control for the others.
    pub last: f64,
    /// That of a day before the last. An older one does not stand in for it.
    pub previous: Option<f64>,
    /// Of all that are left. With a single one there is nothing to compare.
    pub mean: Option<f64>,
    pub highest: Option<f64>,
}

impl Remembered {
    /// `shares` are of every planned day, the newest first, and the first `hidden` of them
    /// have not come. Nothing when none is left.
    pub fn of(shares: &[Option<f64>], hidden: usize) -> Option<Self> {
        let days = shares
            .iter()
            .skip(hidden)
            .map(|share| share.filter(|one| are_shares(&[*one])));
        let mut days = days.skip_while(Option::is_none);
        let last = days.next()??;
        let previous = days.next().flatten();
        let known: Vec<f64> = [Some(last), previous]
            .into_iter()
            .chain(days)
            .flatten()
            .collect();
        let several = (known.len() > 1).then_some(known.as_slice());
        Some(Self {
            count: known.len(),
            last,
            previous,
            mean: several.map(|all| exact_sum(all.iter().copied()) / all.len() as f64),
            highest: several.and_then(|all| all.iter().copied().reduce(f64::max)),
        })
    }
}
