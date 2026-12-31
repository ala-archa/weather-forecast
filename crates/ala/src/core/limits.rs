//! Comparisons of shares, so that rounding never decides. The limits of what is measured,
//! such as 15 m/s, have no such allowance.

const ROUNDING: f64 = 1e-12;

/// Whether all of them are finite and from 0 to 1. Nothing is decided about others.
pub(super) fn are_shares(values: &[f64]) -> bool {
    values.iter().all(|value| (0.0..=1.0).contains(value))
}

/// Equal values count.
pub(super) fn reaches(value: f64, limit: f64) -> bool {
    value >= limit - ROUNDING
}

/// Equal values do not count.
pub(super) fn exceeds(value: f64, limit: f64) -> bool {
    value > limit + ROUNDING
}

/// Whether a share is a signal. The limit itself is one.
pub fn is_signal(share: f64, cut: f64) -> Option<bool> {
    are_shares(&[share, cut]).then(|| reaches(share, cut))
}

/// Sum that does not depend on how many small terms follow the large ones.
pub(super) fn exact_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let (mut total, mut correction) = (0.0, 0.0);
    for value in values {
        let term = value - correction;
        let next = total + term;
        correction = (next - total) - term;
        total = next;
    }
    total
}
