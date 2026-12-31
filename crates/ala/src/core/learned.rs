//! Corrections of a temperature by the errors that the same series of forecasts had
//! before. Every one starts from the uncorrected value, they are never put together.

use std::collections::BTreeMap;

use super::fading::median;
use crate::domain::{UtcHour, UtcInstant};

/// Age of the errors in hours, counted back from the hour that is corrected.
const LEARNED_AGES_H: std::ops::RangeInclusive<i64> = 96..=815;

/// Ways to choose the past hours whose errors stand for the present one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Learned {
    /// All hours of 30 days.
    Month,
    /// The same hour of the day on 30 dates.
    Hour30d,
}

impl Learned {
    pub const ALL: [Self; 2] = [Self::Month, Self::Hour30d];

    pub fn id(self) -> &'static str {
        match self {
            Self::Month => "month",
            Self::Hour30d => "hour30d",
        }
    }

    /// Hours between the errors, and the least number of them.
    fn rule(self) -> (i64, usize) {
        match self {
            Self::Month => (1, 240),
            Self::Hour30d => (24, 10),
        }
    }
}

/// An earlier forecast of the same series and lead with the measurement of its hour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PastPair {
    pub valid: UtcHour,
    /// When all of it was known.
    pub ready_at: UtcInstant,
    pub forecast: f64,
    pub measured: f64,
}

/// What has become of the correction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// Also with a median of zero.
    Applied,
    /// Too few errors. As for the ones below, the uncorrected value stays.
    Insufficient,
    /// An hour has two different errors.
    Conflict,
    /// An error is not a number.
    Invalid,
}

