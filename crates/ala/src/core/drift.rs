//! How far the ensemble has been from the thermometer of one place in the last three
//! weeks, and the outings with that taken into account.
//!
//! This is the correction of the experiment with whole outings. It has its own history
//! and does not touch the corrections of the hourly forecast.

use super::window::{Outing, Window};
use crate::domain::UtcSecond;

const DAY_S: i64 = 24 * 3600;
/// Dates before the run that are looked at. Gaps among them do not bring in older ones.
const HISTORY_DAYS: u32 = 21;
/// Dates that a median needs.
const LEAST_DATES: usize = 8;

/// Variants of the temperature. They are alternatives, one never follows another.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftWay {
    Raw,
    T21,
    Half21,
}

impl DriftWay {
    pub const ALL: [Self; 3] = [Self::Raw, Self::T21, Self::Half21];

    pub fn name(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::T21 => "t21",
            Self::Half21 => "half21",
        }
    }
}

/// One earlier forecast next to its measurement. All of them that are used together have
/// the same place, node and way of preparation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PastError {
    /// From the date of the run to that of the outing.
    pub days: u32,
    /// When it was measured, the forecast was for the same time.
    pub time: UtcSecond,
    /// The measurement minus the mean of all members, in °C.
    pub error: f64,
}

/// What the history tells about one moment of an outing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drift {
    pub time: UtcSecond,
    /// Of the errors, in °C. Nothing when the history is too short.
    pub median: Option<f64>,
    /// Dates with an error.
    pub dates: usize,
}

impl Drift {
    pub fn is_history_short(&self) -> bool {
        self.median.is_none()
    }

    /// What is added to every member at this moment, in °C.
    pub fn shift(&self, way: DriftWay) -> f64 {
        let median = self.median.unwrap_or(0.0);
        match way {
            DriftWay::Raw => 0.0,
            DriftWay::T21 => median,
            DriftWay::Half21 => median / 2.0,
        }
    }
}

/// Drifts at all moments of the outing so many days after the run. Errors of other hours
/// and leads do not take part, nor do those of the date of the run and later ones.
pub fn drifts(window: Window, days: u32, past: &[PastError]) -> Vec<Drift> {
    let at = |time: UtcSecond| {
        let ago = |one: &&PastError| time.unix() - one.time.unix();
        let dates = days + 1..=days + HISTORY_DAYS;
        let errors = dates.filter_map(|date| {
            let mut found = past
                .iter()
                .filter(|one| one.days == days && ago(one) == i64::from(date) * DAY_S);
            let first = found.next()?;
            // Nobody has decided between two versions of one date.
            (found.next().is_none() && first.error.is_finite()).then_some(first.error)
        });
        let errors: Vec<f64> = errors.collect();
        Drift {
            time,
            dates: errors.len(),
            median: median(errors),
        }
    };
    window.moments().into_iter().map(at).collect()
}

fn median(mut errors: Vec<f64>) -> Option<f64> {
    if errors.len() < LEAST_DATES {
        return None;
    }
    errors.sort_unstable_by(f64::total_cmp);
    let (low, high) = ((errors.len() - 1) / 2, errors.len() / 2);
    Some(f64::midpoint(*errors.get(low)?, *errors.get(high)?))
}

impl Outing {
    /// The same members with another temperature: carried by `lift` degrees to the height
    /// of the place and then shifted. Each member is changed at every moment before
    /// anything is decided about it. Nothing when the drifts are of another window.
    pub fn with_drift(&self, lift: f64, drifts: &[Drift], way: DriftWay) -> Option<Self> {
        let moments = self.window.moments();
        if !drifts.iter().map(|one| one.time).eq(moments) {
            return None;
        }
        let mut changed = self.clone();
        for member in changed.temperature.iter_mut().flatten() {
            for (value, drift) in member.iter_mut().zip(drifts) {
                *value += lift + drift.shift(way);
            }
        }
        Some(changed)
    }
}
