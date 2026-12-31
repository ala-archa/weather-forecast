//! Checks of a series that need more than one sample.
//!
//! They judge only the samples given to them. A later sample may add a reason to an
//! earlier one, so whoever keeps the results also keeps when each of them was found.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use crate::domain::{Suspicion, UtcInstant};

const COLLISION_WITHIN: Duration = Duration::from_secs(1);
const JUMP_ABOVE_C: f64 = 10.0;
/// Differences of decimal numbers are not exact.
const ROUNDING_C: f64 = 1e-6;
const JUMP_WITHIN: Duration = Duration::from_secs(3600);
const SHARP_JUMP_WITHIN: Duration = Duration::from_secs(900);
const STUCK_AFTER: Duration = Duration::from_secs(3600);
/// A longer pause ends a row of equal values.
const STUCK_MAX_PAUSE: Duration = Duration::from_secs(150);

/// Samples from so long before a window are enough to judge those in the window.
pub const LOOKBACK: Duration = STUCK_AFTER.saturating_add(STUCK_MAX_PAUSE);

/// Reasons by the time of the sample.
pub type Suspicions = BTreeMap<UtcInstant, BTreeSet<Suspicion>>;

/// Checks the air temperature of the hut in degrees Celsius. Takes only possible values
/// with reliable times, in any order. Repeated samples do no harm.
pub fn check_temperature(samples: &[(UtcInstant, f64)]) -> Suspicions {
    let samples = in_order(samples);
    let mut found = stuck_in(&samples);
    mark_neighbours(&samples, &mut found, |elapsed, change| {
        let is_collision = elapsed < nanos(COLLISION_WITHIN);
        let collision = is_collision.then_some(Suspicion::Collision);
        jumps(elapsed, change).into_iter().chain(collision)
    });
    found
}

/// Finds only the jumps of an air temperature in degrees Celsius. For stations whose
/// rhythm the other rules were not made for.
pub fn check_jumps(samples: &[(UtcInstant, f64)]) -> Suspicions {
    let mut found = Suspicions::new();
    mark_neighbours(&in_order(samples), &mut found, jumps);
    found
}

/// Finds only the values that do not change.
pub fn check_stuck(samples: &[(UtcInstant, f64)]) -> Suspicions {
    stuck_in(&in_order(samples))
}

/// Marks both samples of every pair that has a reason.
fn mark_neighbours<R: IntoIterator<Item = Suspicion>>(
    samples: &[(UtcInstant, f64)],
    found: &mut Suspicions,
    reasons: impl Fn(i128, f64) -> R,
) {
    for (&(before, was), &(after, is)) in samples.iter().zip(samples.iter().skip(1)) {
        for reason in reasons(after.nanos_since(before), is - was) {
            for time in [before, after] {
                found.entry(time).or_default().insert(reason);
            }
        }
    }
}

fn jumps(elapsed: i128, change: f64) -> Vec<Suspicion> {
    let is_jump = change.abs() > JUMP_ABOVE_C + ROUNDING_C;
    [
        (Suspicion::Jump, JUMP_WITHIN),
        (Suspicion::SharpJump, SHARP_JUMP_WITHIN),
    ]
    .into_iter()
    .filter(|(_, within)| is_jump && elapsed <= nanos(*within))
    .map(|(reason, _)| reason)
    .collect()
}

fn in_order(samples: &[(UtcInstant, f64)]) -> Vec<(UtcInstant, f64)> {
    let mut samples = samples.to_vec();
    samples.sort_by(|(time, value), (other_time, other)| {
        time.cmp(other_time).then(value.total_cmp(other))
    });
    samples.dedup();
    samples
}

fn stuck_in(samples: &[(UtcInstant, f64)]) -> Suspicions {
    samples
        .chunk_by(|(before, was), (after, is)| {
            was == is && after.nanos_since(*before) <= nanos(STUCK_MAX_PAUSE)
        })
        .filter(|row| match row {
            [(first, _), .., (last, _)] => last.nanos_since(*first) >= nanos(STUCK_AFTER),
            _ => false,
        })
        .flatten()
        .map(|(time, _)| (*time, BTreeSet::from([Suspicion::Stuck])))
        .collect()
}

fn nanos(duration: Duration) -> i128 {
    i128::try_from(duration.as_nanos()).unwrap_or(i128::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> UtcInstant {
        format!("2026-12-29T{text}Z").parse().unwrap()
    }

    fn after(seconds: i64) -> UtcInstant {
        UtcInstant::from_unix(at("00:00:00").second().unix() + seconds, 0).unwrap()
    }

    fn reasons(found: &Suspicions, time: UtcInstant) -> Vec<Suspicion> {
        found.get(&time).into_iter().flatten().copied().collect()
    }

    #[test]
    fn collision_marks_both_samples() {
        use Suspicion::{Collision, Jump, SharpJump};
        let pair = [(at("22:07:57.762"), -2.44), (at("22:07:57.761"), -15.0)];
        let found = check_temperature(&pair);
        for (time, _) in pair {
            assert_eq!(reasons(&found, time), [Collision, Jump, SharpJump]);
        }
        // A collision needs no jump, different values of one time are one as well.
        let close = [
            (at("22:07:57"), 1.0),
            (at("22:07:57"), 1.1),
            (at("22:07:57.999"), 1.1),
        ];
        let found = check_temperature(&close);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .values()
                .all(|one| *one == BTreeSet::from([Collision]))
        );
        // A full second apart, a repeat and a usual sample at the same phase are good.
        let one = (at("22:07:57.761"), -15.0);
        assert!(check_temperature(&[one, one, (at("22:07:58.761"), -15.0)]).is_empty());
        assert!(check_temperature(&[one]).is_empty());
    }

    #[test]
    fn jump_depends_on_the_difference_and_the_time() {
        use Suspicion::{Jump, SharpJump};
        let check = |seconds, from: f64, to: f64| {
            let found = check_temperature(&[(after(0), from), (after(seconds), to)]);
            assert_eq!(reasons(&found, after(0)), reasons(&found, after(seconds)));
            reasons(&found, after(0))
        };
        assert_eq!(check(900, -5.0, 5.1), [Jump, SharpJump]);
        assert_eq!(check(901, 5.1, -5.0), [Jump]);
        assert_eq!(check(3600, -5.0, 5.1), [Jump]);
        assert!(check(3601, -5.0, 5.1).is_empty());
        assert!(check(60, -5.0, 5.0).is_empty());
        // 20.1 - 10.1 is a little more than ten.
        assert!(check(60, 10.1, 20.1).is_empty());
        // Only neighbours are compared.
        let slow = [(after(0), 0.0), (after(1200), 6.0), (after(2400), 12.0)];
        assert!(check_temperature(&slow).is_empty());
    }

    #[test]
    fn plateau_is_found_when_it_lasts_an_hour() {
        let row: Vec<_> = (0..=24).map(|n| (after(n * 150), -7.2)).collect();
        assert!(check_temperature(&row[..24]).is_empty());
        let found = check_temperature(&row);
        assert_eq!(found, check_stuck(&row));
        assert_eq!(found.len(), 25);
        assert!(
            found
                .values()
                .all(|one| *one == BTreeSet::from([Suspicion::Stuck]))
        );
        // A pause of more than 150 s or another value begins a new row.
        let mut paused = row.clone();
        paused[12].0 = after(12 * 150 + 1);
        let mut changed = row.clone();
        changed[12].1 = -7.3;
        for row in [paused, changed] {
            assert!(check_temperature(&row).is_empty());
        }
    }
}
