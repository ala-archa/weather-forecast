//! Forecasts corrected by the measurements of the hut. Each correction starts from the
//! uncorrected temperature of the journal and is kept beside it under its own name.

use std::error::Error;

use serde::Serialize;

use ala::config::Algorithm;
use ala::core::{Grid, Learned, Mix, PastPair, SLICES, faded, learned, short_error};
use ala::domain::{Sha256Digest, UtcHour, UtcInstant};
use ala::ingest::{AIFS, LastHour, QC_VERSION, Slice, last_hour, last_hour_window};
use ala::store::{Archive, Frozen, FrozenHour};

use super::history::{History, Inputs, Labels};
use super::{COMMON, Journal, PROTOCOL, variant};
use crate::hut;

const SHORT: &str = "short";
/// The forecast that the last hour is compared with is so much older than the cutoff:
/// it was there before the hour has begun.
const EARLIER_H: i64 = 2;

pub fn variants() -> Vec<String> {
    let learned = |base: String| Learned::ALL.map(|way| name(&base, way.id()));
    let short = name(Algorithm::Baseline1.id(), SHORT);
    let all = series().into_iter().flat_map(learned);
    all.chain([short]).collect()
}

/// Forecasts that the learned corrections are tried on.
fn series() -> Vec<String> {
    let sources = Mix::ALL.map(Mix::id).into_iter().chain([AIFS.source]);
    let of_source = |source| Grid::ALL.map(|grid| variant(source, grid, COMMON));
    let all = sources.flat_map(of_source);
    all.chain([Algorithm::Baseline1.id().to_owned()]).collect()
}

fn name(base: &str, method: &str) -> String {
    format!("{base}/{method}")
}

#[derive(Serialize)]
struct Details<'a, T> {
    format: &'static str,
    protocol: &'static str,
    experiment: &'a str,
    method: &'static str,
    /// The uncorrected forecast of the same cutoff in the same journal.
    base: &'a str,
    history: T,
}

/// What the short correction is made of.
#[derive(Serialize)]
struct ShortHistory {
    /// The earlier forecast of the same way.
    forecast: UtcHour,
    forecast_frozen_at: Option<String>,
    last_measured_at: Option<String>,
    slices: Vec<Option<SliceDetails>>,
    /// To be added at the cutoff.
    error: Option<f64>,
    unavailable: Option<&'static str>,
}

#[derive(Serialize)]
struct SliceDetails {
    time: String,
    measured: f64,
    forecast: f64,
}

/// What a learned correction is made of, the pairs are named by the hours.
#[derive(Serialize)]
struct LearnedHistory {
    qc_version: &'static str,
}

#[derive(Serialize)]
struct HourDetails {
    correction: CorrectionDetails,
}

/// What the report needs to know about an hour, the same for every method.
#[derive(Serialize)]
struct CorrectionDetails {
    outcome: &'static str,
    /// What was added to the uncorrected temperature.
    shift: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    errors: Option<ErrorDetails>,
}

/// Past errors of an hour.
#[derive(Serialize)]
struct ErrorDetails {
    count: usize,
    /// The same for all forecasts whose errors may be put together.
    series: Sha256Digest,
    /// Of the hours with both temperatures and the events of the measurements.
    sha256: Sha256Digest,
}

impl CorrectionDetails {
    fn new(outcome: &'static str, shift: Option<f64>) -> Self {
        Self {
            outcome,
            shift,
            errors: None,
        }
    }
}

/// Keeps the corrections of a cutoff whose uncorrected forecasts are in the journal.
pub fn keep<N: Fn() -> Option<UtcInstant>>(
    journal: &mut Journal<'_, N>,
) -> Result<(), Box<dyn Error>> {
    let archive = Archive::open(&journal.worker.root, journal.worker.stream.clone())?;
    let baseline = Algorithm::Baseline1.id();
    let base = read(journal, baseline, journal.closed.0)?;
    let history = short_history(journal, &archive, baseline)?;
    let hours = corrected(journal.closed.0, base.as_ref(), |lead, _| {
        Ok(match (history.error, history.unavailable) {
            (Some(error), _) => match faded(error, lead) {
                Some(shift) => CorrectionDetails::new("applied", Some(shift)),
                None => CorrectionDetails::new("faded", None),
            },
            (None, reason) => CorrectionDetails::new(reason.unwrap_or("too_few_slices"), None),
        })
    })?;
    fix(journal, baseline, SHORT, history, &hours)?;

    let labels = Labels::read(&archive, journal.closed.0)?;
    for series in series() {
        keep_learned(journal, &labels, &series)?;
    }
    Ok(())
}

fn keep_learned<N: Fn() -> Option<UtcInstant>>(
    journal: &mut Journal<'_, N>,
    labels: &Labels,
    variant: &str,
) -> Result<(), Box<dyn Error>> {
    let cutoff = journal.closed.0;
    let base = read(journal, variant, cutoff)?;
    let history = History::read(labels, cutoff, |former| read(journal, variant, former))?;
    let inputs = base.as_ref().map(Inputs::new).transpose()?;
    for way in Learned::ALL {
        let hours = corrected(cutoff, base.as_ref(), |lead, hour| {
            let inputs = inputs.as_ref().ok_or("an hour without its forecast")?;
            let series = inputs.series(hour)?;
            let past = history.of(usize::try_from(lead)?, &series);
            let pairs: Vec<PastPair> = past.iter().map(|one| one.pair).collect();
            let target = UtcHour::try_from(hour.start)?;
            let found = learned(way, target, cutoff, &pairs);
            let mut used = String::new();
            for one in past
                .iter()
                .filter(|one| found.hours.binary_search(&one.pair.valid).is_ok())
            {
                let (pair, (epoch, id)) = (one.pair, &one.event);
                let (told, measured) = (pair.forecast, pair.measured);
                used += &format!("{} {told} {measured} {epoch} {id}\n", pair.valid);
            }
            Ok(CorrectionDetails {
                outcome: found.outcome.id(),
                shift: found.bias.map(|bias| -bias),
                errors: Some(ErrorDetails {
                    count: found.hours.len(),
                    series: series.digest()?,
                    sha256: Sha256Digest::of(used.as_bytes()),
                }),
            })
        })?;
        let details = LearnedHistory {
            qc_version: QC_VERSION,
        };
        fix(journal, variant, way.id(), details, &hours)?;
    }
    Ok(())
}

