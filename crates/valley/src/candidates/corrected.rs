//! Forecasts corrected by the measurements of the hut. Each correction starts from the
//! uncorrected temperature of the journal and is kept beside it under its own name.

use std::error::Error;

use serde::Serialize;

use ala::config::Algorithm;
use ala::core::{SLICES, faded, short_error};
use ala::domain::{UtcHour, UtcInstant};
use ala::ingest::{LastHour, Slice, last_hour, last_hour_window};
use ala::store::{Archive, Frozen, FrozenHour};

use super::{Journal, PROTOCOL};
use crate::hut;

const SHORT: &str = "short";
/// The forecast that the last hour is compared with is so much older than the cutoff:
/// it was there before the hour has begun.
const EARLIER_H: i64 = 2;

pub fn variants() -> Vec<String> {
    vec![name(Algorithm::Baseline1.id(), SHORT)]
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
    /// The uncorrected forecast of the same cutoff.
    base: &'a str,
    base_frozen_at: Option<String>,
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
}

/// Keeps the corrections of a cutoff whose uncorrected forecasts are in the journal.
pub fn keep<N: Fn() -> Option<UtcInstant>>(
    journal: &mut Journal<'_, N>,
) -> Result<(), Box<dyn Error>> {
    let archive = Archive::open(&journal.worker.root, journal.worker.stream.clone())?;
    let baseline = Algorithm::Baseline1.id();
    let base = read(journal, baseline, journal.closed.0)?;
    let history = short_history(journal, &archive, baseline)?;
    let hours = corrected(journal.closed.0, base.as_ref(), |lead| {
        match (history.error, history.unavailable) {
            (Some(error), _) => match faded(error, lead) {
                Some(shift) => ("applied", Some(shift)),
                None => ("faded", None),
            },
            (None, reason) => (reason.unwrap_or("too_few_slices"), None),
        }
    })?;
    fix(journal, baseline, SHORT, base.as_ref(), history, &hours)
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
    of_lead: impl Fn(u32) -> (&'static str, Option<f64>),
) -> Result<Vec<FrozenHour>, Box<dyn Error>> {
    let hours = base.map_or(&[][..], |base| &base.hours);
    let hour = |(lead, hour): (u32, &FrozenHour)| {
        let (outcome, shift) = match &hour.temperature {
            Ok(_) => of_lead(lead),
            Err(_) => ("no_forecast", None),
        };
        if hour.start != cutoff.checked_add(i64::from(lead))?.start() {
            return Err("the hours of a forecast have a gap".into());
        }
        Ok(FrozenHour {
            start: hour.start,
            temperature: hour
                .temperature
                .clone()
                .map(|one| one + shift.unwrap_or(0.0)),
            details: serde_json::to_string(&HourDetails {
                correction: CorrectionDetails { outcome, shift },
            })?,
        })
    };
    (0..).zip(hours).map(hour).collect()
}

fn fix<N: Fn() -> Option<UtcInstant>>(
    journal: &mut Journal<'_, N>,
    base: &str,
    method: &'static str,
    frozen: Option<&Frozen>,
    history: impl Serialize,
    hours: &[FrozenHour],
) -> Result<(), Box<dyn Error>> {
    let details = serde_json::to_string(&Details {
        format: "ala-corrected-1",
        protocol: PROTOCOL,
        experiment: &journal.worker.experiment,
        method,
        base,
        base_frozen_at: frozen.map(|one| one.frozen_at.to_string()),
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
