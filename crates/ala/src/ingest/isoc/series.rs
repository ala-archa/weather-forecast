//! What has to be done with a series before anybody counts or compares its samples.

use std::collections::BTreeSet;

use crate::domain::UtcHour;
use crate::store::KnownSample;

/// The network delivers most messages twice, a moment apart.
pub(super) const REPEAT_WITHIN_NS: i128 = 1_000_000_000;

/// Leaves out the samples that repeat the value of the last left one within a second.
/// Takes one series in the order of time.
pub fn without_repeats(samples: &[KnownSample]) -> Vec<&KnownSample> {
    let mut left: Vec<&KnownSample> = Vec::with_capacity(samples.len());
    for one in samples {
        let is_repeat = left.last().is_some_and(|last| {
            let elapsed = one.sample.observed_at.nanos_since(last.sample.observed_at);
            one.sample.value.is_some()
                && one.sample.value == last.sample.value
                && elapsed <= REPEAT_WITHIN_NS
        });
        if !is_repeat {
            left.push(one);
        }
    }
    left
}

/// How much of a time a series really covers. Samples without a value do not count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Density {
    /// As they came.
    pub samples: usize,
    pub without_repeats: usize,
    /// Hours of the clock with at least one sample.
    pub hours: usize,
    /// The longest time between two samples, absent for a single one.
    pub longest_pause_ns: Option<i128>,
}

/// Takes one series in the order of time.
pub fn density(samples: &[KnownSample]) -> Density {
    let measured: Vec<_> = samples
        .iter()
        .filter(|one| one.sample.value.is_some())
        .cloned()
        .collect();
    let left = without_repeats(&measured);
    let times = || left.iter().map(|one| one.sample.observed_at);
    let hours: BTreeSet<_> = times().map(|time| UtcHour::floor(time.second())).collect();
    Density {
        samples: measured.len(),
        without_repeats: left.len(),
        hours: hours.len(),
        longest_pause_ns: times()
            .zip(times().skip(1))
            .map(|(before, after)| after.nanos_since(before))
            .max(),
    }
}
