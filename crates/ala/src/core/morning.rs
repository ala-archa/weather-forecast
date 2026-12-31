//! The gusts of the afternoon after those of the morning were measured. An experiment:
//! it neither replaces a forecast nor takes back a signal.

use super::limits::exact_sum;
use super::window::{MEMBERS, Outing};
use crate::domain::{UtcInstant, UtcSecond};

/// How far from the measured gust a member may be, m/s.
const SPREAD: f64 = 2.0;
/// Hours in one block of the ensemble.
const BLOCK_H: usize = 3;

/// Shares of the members with a gust of the limit or more in the second half of the
/// outing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Afternoon {
    /// All members alike.
    pub raw: f64,
    /// Those with a morning like the measured one weigh more.
    pub weighted: f64,
    /// Between the two.
    pub half: f64,
    /// So many equal members would weigh as much.
    pub effective: f64,
}

impl Afternoon {
    /// `measured` are the highest gusts of the first hours of the outing, one for each of
    /// them. Nothing when one is absent: the highest of the rest may be too low.
    pub fn of(outing: &Outing, measured: &[Option<f64>], limit: f64) -> Option<Self> {
        let measured: Vec<f64> = measured.iter().copied().collect::<Option<_>>()?;
        let is_sound = |value: &f64| value.is_finite() && *value >= 0.0;
        if !measured.len().is_multiple_of(BLOCK_H) || !measured.iter().all(is_sound) {
            return None;
        }
        let highest = |values: &[f64]| values.iter().copied().reduce(f64::max);
        let morning = highest(&measured)?;
        let blocks = measured.len() / BLOCK_H;

        let mut members = Vec::with_capacity(usize::from(MEMBERS));
        for gust in outing.gust.as_ref().ok()? {
            let half = gust.len() / 2;
            if blocks > half {
                return None;
            }
            let distance = (highest(gust.get(..blocks)?)? - morning) / SPREAD;
            let is_met = highest(gust.get(half..)?)? >= limit;
            members.push((-0.5 * distance * distance, is_met));
        }
        // All weights may be too small for a number, but the greatest one is 1 this way.
        let greatest = members.iter().map(|one| one.0).reduce(f64::max)?;
        let weights = || members.iter().map(|one| (one.0 - greatest).exp());
        let sum = exact_sum(weights());
        let of_met = weights().zip(&members).filter(|(_, one)| one.1);
        let count = members.iter().filter(|one| one.1).count();
        let raw = count as f64 / f64::from(MEMBERS);
        let weighted = exact_sum(of_met.map(|(weight, _)| weight)) / sum;
        Some(Self {
            raw,
            weighted,
            half: f64::midpoint(raw, weighted),
            effective: sum * sum / exact_sum(weights().map(|weight| weight * weight)),
        })
    }
}

/// Whether the measurements were there before the second half began. Later ones are good
/// for a diagnosis only.
pub fn is_in_time(ready_at: UtcInstant, second_half: UtcSecond) -> bool {
    ready_at < second_half.into()
}
