//! The mark of rain at the lower station out of the water of the ensemble, and its
//! chances together with wind and cold.
//!
//! The water of a member keeps its order: a wet member is never less likely to have the
//! mark than a dry one. The weights are neither an amount of water nor its time, so they
//! are not to be cut into the parts of a day.

use super::chances::{EventLimits, cold_members, wet_members, wind_members};
use super::limits::{are_shares, exact_sum, reaches};
use super::window::{MEMBERS, Outing};

/// Logistic regression on the mean water of the members. It belongs to one lead, one
/// length of the window and one definition of the mark, whoever takes it checks that.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RainFit {
    pub bias: f64,
    pub slope: f64,
}

impl RainFit {
    /// Probability of the mark for the mean water of a window in mm.
    pub fn probability(&self, water: f64) -> Option<f64> {
        let odds = self.bias + self.slope * water.ln_1p();
        if !odds.is_finite() || water < 0.0 {
            return None;
        }
        // Neither of the two overflows.
        Some(if odds < 0.0 {
            odds.exp() / (1.0 + odds.exp())
        } else {
            1.0 / (1.0 + (-odds).exp())
        })
    }
}

impl Outing {
    /// Mean over the members of the whole water in mm, what a fit is made of and takes.
    pub fn mean_water(&self) -> Option<f64> {
        let amounts = self.water.as_ref().ok()?;
        Some(exact_sum(amounts.iter().flatten().copied()) / f64::from(MEMBERS))
    }
}

/// Weight of the mark in a member, when a part `wet` of the members is wet and the mark
/// has the probability `mark`. The mean over all members is `mark` again.
pub fn mark_weight(is_wet: bool, wet: f64, mark: f64) -> f64 {
    if wet == 0.0 || wet == 1.0 {
        // The members do not tell which of them would have the mark.
        mark
    } else if is_wet {
        (mark / wet).min(1.0)
    } else {
        ((mark - wet) / (1.0 - wet)).max(0.0)
    }
}

/// Shares from 0 to 1 with the mark in the place of the water of the model. Those without
/// the mark are in [`super::Chances`] and do not change.
///
/// All but the mark are absent when the wind or the cold is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RegionChances {
    pub mark: f64,
    pub with_wind: Option<f64>,
    pub with_cold: Option<f64>,
    /// Of wind, cold and the mark at least one.
    pub any: Option<f64>,
    pub two: Option<f64>,
    pub three: Option<f64>,
}

impl RegionChances {
    /// Nothing without the water or with a fit that gives no number. The chances without
    /// a calibration stay valid then, but they are not those of the mark. The limits
    /// are those of [`super::Chances::of`].
    pub fn of(outing: &Outing, fit: &RainFit, limits: EventLimits) -> Option<Self> {
        let count = f64::from(MEMBERS);
        let mark = fit.probability(outing.mean_water()?)?;
        let wet = wet_members(outing, limits)?;
        let part = wet.iter().filter(|&&is_wet| is_wet).count() as f64 / count;
        let weights: Vec<f64> = wet
            .iter()
            .map(|&is_wet| mark_weight(is_wet, part, mark))
            .collect();
        let mean = |values: &mut dyn Iterator<Item = f64>| exact_sum(values) / count;
        let error = mean(&mut weights.iter().copied()) - mark;
        if !are_shares(&[mark]) || !reaches(0.0, error.abs()) {
            return None;
        }

        let (wind, cold) = (wind_members(outing, limits), cold_members(outing, limits));
        let with = |factor: &Option<Vec<bool>>| {
            let pairs = factor.as_ref()?.iter().zip(&weights);
            Some(mean(
                &mut pairs
                    .filter(|(is_met, _)| **is_met)
                    .map(|(_, weight)| *weight),
            ))
        };
        let other: Option<Vec<usize>> = wind.as_ref().zip(cold.as_ref()).map(|(wind, cold)| {
            let pairs = wind.iter().zip(cold);
            pairs
                .map(|(&wind, &cold)| usize::from(wind) + usize::from(cold))
                .collect()
        });
        let at_least = |least: usize| {
            let members = other.as_ref()?.iter().zip(&weights);
            Some(mean(&mut members.map(|(&met, &weight)| {
                if met >= least {
                    1.0
                } else if met + 1 == least {
                    weight
                } else {
                    0.0
                }
            })))
        };
        Some(Self {
            mark,
            with_wind: with(&wind),
            with_cold: with(&cold),
            any: at_least(1),
            two: at_least(2),
            three: at_least(3),
        })
    }
}
