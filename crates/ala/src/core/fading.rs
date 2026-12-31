//! A short correction by the errors of the last hour, it fades within half a day.

/// Slices of the last hour that the short correction is made of, and how many it needs.
pub const SLICES: usize = 6;
const LEAST_SLICES: usize = 4;
/// In °C, in both directions.
const SHORT_LIMIT: f64 = 3.0;
/// Hours in which the short correction becomes e times weaker.
const SHORT_FADING_H: f64 = 3.0;
/// The first hour without it.
const SHORT_REACH_H: u32 = 12;

/// Difference of the forecast and the measurement in the last hour, by the median of its
/// slices. The result is to be added to the forecast. Absent with too few slices.
pub fn short_error(measured_minus_forecast: [Option<f64>; SLICES]) -> Option<f64> {
    let mut known: Vec<f64> = measured_minus_forecast.into_iter().flatten().collect();
    if known.len() < LEAST_SLICES || known.iter().any(|one| !one.is_finite()) {
        return None;
    }
    median(&mut known).map(|error| error.clamp(-SHORT_LIMIT, SHORT_LIMIT))
}

/// What is left of the short correction so many hours after the cutoff.
pub fn faded(error: f64, lead_h: u32) -> Option<f64> {
    (lead_h < SHORT_REACH_H).then(|| error * (-f64::from(lead_h) / SHORT_FADING_H).exp())
}

/// The mean of the two in the middle for an even number of values.
pub fn median(values: &mut [f64]) -> Option<f64> {
    values.sort_unstable_by(f64::total_cmp);
    let last = values.len().checked_sub(1)?;
    let (low, high) = (values.get(last / 2)?, values.get(values.len() / 2)?);
    Some(low.midpoint(*high))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t13_short_correction_fades_and_ends() {
        let error = |values: [f64; 6]| short_error(values.map(Some));
        assert_eq!(error([1.0, 2.0, 3.0, 1.5, -9.0, 9.0]), Some(1.75));
        assert_eq!(error([-3.5; 6]), Some(-3.0));
        assert_eq!(error([8.0; 6]), Some(3.0));
        let some = |count: usize| std::array::from_fn(|one| (one < count).then_some(-2.0));
        assert_eq!(short_error(some(4)), Some(-2.0));
        assert_eq!(short_error(some(3)), None);
        assert_eq!(error([f64::NAN, 1.0, 1.0, 1.0, 1.0, 1.0]), None);

        assert_eq!(faded(2.0, 0), Some(2.0));
        let near = |lead, expected: f64| (faded(2.0, lead).unwrap() - expected).abs() < 1e-6;
        assert!(near(3, 0.735_759) && near(11, 0.051_123));
        assert_eq!(faded(2.0, 12), None);
    }
}
