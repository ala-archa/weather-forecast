//! What the hut has measured in the hour before a cutoff.

use std::collections::BTreeMap;
use std::time::Duration;

use super::checks::{LOOKBACK, check_temperature};
use super::label::{HUT, HUT_TEMPERATURE, LabelError, judge_one};
use crate::core::{SLICES, median};
use crate::domain::{Reading, TimeError, UtcHour, UtcInstant};
use crate::store::Received;

const HOUR_S: i64 = 3600;
const SLICE_S: i64 = HOUR_S / SLICES as i64;
const MAX_AGE: Duration = Duration::from_secs(900);

/// Measurements of ten minutes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Slice {
    /// Median in °C.
    pub temperature: f64,
    /// Median of the times.
    pub time: UtcInstant,
    pub first_at: UtcInstant,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct LastHour {
    /// In the order of time, those without a usable measurement are absent.
    pub slices: [Option<Slice>; SLICES],
    /// The last usable measurement.
    pub last_at: Option<UtcInstant>,
}

impl LastHour {
    /// Whether the measurements go on until almost the cutoff.
    pub fn is_fresh(&self, cutoff: UtcHour) -> bool {
        let limit = i128::try_from(MAX_AGE.as_nanos()).unwrap_or(i128::MAX);
        let cutoff = UtcInstant::from(cutoff.start());
        self.last_at
            .is_some_and(|last| cutoff.nanos_since(last) <= limit)
    }
}

/// Time of the measurements that `last_hour` needs.
pub fn last_hour_window(cutoff: UtcHour) -> Result<(UtcInstant, UtcInstant), TimeError> {
    let cutoff = UtcInstant::from(cutoff.start());
    let lookback = i64::try_from(LOOKBACK.as_secs()).map_err(|_| TimeError::OutOfRange)?;
    Ok((cutoff.shifted(-HOUR_S - lookback)?, cutoff))
}

/// Usable measurements of the last hour out of what was known at the cutoff. The quality
/// is that of the cutoff too: a later neighbour may still make some of them suspect.
pub fn last_hour(cutoff: UtcHour, known: &[Received]) -> Result<LastHour, LabelError> {
    let closes = UtcInstant::from(cutoff.start());
    let is_late = |one: &Received| one.ready_at > closes || one.sample.observed_at > closes;
    if known.iter().any(is_late) {
        return Err(LabelError::AfterCutoff);
    }
    let samples = known.iter().filter(|one| {
        one.sample.source.to_string() == HUT && one.sample.key.to_string() == HUT_TEMPERATURE
    });
    let (mut reliable, mut usable) = (Vec::new(), BTreeMap::new());
    for one in samples {
        let time = one.sample.observed_at;
        match judge_one(one) {
            Reading::Valid(value) => {
                reliable.push((time, value));
                usable.insert(time, value);
            }
            Reading::Suspect(value) => reliable.push((time, value)),
            Reading::Missing(_) => {}
        }
    }
    let suspect = check_temperature(&reliable);
    usable.retain(|time, _| !suspect.contains_key(time));
    let mut found = LastHour::default();
    let opens = closes.shifted(-HOUR_S)?;
    for (slice, number) in found.slices.iter_mut().zip(0..) {
        let from = opens.shifted(number * SLICE_S)?;
        let until = from.shifted(SLICE_S)?;
        // The end belongs to the slice, the start to the one before.
        let inside = usable
            .iter()
            .filter(|(time, _)| **time > from && **time <= until);
        let (times, mut values): (Vec<_>, Vec<f64>) = inside.unzip();
        *slice = middle(&times)?
            .zip(median(&mut values))
            .zip(times.first())
            .map(|((time, temperature), first)| Slice {
                temperature,
                time,
                first_at: **first,
            });
        found.last_at = times.last().map(|last| **last).or(found.last_at);
    }
    Ok(found)
}

fn middle(times: &[&UtcInstant]) -> Result<Option<UtcInstant>, TimeError> {
    let Some(last) = times.len().checked_sub(1) else {
        return Ok(None);
    };
    let (Some(low), Some(high)) = (times.get(last / 2), times.get(times.len() / 2)) else {
        return Ok(None);
    };
    let half = high.nanos_since(**low) / 2;
    let half = u64::try_from(half).map_err(|_| TimeError::OutOfRange)?;
    low.checked_add(Duration::from_nanos(half)).map(Some)
}
