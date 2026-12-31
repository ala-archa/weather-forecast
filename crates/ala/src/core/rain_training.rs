//! Finds the calibration for the mark of rain out of the days that are over.
//!
//! Logistic regression with one fact, the logarithm of the mean water of the members. The
//! slope is held back with the strength of one, the constant is free, and both classes
//! have the same weight. The minimum is only one, so it is found the same way always.

use super::limits::exact_sum;
use super::rain::RainFit;
use thiserror::Error;

/// A sane problem needs less than ten.
const MOST_STEPS: u32 = 100;
/// Largest slope of the loss at the minimum, per row.
const FLAT: f64 = 1e-12;

/// One date of the past: mean water of the members in mm, and whether the mark was there.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RainDay {
    pub water: f64,
    pub is_marked: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrainedRain {
    pub fit: RainFit,
    pub days: usize,
    pub marked: usize,
    pub steps: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RainTrainingError {
    #[error("the water of a day is not an amount")]
    NotAnAmount,
    #[error("the days have only one of the two outcomes")]
    OneOutcome,
    #[error("the search did not converge")]
    NotConverged,
}

pub fn train_rain(days: &[RainDay]) -> Result<TrainedRain, RainTrainingError> {
    let is_amount = |day: &RainDay| day.water.is_finite() && day.water >= 0.0;
    if !days.iter().all(is_amount) {
        return Err(RainTrainingError::NotAnAmount);
    }
    let marked = days.iter().filter(|day| day.is_marked).count();
    if marked == 0 || marked == days.len() {
        return Err(RainTrainingError::OneOutcome);
    }
    let enough = FLAT * days.len() as f64;
    let mut fit = RainFit {
        bias: 0.0,
        slope: 0.0,
    };
    for steps in 0..=MOST_STEPS {
        let point = Point::at(&fit, days).ok_or(RainTrainingError::NotConverged)?;
        if point.down.iter().all(|one| one.abs() <= enough) {
            return Ok(TrainedRain {
                fit,
                days: days.len(),
                marked,
                steps,
            });
        }
        fit = point
            .next(&fit, days)
            .ok_or(RainTrainingError::NotConverged)?;
    }
    Err(RainTrainingError::NotConverged)
}

/// The loss with its first and second derivatives by the constant and the slope.
struct Point {
    loss: f64,
    down: [f64; 2],
    bend: [f64; 3],
}

impl Point {
    fn at(fit: &RainFit, days: &[RainDay]) -> Option<Self> {
        let mut terms = Vec::with_capacity(days.len());
        for day in days {
            let fact = day.water.ln_1p();
            let share = fit.probability(day.water)?;
            let rest = share - f64::from(u8::from(day.is_marked));
            terms.push((fact, rest, share * (1.0 - share)));
        }
        let sum = |of: fn(&(f64, f64, f64)) -> f64| exact_sum(terms.iter().map(of));
        let point = Self {
            loss: loss(fit, days),
            down: [sum(|one| one.1), sum(|one| one.1 * one.0) + fit.slope],
            bend: [
                sum(|one| one.2),
                sum(|one| one.2 * one.0),
                sum(|one| one.2 * one.0 * one.0) + 1.0,
            ],
        };
        point.loss.is_finite().then_some(point)
    }

    /// A step of Newton, halved until the loss does not grow.
    fn next(&self, fit: &RainFit, days: &[RainDay]) -> Option<RainFit> {
        let [a, b, c] = self.bend;
        let [down, side] = self.down;
        let area = a * c - b * b;
        let (bias, slope) = ((c * down - b * side) / area, (a * side - b * down) / area);
        if !bias.is_finite() || !slope.is_finite() {
            return None;
        }
        // Near the minimum the loss is flat within its rounding.
        let limit = self.loss + 1e-12 * self.loss.abs();
        let mut part = 1.0;
        for _ in 0..60 {
            let next = RainFit {
                bias: fit.bias - part * bias,
                slope: fit.slope - part * slope,
            };
            if loss(&next, days) <= limit {
                return Some(next);
            }
            part /= 2.0;
        }
        None
    }
}

fn loss(fit: &RainFit, days: &[RainDay]) -> f64 {
    let rows = days.iter().map(|day| {
        let odds = fit.bias + fit.slope * day.water.ln_1p();
        let against = if day.is_marked { -odds } else { odds };
        // ln(1 + exp(x)) without an overflow.
        against.max(0.0) + (-against.abs()).exp().ln_1p()
    });
    exact_sum(rows) + fit.slope * fit.slope / 2.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn day(water: f64, is_marked: bool) -> RainDay {
        RainDay { water, is_marked }
    }

    #[test]
    fn j15_training_finds_the_minimum_of_the_loss() {
        let days = [
            day(0.0, false),
            day(0.1, false),
            day(0.4, true),
            day(2.0, false),
            day(3.0, true),
            day(9.0, true),
        ];
        let found = train_rain(&days).unwrap();
        assert_eq!((found.days, found.marked), (6, 3));
        let least = loss(&found.fit, &days);
        for (bias, slope) in [(1e-3, 0.0), (-1e-3, 0.0), (0.0, 1e-3), (0.0, -1e-3)] {
            let near = RainFit {
                bias: found.fit.bias + bias,
                slope: found.fit.slope + slope,
            };
            assert!(loss(&near, &days) > least);
        }
        // The constant is free, so the mean chance is the frequency of the mark.
        let chances = days
            .iter()
            .map(|one| found.fit.probability(one.water).unwrap());
        assert!((exact_sum(chances) / 6.0 - 0.5).abs() < 1e-10);
    }

    #[test]
    fn j15_order_of_the_days_does_not_matter() {
        let mut days: Vec<_> = (0..40)
            .map(|n| day(f64::from(n * 7 % 11), n % 3 == 0))
            .collect();
        let first = train_rain(&days).unwrap().fit;
        days.reverse();
        let other = train_rain(&days).unwrap().fit;
        // Only the rounding of the sums differs.
        assert!((other.bias - first.bias).abs() < 1e-10);
        assert!((other.slope - first.slope).abs() < 1e-10);
    }

    #[test]
    fn j15_days_that_are_told_apart_wholly_still_converge() {
        let days: Vec<_> = (0..20).map(|n| day(f64::from(n) * 50.0, n >= 10)).collect();
        let fit = train_rain(&days).unwrap().fit;
        assert!(fit.slope > 0.0 && fit.slope.is_finite());
    }

    #[test]
    fn j15_training_refuses_one_outcome_and_what_is_not_an_amount() {
        let one = Err(RainTrainingError::OneOutcome);
        assert_eq!(train_rain(&[]), one);
        assert_eq!(train_rain(&[day(1.0, true), day(0.0, true)]), one);
        assert_eq!(train_rain(&[day(1.0, false)]), one);
        for water in [f64::NAN, f64::INFINITY, -0.1] {
            let days = [day(water, true), day(0.0, false)];
            assert_eq!(train_rain(&days), Err(RainTrainingError::NotAnAmount));
        }
    }
}
