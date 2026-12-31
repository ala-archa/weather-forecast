use super::column::MAX_GAP_M;
use crate::domain::{Phase, SnowState};

/// Smaller amounts in mm are shown as a dry hour.
const DRY_BELOW_MM: f64 = 0.005;
/// Wet bulb temperatures in °C between which snow and rain are mixed.
const SNOW_UP_TO: f64 = 0.5;
const RAIN_FROM: f64 = 1.5;
/// Rain higher or snow lower than this from the snow line contradicts it.
const MAX_CONTRADICTION_M: f64 = 400.0;

/// Where the temperature falls to a threshold on the way up through a column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossing {
    state: SnowState,
    height: Option<f64>,
}

impl Crossing {
    pub fn state(self) -> SnowState {
        self.state
    }

    /// Present only in the state `Found`.
    pub fn height(self) -> Option<f64> {
        self.height
    }

    /// The snow line of an hour with this much water in mm.
    pub fn during(self, water: Option<f64>) -> Self {
        match is_dry(water) {
            None => Self::without_height(SnowState::Unknown),
            Some(true) => Self::without_height(SnowState::Dry),
            Some(false) => self,
        }
    }

    fn without_height(state: SnowState) -> Self {
        Self {
            state,
            height: None,
        }
    }

    /// Takes finite temperatures at strictly growing heights.
    pub(super) fn find(points: &[(f64, f64)], threshold: f64) -> Self {
        let warm = |point: &(f64, f64)| point.1 > threshold;
        let mut found = None;
        let mut has_gap = false;
        for (low, high) in points.iter().zip(points.iter().skip(1)) {
            match (warm(low), warm(high)) {
                // Warm air above cold air is seen whatever hides in the gaps.
                (false, true) => return Self::without_height(SnowState::Complex),
                (true, false) => {
                    let share = (threshold - low.1) / (high.1 - low.1);
                    found = Some(low.0 + share * (high.0 - low.0));
                }
                _ => {}
            }
            has_gap |= high.0 - low.0 > MAX_GAP_M;
        }
        // One point is not a profile, and a wide gap may hide another crossing.
        if points.len() < 2 || has_gap {
            return Self::without_height(SnowState::Unknown);
        }
        match found {
            Some(_) => Self {
                state: SnowState::Found,
                height: found,
            },
            None if points.iter().all(warm) => Self::without_height(SnowState::AboveProfile),
            None => Self::without_height(SnowState::BelowProfile),
        }
    }
}

/// `None` when the amount is not known.
fn is_dry(water: Option<f64>) -> Option<bool> {
    let water = water.filter(|water| water.is_finite() && *water >= 0.0)?;
    Some(water < DRY_BELOW_MM)
}

/// What falls at a height during an hour with this much water in mm.
///
/// Takes the wet bulb temperatures at the start and at the end of the hour.
pub fn phase(
    water: Option<f64>,
    wet_bulb: [Option<f64>; 2],
    height: f64,
    snowline: Crossing,
) -> Phase {
    match is_dry(water) {
        None => return Phase::Unknown,
        Some(true) => return Phase::Dry,
        Some(false) => {}
    }
    let [Some(start), Some(end)] = wet_bulb else {
        return Phase::Unknown;
    };
    let mean = f64::midpoint(start, end);
    if !mean.is_finite() || snowline.state == SnowState::Complex {
        return Phase::Unknown;
    }
    let above_line = snowline.height.map(|line| height - line);
    if mean <= SNOW_UP_TO {
        match above_line {
            Some(above) if above < -MAX_CONTRADICTION_M => Phase::Unknown,
            _ => Phase::Snow,
        }
    } else if mean >= RAIN_FROM {
        match above_line {
            Some(above) if above > MAX_CONTRADICTION_M => Phase::Unknown,
            _ => Phase::Rain,
        }
    } else {
        Phase::Mixed
    }
}
