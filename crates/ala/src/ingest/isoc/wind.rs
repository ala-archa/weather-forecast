//! Hours of wind of a neighbour station: the strongest reported gust and whether enough
//! was reported to call it the strongest one.

use std::collections::BTreeMap;

use super::label::{NoLabel, approved};
use super::series::REPEAT_WITHIN_NS;
use super::streams::{Quantity, Stream};
use crate::domain::{TimeError, UtcHour, UtcInstant};
use crate::ingest::label::LabelError;
use crate::store::KnownSeries;

const NANOS_PER_SECOND: i128 = 1_000_000_000;
/// A full hour has so many messages, one is sent about every ten minutes.
const FULL: std::ops::RangeInclusive<usize> = 5..=7;
const STRICT: usize = 6;
const MIN_SPAN_NS: i128 = 2300 * NANOS_PER_SECOND;
const MIN_PAUSE_NS: i128 = 300 * NANOS_PER_SECOND;

/// What was reported within one hour, the end belongs to it and the start does not.
///
/// Over which time the instrument takes a gust and how high it stands is not known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindHour {
    pub end: UtcHour,
    /// The gusts of the only instrument that the hour was made of.
    pub stream: Stream,
    /// Messages in which gust, speed and direction agree.
    pub messages: usize,
    /// The strongest of the reported gusts in m/s. In an hour that is not full there may
    /// have been a stronger one.
    pub gust: Option<f64>,
    /// From the first message to the last one.
    pub span_ns: Option<i128>,
    pub shortest_pause_ns: Option<i128>,
    /// When everything that was reported here was available.
    pub ready_at: UtcInstant,
}

impl WindHour {
    pub fn is_full(&self) -> bool {
        FULL.contains(&self.messages)
            && self.span_ns >= Some(MIN_SPAN_NS)
            && self.shortest_pause_ns >= Some(MIN_PAUSE_NS)
    }

    /// For the strict comparison: a frozen anemometer reports zeros too.
    pub fn is_strict(&self) -> bool {
        self.is_full() && self.messages == STRICT && self.gust > Some(0.0)
    }
}

/// The strongest gust of hours that follow each other, absent if any of them is not full.
pub fn strongest_gust(hours: &[WindHour]) -> Option<f64> {
    let follow = hours.iter().zip(hours.iter().skip(1)).all(|(one, next)| {
        next.end.hours_since(one.end) == 1 && next.stream.is_same_instrument(&one.stream)
    });
    if !follow || !hours.iter().all(WindHour::is_full) {
        return None;
    }
    hours.iter().filter_map(|one| one.gust).reduce(f64::max)
}

/// Time of the measurements that `wind_hour` needs, with the first of two equal messages
/// that lie on both sides of the start.
pub fn wind_window(end: UtcHour) -> Result<(UtcInstant, UtcInstant), TimeError> {
    let end = UtcInstant::from(end.start());
    Ok((end.shifted(-3601)?, end))
}

/// Puts together the messages of the hour that ends at `end`, out of what was known at
/// the cutoff. Silence gives an hour without messages and never a calm one.
pub fn wind_hour(
    end: UtcHour,
    cutoff: UtcHour,
    station: &str,
    known: &KnownSeries,
    streams: &[Stream],
) -> Result<Result<WindHour, NoLabel>, LabelError> {
    if end > cutoff {
        return Err(LabelError::WindowOpen(end));
    }
    let cutoff = UtcInstant::from(cutoff.start());
    if known.values().flatten().any(|one| one.ready_at > cutoff) {
        return Err(LabelError::AfterCutoff);
    }
    let (from, to) = wind_window(end)?;
    let start = to.shifted(-3600)?;
    let hour = (start.second(), to.second().checked_add(1)?);
    let quantities = [Quantity::Gust, Quantity::WindSpeed, Quantity::WindFrom];
    let mut found = [None; 3];
    for (place, quantity) in found.iter_mut().zip(quantities) {
        match approved(streams, station, quantity, hour) {
            Ok(stream) => *place = Some(*stream),
            Err(reason) => return Ok(Err(reason)),
        }
    }
    let [Some(gust), Some(speed), Some(direction)] = found else {
        return Ok(Err(NoLabel::NoStream));
    };
    if !gust.is_same_instrument(&speed) || !gust.is_same_instrument(&direction) {
        return Ok(Err(NoLabel::AmbiguousStream));
    }

    let mut parts: BTreeMap<UtcInstant, [Option<f64>; 3]> = BTreeMap::new();
    let mut ready_at = to;
    for (number, stream) in [gust, speed, direction].iter().enumerate() {
        let same = known.iter().filter(|(series, _)| stream.is(series));
        for one in same.flat_map(|(_, samples)| samples) {
            let time = one.sample.observed_at;
            if !(from..=to).contains(&time) || !stream.period.contains(time.second()) {
                continue;
            }
            // Those that are bad or gone count too, they decide how full the hour is.
            ready_at = ready_at.max(one.ready_at);
            if let Some(part) = parts.entry(time).or_default().get_mut(number) {
                *part = stream.quantity.read(one.sample.value).usable().copied();
            }
        }
    }
    let mut messages: Vec<(UtcInstant, [f64; 3])> = Vec::new();
    for (time, part) in parts {
        let [Some(gust), Some(speed), Some(direction)] = part else {
            continue;
        };
        let message = [gust, speed, direction];
        let is_repeat = messages.last().is_some_and(|&(before, last)| {
            last == message && time.nanos_since(before) <= REPEAT_WITHIN_NS
        });
        if gust >= speed && !is_repeat {
            messages.push((time, message));
        }
    }
    messages.retain(|(time, _)| *time > start);
    let times = || messages.iter().map(|(time, _)| *time);
    Ok(Ok(WindHour {
        end,
        stream: gust,
        messages: messages.len(),
        gust: messages
            .iter()
            .map(|(_, [gust, ..])| *gust)
            .reduce(f64::max),
        span_ns: times()
            .next()
            .zip(times().next_back())
            .map(|(first, last)| last.nanos_since(first)),
        shortest_pause_ns: times()
            .zip(times().skip(1))
            .map(|(before, after)| after.nanos_since(before))
            .min(),
        ready_at,
    }))
}
