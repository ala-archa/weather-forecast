//! The measured temperature of the hut that stands for a whole hour.

use std::collections::BTreeSet;
use std::time::Duration;

use thiserror::Error;

use super::checks::{LOOKBACK, check_temperature};
use crate::domain::{Gap, Quality, Reading, Suspicion, TimeError, UtcHour, UtcInstant};
use crate::store::Received;
use crate::wire::Name;

/// Source of all measurements made at the hut.
pub const HUT: &str = "hut";
pub const HUT_TEMPERATURE: &str = "bsbmp_temp_celsius";
pub const HUT_TEMPERATURE_UNIT: &str = "degC";
/// The lowest and the highest possible value.
pub const HUT_TEMPERATURE_LIMITS: (f64, f64) = (-70.0, 55.0);
/// Changes together with the rules, so that labels of different rules are not mixed.
pub const QC_VERSION: &str = "hut-t1";

pub(super) const MAX_OFFSET: Duration = Duration::from_secs(900);
const STRICT_OFFSET: Duration = Duration::from_secs(60);
/// Beside a gap the sensor may still be warming up or already failing.
const STRICT_EDGE: Duration = Duration::from_secs(600);
const STRICT_GAP: Duration = Duration::from_secs(1800);

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LabelError {
    #[error("measurements for {0} may still be made after the cutoff")]
    WindowOpen(UtcHour),
    #[error("a measurement was not available at the cutoff yet")]
    AfterCutoff,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// The measurement nearest to an hour, as it was known at a cutoff.
#[derive(Debug, Clone, PartialEq)]
pub struct Label {
    pub hour: UtcHour,
    /// The journal and the number of the event with the measurement.
    pub epoch: Name,
    pub id: u64,
    pub observed_at: UtcInstant,
    /// In degrees Celsius. Only a usable one may be compared with a forecast.
    pub temperature: Reading<f64>,
    pub qc_version: &'static str,
    /// Found here. Empty if the hut suspects the value itself, its reasons are not sent.
    pub reasons: BTreeSet<Suspicion>,
    /// When everything that the quality depends on was available.
    pub ready_at: UtcInstant,
}

impl Label {
    /// Negative if the measurement was made before the hour.
    pub fn offset_ns(&self) -> i128 {
        self.observed_at.nanos_since(self.hour.start().into())
    }
}

/// Time of the measurements that `hourly_label` needs.
pub fn label_window(hour: UtcHour) -> Result<(UtcInstant, UtcInstant), TimeError> {
    around(hour.start().into(), MAX_OFFSET.saturating_add(LOOKBACK))
}

/// Chooses the measurement for an hour out of what was known at the cutoff, that is the
/// last revisions. There is none if nothing was measured near the hour.
///
/// The quality is checked after the choice: a bad measurement is not replaced by the
/// next one.
pub fn hourly_label(
    hour: UtcHour,
    cutoff: UtcHour,
    known: &[Received],
) -> Result<Option<Label>, LabelError> {
    let (opens, closes) = around(hour.start().into(), MAX_OFFSET)?;
    let cutoff = cutoff.start().into();
    if closes > cutoff {
        return Err(LabelError::WindowOpen(hour));
    }
    if known.iter().any(|one| one.ready_at > cutoff) {
        return Err(LabelError::AfterCutoff);
    }
    let samples = known.iter().filter(|one| {
        one.sample.source.to_string() == HUT && one.sample.key.to_string() == HUT_TEMPERATURE
    });
    let nearest = samples
        .clone()
        .filter(|one| (opens..=closes).contains(&one.sample.observed_at))
        .min_by_key(|one| {
            let time = one.sample.observed_at;
            let distance = time.nanos_since(hour.start().into()).abs();
            (distance, time, &one.epoch, one.sample.id)
        });
    let Some(nearest) = nearest else {
        return Ok(None);
    };
    let observed_at = nearest.sample.observed_at;
    // Always the same neighbours, whatever else the caller has asked for.
    let (from, to) = around(observed_at, LOOKBACK)?;
    let judging = samples.filter(|one| (from..=to).contains(&one.sample.observed_at));
    // A neighbour that became bad may have cleared the measurement, so all of them count.
    let ready_at = judging
        .clone()
        .map(|one| one.ready_at)
        .fold(closes, Ord::max);
    let reliable: Vec<_> = judging
        .filter_map(|one| match judge_one(one) {
            Reading::Valid(value) | Reading::Suspect(value) => {
                Some((one.sample.observed_at, value))
            }
            Reading::Missing(_) => None,
        })
        .collect();
    let mut temperature = judge_one(nearest);
    let mut reasons = BTreeSet::new();
    if let Reading::Valid(value) | Reading::Suspect(value) = temperature {
        reasons = check_temperature(&reliable)
            .remove(&observed_at)
            .unwrap_or_default();
        if !reasons.is_empty() {
            temperature = Reading::Suspect(value);
        }
    }
    Ok(Some(Label {
        hour,
        epoch: nearest.epoch.clone(),
        id: nearest.sample.id,
        observed_at,
        temperature,
        qc_version: QC_VERSION,
        reasons,
        ready_at,
    }))
}

/// Whether an hour also passes the narrow mask that tells how much the result depends on
/// the matching: a measurement within a minute of the hour, not in the first or the last
/// 10 minutes beside a gap of half an hour. Unknown while such a gap may still open.
///
/// Takes what `hourly_label` has taken and the time of the measurement that it has chosen.
pub fn is_strict(
    hour: UtcHour,
    observed_at: UtcInstant,
    cutoff: UtcHour,
    known: &[Received],
) -> Option<bool> {
    let nanos = |time: Duration| i128::try_from(time.as_nanos()).unwrap_or(i128::MAX);
    let (edge, gap) = (nanos(STRICT_EDGE), nanos(STRICT_GAP));
    let offset = observed_at.nanos_since(hour.start().into());
    if offset.abs() > nanos(STRICT_OFFSET) {
        return Some(false);
    }
    let measured = known.iter().filter(|one| {
        one.sample.source.to_string() == HUT
            && one.sample.key.to_string() == HUT_TEMPERATURE
            && !matches!(judge_one(one), Reading::Missing(_))
    });
    let times: BTreeSet<UtcInstant> = measured.map(|one| one.sample.observed_at).collect();
    let near = |one: &&UtcInstant| one.nanos_since(observed_at).abs() < edge;
    let mut is_known = true;
    for time in times.iter().filter(near) {
        let before = times.range(..time).next_back();
        if *time <= observed_at && before.is_none_or(|one| time.nanos_since(*one) >= gap) {
            return Some(false);
        }
        let after = times.range(time..).nth(1);
        if *time >= observed_at && after.is_none_or(|one| one.nanos_since(*time) >= gap) {
            if UtcInstant::from(cutoff.start()).nanos_since(*time) >= gap {
                return Some(false);
            }
            is_known = false;
        }
    }
    is_known.then_some(true)
}

/// Judges a measurement only by itself. An impossible value is worse than a wrong clock,
/// and that is worse than a suspicion.
pub(super) fn judge_one(one: &Received) -> Reading<f64> {
    let sample = &one.sample;
    let (low, high) = HUT_TEMPERATURE_LIMITS;
    let is_possible = |value: f64| {
        (low..=high).contains(&value) && sample.unit.to_string() == HUT_TEMPERATURE_UNIT
    };
    match (sample.value, sample.qc) {
        (_, Quality::Invalid) => Reading::Missing(Gap::Invalid),
        (Some(value), _) if !is_possible(value) => Reading::Missing(Gap::Invalid),
        (_, Quality::ClockUnknown) => Reading::Missing(Gap::ClockUnknown),
        (None, _) | (_, Quality::Missing) => Reading::Missing(Gap::Absent),
        (Some(value), Quality::Suspect) => Reading::Suspect(value),
        (Some(value), Quality::Ok) => Reading::Valid(value),
    }
}

pub(super) fn around(
    time: UtcInstant,
    distance: Duration,
) -> Result<(UtcInstant, UtcInstant), TimeError> {
    let seconds = i64::try_from(distance.as_secs()).map_err(|_| TimeError::OutOfRange)?;
    Ok((time.shifted(-seconds)?, time.shifted(seconds)?))
}
