//! The temperature of a neighbour station that stands for a whole hour.

use std::collections::BTreeSet;
use std::fmt;

use super::series::without_repeats;
use super::streams::{Quantity, Stream};
use crate::domain::{Gap, Quality, Reading, Suspicion, UtcHour, UtcInstant, UtcSecond};
use crate::ingest::checks::{LOOKBACK, check_jumps};
use crate::ingest::label::{LabelError, MAX_OFFSET, around, label_window};
use crate::store::{KnownSample, KnownSeries};

/// Changes together with the rules and the approved series.
const QC_VERSION: &str = "isoc-t1";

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
