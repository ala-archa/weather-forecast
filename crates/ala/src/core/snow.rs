use super::column::MAX_GAP_M;
use crate::domain::{Phase, SnowState};

/// Smaller amounts in mm are shown as a dry hour.
const DRY_BELOW_MM: f64 = 0.005;
/// Wet bulb temperatures in °C between which snow and rain are mixed.
const SNOW_UP_TO: f64 = 0.5;
const RAIN_FROM: f64 = 1.5;
/// Rain higher or snow lower than this from the snow line contradicts it.
const MAX_CONTRADICTION_M: f64 = 400.0;
/// Sums of weights are not exact.
const ROUNDING: f64 = 1e-9;

/// Whether enough of the weight is left to stand for the whole.
pub(super) fn is_half(weight: f64, whole: f64) -> bool {
    weight >= whole * (0.5 - ROUNDING)
}

/// Where the temperature falls to a threshold on the way up through a column.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Crossing {
    state: SnowState,
    height: Option<f64>,
}

impl Crossing {
    pub(super) const UNKNOWN: Self = Self {
        state: SnowState::Unknown,
        height: None,
    };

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
            None => Self::UNKNOWN,
            Some(true) => Self::without_height(SnowState::Dry),
            Some(false) => self,
        }
    }

    /// Joins the columns around a place, each with its weight. Those that know nothing
    /// are left out, but at least half of the whole weight has to stay.
    pub(super) fn joined(columns: &mut [(Self, f64)], whole: f64) -> Self {
        // Unknown ones go to the end.
        columns.sort_by(|(one, _), (other, _)| {
            let key = |line: &Self| (line.state == SnowState::Unknown, line.height);
            let ((is_unknown, height), (is_other, with)) = (key(one), key(other));
            is_unknown
                .cmp(&is_other)
                .then(height.unwrap_or(0.0).total_cmp(&with.unwrap_or(0.0)))
        });
        let known = columns
            .iter()
            .take_while(|(line, _)| line.state != SnowState::Unknown);
        let weight: f64 = known.clone().map(|(_, weight)| weight).sum();
        let Some((first, _)) = columns.first() else {
            return Self::UNKNOWN;
        };
        if !is_half(weight, whole) {
            return Self::UNKNOWN;
        }
        if known.clone().any(|(line, _)| line.state != first.state) {
            return Self::without_height(SnowState::Complex);
        }
        if first.state != SnowState::Found {
            return Self::without_height(first.state);
        }
        // The median, between two heights when exactly a half of the weight is on each side.
        let above = |limit: f64| {
            let mut sum = 0.0;
            let mut heights = known.clone().filter_map(|(line, weight)| {
                sum += weight;
                (sum > limit).then_some(line.height)?
            });
            heights.next()
        };
        let half = weight / 2.0;
        let median = above(half - ROUNDING * weight).zip(above(half + ROUNDING * weight));
        Self {
            state: SnowState::Found,
            height: median.map(|(low, high)| f64::midpoint(low, high)),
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
            return Self::UNKNOWN;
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

#[cfg(test)]
mod tests {
    use super::*;

    fn found(height: f64) -> Crossing {
        Crossing {
            state: SnowState::Found,
            height: Some(height),
        }
    }

    fn joined(columns: &[(Crossing, f64)]) -> (SnowState, Option<f64>) {
        let line = Crossing::joined(&mut columns.to_vec(), 2.0);
        (line.state(), line.height())
    }

    #[test]
    fn joined_line_is_the_weighted_median() {
        let line = |height| (SnowState::Found, Some(height));
        let median = [
            (found(3000.0), 0.3),
            (found(3400.0), 0.9),
            (found(3100.0), 0.8),
        ];
        assert_eq!(joined(&median), line(3100.0));
        // One family below, one above: the median lies between them, also with weights that
        // are not exact.
        let even = [
            (found(3000.0), 0.1),
            (found(3100.0), 0.2),
            (found(3200.0), 0.7),
            (found(3500.0), 0.6),
            (found(3400.0), 0.4),
        ];
        assert_eq!(joined(&even), line(3300.0));
        assert_eq!(joined(&[(found(3000.0), 1.0)]), line(3000.0));
    }

    #[test]
    fn different_states_have_no_common_line() {
        let state = Crossing::without_height;
        let unknown = (Crossing::UNKNOWN, 1.0);
        let below = (state(SnowState::BelowProfile), 1.0);
        assert_eq!(joined(&[below, below]), (SnowState::BelowProfile, None));
        assert_eq!(joined(&[unknown, below]), (SnowState::BelowProfile, None));
        assert_eq!(
            joined(&[(found(3000.0), 1.0), below]),
            (SnowState::Complex, None)
        );
        let complex = (state(SnowState::Complex), 1.0);
        assert_eq!(joined(&[complex, unknown]), (SnowState::Complex, None));
        // Less than half of the weight says nothing.
        let few = [(found(3000.0), 0.99), unknown];
        assert_eq!(joined(&few), (SnowState::Unknown, None));
        assert_eq!(joined(&[]), (SnowState::Unknown, None));
    }
}
