//! Whether a method is better than its control. The answer has to be the same for
//! everybody, so the limits are here and not in a report.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::blocks::interval;
use super::day;
use crate::core::cold::{COLD_C, ColdCase, cold_risk, cold_spells};
use crate::core::score::Period;
use crate::domain::{UtcHour, UtcOffset};

/// Independent dates and complete cold spells that an answer needs.
const LEAST_DATES: usize = 30;
const LEAST_SPELLS: usize = 30;
/// The cold whose spells are counted.
const MAIN_COLD_C: f64 = -10.0;
/// Least gain of the mean absolute error, and the largest loss within a part of the day.
const LEAST_GAIN: f64 = 0.03;
const LARGEST_LOSS: f64 = 0.05;

/// One hour that both have told and that was measured.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Duel {
    pub target: UtcHour,
    pub method: f64,
    pub control: f64,
    pub truth: f64,
}

impl Duel {
    fn loss(&self) -> f64 {
        (self.method - self.truth).abs() - (self.control - self.truth).abs()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Decision {
    /// Surely worse than the control, however short the trial was.
    Worse,
    Insufficient,
    /// There was enough to see, and it was not good enough.
    Refused,
    /// Allows nothing by itself.
    Passed,
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Worse => "worse",
            Self::Insufficient => "insufficient",
            Self::Refused => "refused",
            Self::Passed => "passed",
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Judged {
    pub hours: usize,
    pub dates: usize,
    pub blocks: usize,
    /// Complete spells of the main cold with a forecast for every hour.
    pub spells: usize,
    /// Mean absolute errors, absent without hours.
    pub mae: Option<(f64, f64)>,
    /// Mean errors of the method and of the control.
    pub bias: Option<(f64, f64)>,
    /// Of the difference of the mean absolute errors, 95 %.
    pub interval: Option<(f64, f64)>,
    /// Cold hours that were missed at the main cold.
    pub missed: (usize, usize),
    pub decision: Decision,
}

impl Judged {
    /// Method minus control.
    pub fn gain(&self) -> Option<f64> {
        self.mae.map(|(method, control)| method - control)
    }
}

/// Compares two methods in the hours of a trial that has begun at `from`. The spells come
/// from all measurements of the place.
pub fn judge(
    from: UtcHour,
    duels: &[Duel],
    measured: &BTreeMap<UtcHour, f64>,
    local: UtcOffset,
) -> Judged {
    let cases: Vec<_> = duels.iter().map(|one| (one.target, one.loss())).collect();
    let (blocks, interval) = interval(from, &cases, |losses| {
        mean(losses.iter().map(|loss| **loss))
    });
    let mae = errors(duels, f64::abs);
    let dates: BTreeSet<i64> = duels.iter().map(|one| day(one.target)).collect();
    let risks = COLD_C.map(|limit| risks(duels, measured, limit));
    let main = COLD_C
        .iter()
        .zip(&risks)
        .find(|(limit, _)| **limit == MAIN_COLD_C);
    let main = main.map_or((Default::default(), 0), |(_, risks)| {
        ((risks[0].0, risks[1].0), risks[0].3)
    });
    let (missed, spells) = main;
    let is_colder = risks.iter().all(no_more);
    let is_better = mae
        .is_some_and(|(method, control)| control > 0.0 && method <= control * (1.0 - LEAST_GAIN));
    let is_even = [Period::Day, Period::Night].into_iter().all(|period| {
        let part = duels
            .iter()
            .filter(|one| Period::of(one.target, local).contains(&period));
        let part: Vec<Duel> = part.copied().collect();
        errors(&part, f64::abs)
            .is_none_or(|(method, control)| method <= control * (1.0 + LARGEST_LOSS))
    });
    let decision = match interval {
        Some((low, _)) if low > 0.0 => Decision::Worse,
        Some((_, high)) if dates.len() >= LEAST_DATES && spells >= LEAST_SPELLS => {
            if is_better && high < 0.0 && is_even && is_colder {
                Decision::Passed
            } else {
                Decision::Refused
            }
        }
        _ => Decision::Insufficient,
    };
    Judged {
        hours: duels.len(),
        dates: dates.len(),
        blocks,
        spells,
        mae,
        bias: errors(duels, |error| error),
        interval,
        missed,
        decision,
    }
}

/// Whether the method misses no more hours, spells and starts of any cold than the
/// control.
pub(super) fn misses_no_more(duels: &[Duel], measured: &BTreeMap<UtcHour, f64>) -> bool {
    COLD_C
        .iter()
        .all(|&limit| no_more(&risks(duels, measured, limit)))
}

fn no_more([method, control]: &[Risk; 2]) -> bool {
    method.0 <= control.0 && method.1 <= control.1 && method.2 <= control.2
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> Option<f64> {
    let count = values.len();
    (count > 0).then(|| values.sum::<f64>() / count as f64)
}

/// Of the method and of the control.
pub(super) fn errors(duels: &[Duel], size: impl Fn(f64) -> f64) -> Option<(f64, f64)> {
    let of = |value: fn(&Duel) -> f64| mean(duels.iter().map(|one| size(value(one) - one.truth)));
    Some((of(|one| one.method)?, of(|one| one.control)?))
}

/// Missed hours, spells and starts, and all spells.
type Risk = (usize, usize, usize, usize);

/// Of the method and of the control.
fn risks(duels: &[Duel], measured: &BTreeMap<UtcHour, f64>, limit: f64) -> [Risk; 2] {
    let spells = cold_spells(measured, limit);
    [|one: &Duel| one.method, |one: &Duel| one.control].map(|value| {
        let case = |one: &Duel| ColdCase {
            target: one.target,
            forecast: Some(value(one)),
            truth: Some(one.truth),
        };
        let cases: Vec<_> = duels.iter().map(case).collect();
        let risk = cold_risk(&cases, &spells, limit);
        (
            risk.missed,
            risk.spells_missed,
            risk.starts_missed,
            risk.spells,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    /// A cold night of six hours every day.
    fn truth(number: i64) -> f64 {
        if number.rem_euclid(24) < 6 {
            -12.0
        } else {
            -4.0
        }
    }

    /// Forecasts of so many days, too cold by the given errors of the method and the
    /// control.
    fn trial(days: i64, errors: impl Fn(i64) -> (f64, f64)) -> Judged {
        trial_of(days, truth, errors)
    }

    fn trial_of(
        days: i64,
        truth: impl Fn(i64) -> f64,
        errors: impl Fn(i64) -> (f64, f64),
    ) -> Judged {
        let measured = (-1..=days * 24).map(|one| (hour(one), truth(one)));
        let duel = |one: i64| {
            let (method, control) = errors(one);
            Duel {
                target: hour(one),
                method: truth(one) - method,
                control: truth(one) - control,
                truth: truth(one),
            }
        };
        let duels: Vec<_> = (0..days * 24).map(duel).collect();
        judge(hour(0), &duels, &measured.collect(), BISHKEK)
    }

    #[test]
    fn clear_gain_passes_only_after_30_days() {
        let found = trial(30, |_| (0.5, 1.0));
        assert_eq!((found.hours, found.dates, found.blocks), (720, 30, 6));
        assert_eq!((found.spells, found.missed), (30, (0, 0)));
        assert_eq!(found.mae, Some((0.5, 1.0)));
        assert_eq!(found.bias, Some((-0.5, -1.0)));
        assert_eq!(found.interval, Some((-0.5, -0.5)));
        assert_eq!(found.decision, Decision::Passed);
        assert_eq!(trial(29, |_| (0.5, 1.0)).decision, Decision::Insufficient);
        assert_eq!(judge(hour(0), &[], &BTreeMap::new(), BISHKEK).mae, None);
    }

    #[test]
    fn dates_and_cold_spells_are_both_needed() {
        let of = |days, truth: fn(i64) -> f64| {
            let found = trial_of(days, truth, |_| (0.5, 1.0));
            (found.dates, found.spells, found.decision)
        };
        // Cold twice a day.
        let twice = |one: i64| truth(one.rem_euclid(12));
        assert_eq!(of(29, twice), (29, 58, Decision::Insufficient));
        assert_eq!(of(30, twice), (30, 60, Decision::Passed));
        let rarely = |one: i64| if one < 29 * 24 { truth(one) } else { -4.0 };
        assert_eq!(of(40, rarely), (40, 29, Decision::Insufficient));
    }

    #[test]
    fn small_unsure_or_uneven_gain_is_refused() {
        let of = |errors: fn(i64) -> (f64, f64)| trial(30, errors).decision;
        assert_eq!(of(|_| (0.96, 1.0)), Decision::Passed);
        assert_eq!(of(|_| (0.98, 1.0)), Decision::Refused);
        // Two blocks of the six are much worse.
        assert_eq!(
            of(|one| (if one < 240 { 1.4 } else { 0.5 }, 1.0)),
            Decision::Refused
        );
        // Good on the whole, but not from 09:00 to 16:59 in Bishkek.
        let day = |one: i64| (3..11).contains(&one.rem_euclid(24));
        assert!(day(3));
        assert_eq!(
            of(|one| (
                if (3..11).contains(&one.rem_euclid(24)) {
                    1.06
                } else {
                    0.1
                },
                1.0
            )),
            Decision::Refused
        );
        assert_eq!(
            of(|one| (
                if (3..11).contains(&one.rem_euclid(24)) {
                    1.04
                } else {
                    0.1
                },
                1.0
            )),
            Decision::Passed
        );
        // The same worse hours are not a part of the day where the sun is elsewhere.
        let truths: BTreeMap<_, _> = (-1..=720).map(|one| (hour(one), truth(one))).collect();
        let duels = (0..720).map(|one| Duel {
            target: hour(one),
            method: truth(one) - if day(one) { 1.06 } else { 0.1 },
            control: truth(one) - 1.0,
            truth: truth(one),
        });
        let duels: Vec<_> = duels.collect();
        let at = |minutes| {
            let local = UtcOffset::from_minutes(minutes);
            judge(hour(0), &duels, &truths, local).decision
        };
        assert_eq!([at(360), at(-60)], [Decision::Refused, Decision::Passed]);
        // Nothing can be better than a control without errors.
        assert_eq!(of(|_| (0.0, 0.0)), Decision::Refused);
    }

    #[test]
    fn missed_cold_is_not_paid_for_by_the_mean() {
        // Warmer by half a degree instead of colder by one, but above the threshold in
        // the first hour of the night.
        let warm = |by: f64| move |one: i64| (if one.rem_euclid(24) == 0 { -by } else { 0.5 }, 1.0);
        assert_eq!(trial(30, warm(1.9)).decision, Decision::Passed);
        let found = trial(30, warm(2.1));
        assert_eq!(found.missed, (30, 0));
        assert_eq!(found.decision, Decision::Refused);
    }

    #[test]
    fn t16_control_without_errors_stays() {
        let found = trial(40, |_| (0.0, 0.0));
        assert_eq!((found.mae, found.spells), (Some((0.0, 0.0)), 40));
        assert_eq!(found.decision, Decision::Refused);
    }

    #[test]
    fn sure_loss_is_told_even_after_a_short_trial() {
        assert_eq!(trial(10, |_| (1.1, 1.0)).decision, Decision::Worse);
        assert_eq!(trial(9, |_| (1.1, 1.0)).decision, Decision::Insufficient);
    }
}
