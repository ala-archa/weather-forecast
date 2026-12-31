//! The temperature of a neighbour station that stands for a whole hour.

use std::collections::BTreeSet;
use std::fmt;
use std::time::Duration;

use super::series::without_repeats;
use super::streams::{Quantity, Stream};
use crate::domain::{Gap, Quality, Reading, Suspicion, TimeError, UtcHour, UtcInstant, UtcSecond};
use crate::ingest::checks::{LOOKBACK, check_jumps};
use crate::ingest::label::{LabelError, MAX_OFFSET, around, label_window};
use crate::store::{KnownSample, KnownSeries};

/// Changes together with the rules and the approved series.
const QC_VERSION: &str = "isoc-t1";

/// Between two measurements that a line may be drawn through.
const LONGEST_STEP: Duration = Duration::from_secs(35 * 60);

/// Why an hour has no label at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoLabel {
    /// No approved series belongs to the hour.
    NoStream,
    /// Several approved series do, and nobody has decided between them.
    AmbiguousStream,
    /// The approved one was silent, whatever the others say.
    NoSample,
}

impl fmt::Display for NoLabel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NoStream => "no_stream",
            Self::AmbiguousStream => "ambiguous_stream",
            Self::NoSample => "no_sample",
        })
    }
}

/// The measurement nearest to an hour, as it was known at a cutoff.
#[derive(Debug, Clone, PartialEq)]
pub struct StationLabel {
    pub hour: UtcHour,
    /// The only series that the label was made of. Labels of different ones are not one
    /// series.
    pub stream: Stream,
    /// When the network has received the message.
    pub observed_at: UtcInstant,
    pub is_rounded: bool,
    /// In degrees Celsius. Only a usable one may be compared with a forecast.
    pub temperature: Reading<f64>,
    pub qc_version: &'static str,
    pub reasons: BTreeSet<Suspicion>,
    /// When everything that the quality depends on was available.
    pub ready_at: UtcInstant,
}

impl StationLabel {
    /// Negative if the measurement was made before the hour.
    pub fn offset_ns(&self) -> i128 {
        self.observed_at.nanos_since(self.hour.start().into())
    }
}

/// Chooses first the series of a station, then the measurement for the hour, and checks
/// the quality last: nothing bad is replaced by the next best.
///
/// Takes what was known at the cutoff within `label_window`.
pub fn station_label(
    hour: UtcHour,
    cutoff: UtcHour,
    station: &str,
    known: &KnownSeries,
    streams: &[Stream],
) -> Result<Result<StationLabel, NoLabel>, LabelError> {
    let (opens, closes) = around(hour.start().into(), MAX_OFFSET)?;
    let cutoff = cutoff.start().into();
    if closes > cutoff {
        return Err(LabelError::WindowOpen(hour));
    }
    if known.values().flatten().any(|one| one.ready_at > cutoff) {
        return Err(LabelError::AfterCutoff);
    }
    // The end of the window belongs to it.
    let window = (opens.second(), closes.second().checked_add(1)?);
    let stream = match approved(streams, station, Quantity::Temperature, window) {
        Ok(stream) => stream,
        Err(reason) => return Ok(Err(reason)),
    };
    // Always the same samples, whatever else the caller has asked for.
    let (from, to) = label_window(hour)?;
    let samples: Vec<KnownSample> = known
        .iter()
        .filter(|(series, _)| stream.is(series))
        .flat_map(|(_, samples)| samples)
        .filter(|one| {
            let time = one.sample.observed_at;
            (from..=to).contains(&time) && stream.period.contains(time.second())
        })
        .cloned()
        .collect();
    let nearest = without_repeats(&samples)
        .into_iter()
        .filter(|one| (opens..=closes).contains(&one.sample.observed_at))
        .min_by_key(|one| {
            let time = one.sample.observed_at;
            (time.nanos_since(hour.start().into()).abs(), time)
        });
    let Some(nearest) = nearest else {
        return Ok(Err(NoLabel::NoSample));
    };
    Ok(Ok(judge(hour, *stream, nearest, &samples, closes)?))
}

/// Temperature of an hour on the line between the measurements around it. It only shows
/// how much a result depends on the matching and never stands for the label.
#[derive(Debug, Clone, PartialEq)]
pub struct Between {
    pub value: f64,
    pub before_at: UtcInstant,
    pub after_at: UtcInstant,
    pub stream: Stream,
    pub ready_at: UtcInstant,
}

/// Time of the measurements that `between` needs.
pub fn between_window(hour: UtcHour) -> Result<(UtcInstant, UtcInstant), TimeError> {
    around(hour.start().into(), LONGEST_STEP.saturating_add(LOOKBACK))
}