fn read<N>(
    journal: &Journal<'_, N>,
    variant: &str,
    cutoff: UtcHour,
) -> Result<Option<Frozen>, Box<dyn Error>> {
    let key = hut::key(&journal.worker.station, cutoff, variant.to_owned());
    Ok(journal.log.read(&key)?)
}

/// The uncorrected temperature stays where the correction gives nothing. Without it there
/// is nothing to correct.
fn corrected(
    cutoff: UtcHour,
    base: Option<&Frozen>,
    of_hour: impl Fn(u32, &FrozenHour) -> Result<CorrectionDetails, Box<dyn Error>>,
) -> Result<Vec<FrozenHour>, Box<dyn Error>> {
    let hours = base.map_or(&[][..], |base| &base.hours);
    let hour = |(lead, hour): (u32, &FrozenHour)| {
        let correction = match &hour.temperature {
            Ok(_) => of_hour(lead, hour)?,
            Err(_) => CorrectionDetails::new("no_forecast", None),
        };
        if hour.start != cutoff.checked_add(i64::from(lead))?.start() {
            return Err("the hours of a forecast have a gap".into());
        }
        Ok(FrozenHour {
            start: hour.start,
            temperature: (hour.temperature.clone())
                .map(|one| one + correction.shift.unwrap_or(0.0)),
            details: serde_json::to_string(&HourDetails { correction })?,
        })
    };
    (0..).zip(hours).map(hour).collect()
}

fn fix<N: Fn() -> Option<UtcInstant>>(
    journal: &mut Journal<'_, N>,
    base: &str,
    method: &'static str,
    history: impl Serialize,
    hours: &[FrozenHour],
) -> Result<(), Box<dyn Error>> {
    let details = serde_json::to_string(&Details {
        format: "ala-corrected-1",
        protocol: PROTOCOL,
        experiment: &journal.worker.experiment,
        method,
        base,
        history,
    })?;
    journal.fix(name(base, method), &details, hours)
}

/// Compares the last hour with a forecast that was fixed before its first measurement.
fn short_history<N>(
    journal: &Journal<'_, N>,
    archive: &Archive,
    variant: &str,
) -> Result<ShortHistory, Box<dyn Error>> {
    let cutoff = journal.closed.0;
    let earlier = cutoff.checked_add(-EARLIER_H)?;
    let forecast = read(journal, variant, earlier)?;
    let known = archive.known_at(cutoff, last_hour_window(cutoff)?)?;
    let measured = last_hour(cutoff, &known)?;
    let pairs = measured.slices.map(|slice| {
        let slice = slice?;
        Some((slice, told(forecast.as_ref()?, slice.time)?))
    });
    let first_at = pairs
        .iter()
        .flatten()
        .map(|(slice, _)| slice.first_at)
        .min();
    let unavailable = reason(cutoff, &measured, forecast.as_ref(), first_at);
    let differences: [Option<f64>; SLICES] =
        pairs.map(|pair| pair.map(|(slice, told)| slice.temperature - told));
    let details = |(slice, forecast): (Slice, f64)| SliceDetails {
        time: slice.time.to_string(),
        measured: slice.temperature,
        forecast,
    };
    Ok(ShortHistory {
        forecast: earlier,
        forecast_frozen_at: forecast.map(|one| one.frozen_at.to_string()),
        last_measured_at: measured.last_at.map(|time| time.to_string()),
        slices: pairs.into_iter().map(|pair| pair.map(details)).collect(),
        error: short_error(differences).filter(|_| unavailable.is_none()),
        unavailable,
    })
}

/// Why the last hour cannot be used, apart from having too few slices.
fn reason(
    cutoff: UtcHour,
    measured: &LastHour,
    forecast: Option<&Frozen>,
    first_at: Option<UtcInstant>,
) -> Option<&'static str> {
    let Some(forecast) = forecast else {
        return Some("no_earlier_forecast");
    };
    if !measured.is_fresh(cutoff) {
        return Some("no_fresh_measurement");
    }
    let is_ahead = first_at.is_none_or(|first| forecast.frozen_at < first);
    (!is_ahead).then_some("late_earlier_forecast")
}

/// Temperature of a forecast between two of its hours.
fn told(forecast: &Frozen, time: UtcInstant) -> Option<f64> {
    let after = |hour: &FrozenHour| UtcInstant::from(hour.start) >= time;
    let right = forecast.hours.iter().position(after)?;
    let left = forecast.hours.get(right.checked_sub(1)?)?;
    let right = forecast.hours.get(right)?;
    let (from, to) = (UtcInstant::from(left.start), UtcInstant::from(right.start));
    let share = time.nanos_since(from) as f64 / to.nanos_since(from) as f64;
    let (one, other) = (
        *left.temperature.as_ref().ok()?,
        *right.temperature.as_ref().ok()?,
    );
    Some(one + (other - one) * share)
}
