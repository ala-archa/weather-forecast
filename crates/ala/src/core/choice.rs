//! Which of the next three dates the shares are lower for, and whether to change the date
//! on the second evening. Research only: nobody is told when to go.
//!
//! Dates are numbered from 0, always those of the first evening. Nothing here knows how
//! the weather turned out.

use super::limits::{are_shares, exact_sum, exceeds, reaches};
use super::window::{MEMBERS, Outing};

/// The earliest of the least, equal up to rounding.
fn earliest_least(scores: &[f64]) -> Option<(usize, f64)> {
    if !scores.iter().all(|score| score.is_finite()) {
        return None;
    }
    let least = scores.iter().copied().reduce(f64::min)?;
    let place = scores.iter().position(|&score| !exceeds(score, least))?;
    Some((place, least))
}

/// Leaves the first date only when the least score is lower by the margin at least. The
/// scores may be above 1, for shares there is [`choose_date`].
pub fn choose_by_score(scores: [Option<f64>; 3], margin: f64) -> Option<usize> {
    let [Some(first), Some(second), Some(third)] = scores else {
        return None;
    };
    let (place, least) = earliest_least(&[first, second, third])?;
    are_shares(&[margin]).then(|| {
        if reaches(first - least, margin) {
            place
        } else {
            0
        }
    })
}

/// The same for shares. A date without its share is not a bad one: there is no choice.
pub fn choose_date(shares: [Option<f64>; 3], margin: f64) -> Option<usize> {
    let mut known = shares.into_iter().flatten();
    let is_sound = known.all(|share| are_shares(&[share]));
    is_sound.then(|| choose_by_score(shares, margin)).flatten()
}

/// Whether even the best date is above the limit. It does not depend on the margin of a
/// change. Nothing without all three.
pub fn is_refused(shares: [Option<f64>; 3], limit: f64) -> Option<bool> {
    let best = choose_date(shares, 0.0)?;
    are_shares(&[limit]).then_some(exceeds(shares[best]?, limit))
}

/// What the second evening says about the second or the third date of the first one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Review {
    /// There was no date to keep, or it was the first one.
    NotNeeded,
    /// The date stays, but nothing was compared.
    Unavailable(usize),
    Compared(usize),
}

/// `fresh` are the shares of the second and the third date, both of the same new run.
/// Shares of the first evening do not take part.
pub fn review(chosen: Option<usize>, fresh: [Option<f64>; 2], margin: f64) -> Review {
    let Some(kept @ (1 | 2)) = chosen else {
        return Review::NotNeeded;
    };
    let [Some(second), Some(third)] = fresh else {
        return Review::Unavailable(kept);
    };
    let is_sound = are_shares(&[second, third, margin]);
    let Some((place, least)) = earliest_least(&[second, third]).filter(|_| is_sound) else {
        return Review::Unavailable(kept);
    };
    let own = if kept == 1 { second } else { third };
    Review::Compared(if reaches(own - least, margin) {
        place + 1
    } else {
        kept
    })
}

/// How many fewer bad outings a candidate has than the control, when not every truth is
/// known: from the first number to the second. These are not a confidence interval.
///
/// `dates` are the numbers of choices of every date by the control and by the candidate,
/// so a truth that both of them took cancels out.
pub fn saved_outings(dates: impl IntoIterator<Item = ([u32; 2], Option<bool>)>) -> (i64, i64) {
    let mut bounds = (0, 0);
    for ([control, candidate], is_bad) in dates {
        let change = i64::from(control) - i64::from(candidate);
        let (low, high) = match is_bad {
            Some(true) => (change, change),
            Some(false) => (0, 0),
            None => (change.min(0), change.max(0)),
        };
        bounds = (bounds.0 + low, bounds.1 + high);
    }
    bounds
}

/// Scores of the simple rules for a date, less is better in all of them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SimpleScores {
    /// Mean of the highest gust of each member.
    pub gust: Option<f64>,
    /// Mean of the lowest temperature of each member with the other sign.
    pub cold: Option<f64>,
    /// Mean water.
    pub water: Option<f64>,
}

impl SimpleScores {
    /// `outing` is that of the model without corrections.
    pub fn of(outing: &Outing) -> Self {
        fn mean<E>(
            members: &Result<Vec<Vec<f64>>, E>,
            of_member: fn(&[f64]) -> f64,
        ) -> Option<f64> {
            let members = members.as_ref().ok()?.iter();
            Some(exact_sum(members.map(|one| of_member(one))) / f64::from(MEMBERS))
        }
        let highest = |values: &[f64]| values.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let coldest = |values: &[f64]| -values.iter().copied().fold(f64::INFINITY, f64::min);
        Self {
            gust: mean(&outing.gust, highest),
            cold: mean(&outing.temperature, coldest),
            water: mean(&outing.water, |values| values.iter().sum()),
        }
    }
}