/// Takes the nearest measurement strictly before the hour and the nearest one strictly
/// after it, both of the same series and both sound. Nothing bad is replaced by the next
/// one. Needs what was known at the cutoff within `between_window`.
pub fn between(
    hour: UtcHour,
    cutoff: UtcHour,
    station: &str,
    known: &KnownSeries,
    streams: &[Stream],
) -> Result<Option<Between>, LabelError> {
    let time = UtcInstant::from(hour.start());
    let (from, closes) = around(time, LONGEST_STEP)?;
    let cutoff = cutoff.start().into();
    if closes > cutoff {
        return Err(LabelError::WindowOpen(hour));
    }
    if known.values().flatten().any(|one| one.ready_at > cutoff) {
        return Err(LabelError::AfterCutoff);
    }
    let (opens, ends) = around(time, MAX_OFFSET)?;
    let window = (opens.second(), ends.second().checked_add(1)?);
    let Ok(stream) = approved(streams, station, Quantity::Temperature, window) else {
        return Ok(None);
    };
    let samples: Vec<KnownSample> = known
        .iter()
        .filter(|(series, _)| stream.is(series))
        .flat_map(|(_, samples)| samples)
        .filter(|one| stream.period.contains(one.sample.observed_at.second()))
        .cloned()
        .collect();
    let single = without_repeats(&samples);
    let at = |one: &&&KnownSample| one.sample.observed_at;
    let before = single.iter().filter(|one| at(one) < time).max_by_key(at);
    let after = single.iter().filter(|one| at(one) > time).min_by_key(at);
    let (Some(before), Some(after)) = (before, after) else {
        return Ok(None);
    };
    let (before_at, after_at) = (before.sample.observed_at, after.sample.observed_at);
    let step = after_at.nanos_since(before_at);
    if before_at < from || step > i128::try_from(LONGEST_STEP.as_nanos()).unwrap_or(0) {
        return Ok(None);
    }
    let before = judge(hour, *stream, before, &samples, closes)?;
    let after = judge(hour, *stream, after, &samples, closes)?;
    let (Reading::Valid(was), Reading::Valid(is)) = (before.temperature, after.temperature) else {
        return Ok(None);
    };
    Ok(Some(Between {
        value: was + (is - was) * (time.nanos_since(before_at) as f64 / step as f64),
        before_at,
        after_at,
        stream: *stream,
        ready_at: before.ready_at.max(after.ready_at),
    }))
}

/// The only series of a quantity that a station has within a window.
pub(super) fn approved<'a>(
    streams: &'a [Stream],
    station: &str,
    quantity: Quantity,
    window: (UtcSecond, UtcSecond),
) -> Result<&'a Stream, NoLabel> {
    let mut fitting = streams.iter().filter(|stream| {
        stream.site.name == station && stream.quantity == quantity && stream.period.touches(window)
    });
    match (fitting.next(), fitting.next()) {
        (Some(stream), None) => Ok(stream),
        (None, _) => Err(NoLabel::NoStream),
        (Some(_), Some(_)) => Err(NoLabel::AmbiguousStream),
    }
}

fn judge(
    hour: UtcHour,
    stream: Stream,
    nearest: &KnownSample,
    samples: &[KnownSample],
    closes: UtcInstant,
) -> Result<StationLabel, LabelError> {
    let observed_at = nearest.sample.observed_at;
    let (from, to) = around(observed_at, LOOKBACK)?;
    let judging = samples
        .iter()
        .filter(|one| (from..=to).contains(&one.sample.observed_at));
    // A neighbour that is gone or was corrected counts too.
    let ready_at = judging
        .clone()
        .map(|one| one.ready_at)
        .fold(closes, Ord::max);
    let reliable: Vec<_> = judging
        .filter_map(|one| {
            let value = *read(one).usable()?;
            Some((one.sample.observed_at, value))
        })
        .collect();
    let mut temperature = read(nearest);
    let mut reasons = BTreeSet::new();
    if let Reading::Valid(value) = temperature {
        reasons = check_jumps(&reliable)
            .remove(&observed_at)
            .unwrap_or_default();
        if !reasons.is_empty() {
            temperature = Reading::Suspect(value);
        }
    }
    Ok(StationLabel {
        hour,
        stream,
        observed_at,
        is_rounded: nearest.sample.is_rounded,
        temperature,
        qc_version: QC_VERSION,
        reasons,
        ready_at,
    })
}

fn read(one: &KnownSample) -> Reading<f64> {
    match one.sample.qc {
        Quality::Invalid => Reading::Missing(Gap::Invalid),
        _ => Quantity::Temperature.read(one.sample.value),
    }
}