impl Outcome {
    pub fn id(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Insufficient => "insufficient",
            Self::Conflict => "conflict",
            Self::Invalid => "invalid",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Correction {
    /// Median of the forecasts minus the measurements, to be taken from the forecast.
    pub bias: Option<f64>,
    /// Hours of the errors that were looked at.
    pub hours: Vec<UtcHour>,
    pub outcome: Outcome,
}

/// Correction of one hour out of what was known at the cutoff. Older pairs do not replace
/// those that are missing in the window.
pub fn learned(way: Learned, target: UtcHour, cutoff: UtcHour, pairs: &[PastPair]) -> Correction {
    let (step, least) = way.rule();
    let cutoff = UtcInstant::from(cutoff.start());
    // Before anything else: not even a conflict of the future may be seen.
    let known = pairs
        .iter()
        .filter(|one| one.ready_at <= cutoff && UtcInstant::from(one.valid.start()) <= cutoff);
    let chosen = known.filter(|one| {
        let age = target.hours_since(one.valid);
        LEARNED_AGES_H.contains(&age) && age % step == 0
    });
    let mut slots = BTreeMap::new();
    let (mut is_invalid, mut is_conflict) = (false, false);
    for one in chosen {
        is_invalid |= !(one.forecast - one.measured).is_finite();
        let values = (one.forecast, one.measured);
        let before = slots.insert(one.valid, values);
        is_conflict |= before.is_some_and(|before| before != values);
    }
    let mut errors: Vec<f64> = slots.values().map(|(told, was)| told - was).collect();
    let outcome = match () {
        () if is_invalid => Outcome::Invalid,
        () if is_conflict => Outcome::Conflict,
        () if errors.len() < least => Outcome::Insufficient,
        () => Outcome::Applied,
    };
    Correction {
        bias: median(&mut errors).filter(|_| outcome == Outcome::Applied),
        hours: slots.into_keys().collect(),
        outcome,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> UtcHour {
        "2026-12-31T12:00:00Z".parse().unwrap()
    }

    fn cutoff() -> UtcHour {
        target().checked_add(-24).unwrap()
    }

    /// Errors of so many hours before the target.
    fn past(ages: impl IntoIterator<Item = i64>, error: impl Fn(i64) -> f64) -> Vec<PastPair> {
        let pair = |age: i64| {
            let valid = target().checked_add(-age).unwrap();
            PastPair {
                valid,
                ready_at: valid.checked_add(1).unwrap().start().into(),
                forecast: error(age) - 8.0,
                measured: -8.0,
            }
        };
        ages.into_iter().map(pair).collect()
    }

    fn judged(way: Learned, pairs: &[PastPair]) -> (Option<f64>, usize, Outcome) {
        let found = learned(way, target(), cutoff(), pairs);
        (found.bias, found.hours.len(), found.outcome)
    }

    #[test]
    fn t13_month_needs_240_hours_of_its_window() {
        let month = |ages| judged(Learned::Month, &past(ages, |_| -2.5));
        assert_eq!(month(96..=335), (Some(-2.5), 240, Outcome::Applied));
        assert_eq!(month(96..=334), (None, 239, Outcome::Insufficient));
        assert_eq!(month(576..=815), (Some(-2.5), 240, Outcome::Applied));
        // One hour nearer or further than the window is no error of it.
        assert_eq!(month(95..=334), (None, 239, Outcome::Insufficient));
        assert_eq!(month(577..=816), (None, 239, Outcome::Insufficient));
        assert_eq!(month(0..=2000), (Some(-2.5), 720, Outcome::Applied));
        assert_eq!(month(0..=0), (None, 0, Outcome::Insufficient));
    }

    #[test]
    fn t13_hour_of_the_day_needs_10_dates_of_its_own() {
        let daily = |ages: std::ops::RangeInclusive<i64>| {
            let pairs = past(ages.step_by(24), |_| -2.5);
            judged(Learned::Hour30d, &pairs)
        };
        assert_eq!(daily(96..=312), (Some(-2.5), 10, Outcome::Applied));
        assert_eq!(daily(96..=311), (None, 9, Outcome::Insufficient));
        assert_eq!(daily(72..=2000).1, 30);
        assert_eq!(daily(576..=792), (Some(-2.5), 10, Outcome::Applied));
        assert_eq!(daily(792..=2000).1, 1);
        // Neither other hours nor a repeated one make up for a date.
        assert_eq!(daily(97..=815).1, 0);
        let mut pairs = past((96..=311).step_by(24), |_| -2.5);
        pairs.extend(past(793..=815, |_| -2.5));
        pairs.push(pairs[0]);
        assert_eq!(judged(Learned::Hour30d, &pairs).1, 9);
        assert_eq!(judged(Learned::Month, &pairs).1, 9 + 23);
    }

    #[test]
    fn t13_medians_do_not_depend_on_each_other() {
        // The hour of the target is 3 degrees too cold, all others are 1 degree too warm.
        let of_age = |age: i64| if age % 24 == 0 { -3.0 } else { 1.0 };
        let pairs = past(96..=815, of_age);
        let of = |way| judged(way, &pairs).0;
        assert_eq!(
            (of(Learned::Month), of(Learned::Hour30d)),
            (Some(1.0), Some(-3.0))
        );
    }

    #[test]
    fn t13_median_may_be_of_any_sign_or_zero() {
        let of = |error: fn(i64) -> f64| judged(Learned::Month, &past(96..=335, error)).0;
        assert_eq!(of(|_| 0.0), Some(0.0));
        assert_eq!(of(|age| if age < 216 { -1.0 } else { 2.0 }), Some(0.5));
        // The middle one, not the mean. Large ones are not cut either.
        assert_eq!(of(|age| if age < 100 { 60.0 } else { 7.0 }), Some(7.0));
    }

    #[test]
    fn t13_two_errors_of_an_hour_are_one_or_a_conflict() {
        let mut pairs = past(96..=334, |_| 1.0);
        pairs.push(pairs[0]);
        let few = (None, 239, Outcome::Insufficient);
        assert_eq!(judged(Learned::Month, &pairs), few);
        let mut pairs = past(96..=335, |_| 1.0);
        let mut other = pairs[7];
        other.measured += 0.5;
        pairs.push(other);
        let conflict = (None, 240, Outcome::Conflict);
        assert_eq!(judged(Learned::Month, &pairs), conflict);
        // One that has come after the cutoff does not exist yet.
        let last = pairs.last_mut().unwrap();
        last.ready_at = UtcInstant::from(cutoff().start());
        assert_eq!(judged(Learned::Month, &pairs), conflict);
        let last = pairs.last_mut().unwrap();
        last.ready_at = last
            .ready_at
            .checked_add(std::time::Duration::from_nanos(1))
            .unwrap();
        let applied = (Some(1.0), 240, Outcome::Applied);
        assert_eq!(judged(Learned::Month, &pairs), applied);
        pairs[0].forecast = f64::NAN;
        assert_eq!(judged(Learned::Month, &pairs).2, Outcome::Invalid);
    }

    #[test]
    fn t02_error_of_the_future_is_not_used() {
        // The window of a near target ends before the cutoff, that of a far one does not.
        let far = cutoff().checked_add(100).unwrap();
        let mut pairs = past(-200..=700, |_| 1.0);
        for pair in &mut pairs {
            pair.ready_at = "2026-01-01T00:00:00Z".parse().unwrap();
        }
        let found = learned(Learned::Month, far, cutoff(), &pairs);
        assert_eq!(found.hours.last(), Some(&cutoff()));
    }
}
