//! Measurements of the station in the answers of Prometheus.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

use ala::domain::{Pressure, PressureUnit, Quality, Suspicion, UtcInstant, UtcSecond};
use ala::ingest::{
    HUT as SOURCE, HUT_TEMPERATURE as TEMPERATURE, HUT_TEMPERATURE_LIMITS, HUT_TEMPERATURE_UNIT,
    LOOKBACK, Suspicions, check_stuck, check_temperature,
};
use ala::store::{Finding, Measured, Observation, Window};
use ala::wire::Name;

const HUMIDITY: &str = "bsbmp_humidity_percent";
const PASCAL: &str = "bsbmp_pressure_pascal";
const MMHG: &str = "bsbmp_pressure_mmhg";
/// Name, unit and possible values. The altitude is derived from the pressure, and what
/// the camera analysis finds has no place among measurements: they are not asked for.
const SERIES: [(&str, &str, f64, f64); 6] = [
    (
        TEMPERATURE,
        HUT_TEMPERATURE_UNIT,
        HUT_TEMPERATURE_LIMITS.0,
        HUT_TEMPERATURE_LIMITS.1,
    ),
    (PASCAL, "Pa", 45_000.0, 110_000.0),
    // The same limits in the other unit.
    (MMHG, "mmHg", 337.53, 825.07),
    (HUMIDITY, "percent", 0.0, 100.0),
    ("veml7700_lux", "lux", 0.0, f64::MAX),
    ("veml7700_white", "count", 0.0, f64::MAX),
];
/// Both pressures come from one device, the second one may differ only by rounding.
const PRESSURE_TOLERANCE_HPA: f64 = 1.0;

/// Two times of one reading differ by less.
const SAME_READING: Duration = Duration::from_secs(1);

#[derive(Debug, Error)]
pub enum AnswerError {
    #[error("the answer is not valid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the question is refused")]
    Refused,
    #[error("the station has no measurements, or prometheus_instance and prometheus_job are wrong")]
    Nothing,
    #[error("{0} is measured by several stations, set prometheus_instance and prometheus_job")]
    Ambiguous(String),
}

/// Asks for all real samples of a window that ends at the time of the request, and for
/// those before it that help to judge them.
pub fn question(instance: Option<&str>, job: Option<&str>, window: Window) -> String {
    let lookback = i64::try_from(LOOKBACK.as_secs()).unwrap_or(0);
    let seconds = window.to.unix() - window.from.unix() + lookback;
    let names: Vec<_> = SERIES.iter().map(|(name, ..)| *name).collect();
    let mut labels = format!("__name__=~\"{}\"", names.join("|"));
    for (label, value) in [("instance", instance), ("job", job)] {
        if let Some(value) = value {
            let value = value.replace('\\', "\\\\").replace('"', "\\\"");
            labels.push_str(&format!(",{label}=\"{value}\""));
        }
    }
    format!("{{{labels}}}[{seconds}s]")
}

#[derive(Deserialize)]
struct Answer {
    status: String,
    data: Option<Data>,
}

#[derive(Deserialize)]
struct Data {
    #[serde(rename = "resultType")]
    kind: String,
    result: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    metric: BTreeMap<String, String>,
    values: Vec<(f64, String)>,
}

/// What an answer tells about the station.
#[derive(Debug, Default, PartialEq)]
pub struct Station {
    pub observations: Vec<Observation>,
    /// Also about samples before the window, which may be recorded as good already.
    pub findings: Vec<Finding>,
}

type Samples = BTreeMap<&'static str, Vec<(UtcInstant, Measured)>>;

/// Samples of an answer that are judged only by themselves so far.
#[derive(Debug)]
pub struct Series {
    window: Window,
    samples: Samples,
}

/// Takes the samples out of an answer. Without any in the window it is an error only if
/// the station has to be working in that time.
pub fn series(answer: &[u8], window: Window, is_working: bool) -> Result<Series, AnswerError> {
    let answer: Answer = serde_json::from_slice(answer)?;
    let data = answer.data.filter(|data| data.kind == "matrix");
    let (Some(data), "success") = (data, answer.status.as_str()) else {
        return Err(AnswerError::Refused);
    };
    let mut found = Samples::new();
    for series in &data.result {
        let name = series.metric.get("__name__").map_or("", String::as_str);
        let Some(&(name, _, low, high)) = SERIES.iter().find(|(known, ..)| *known == name) else {
            continue;
        };
        let values = series.values.iter().filter_map(|(time, value)| {
            let time = moment(*time)?;
            (time <= window.to.into()).then(|| (time, judge_one(value, low, high)))
        });
        let values: Vec<_> = values.collect();
        let known = found.entry(name).or_default();
        // Labels may change with a new configuration, that is still one station.
        if is_overlapping(known, &values) {
            return Err(AnswerError::Ambiguous(name.to_owned()));
        }
        known.extend(values);
        known.sort_by_key(|(time, _)| *time);
    }
    let is_in_window = |(time, _): &(UtcInstant, Measured)| *time > window.from.into();
    if is_working && !found.values().flatten().any(is_in_window) {
        return Err(AnswerError::Nothing);
    }
    Ok(Series {
        window,
        samples: found,
    })
}

/// Judges the samples together. Those with an unreliable time tell nothing about others.
pub fn judge(series: Series, is_reliable: impl Fn(UtcInstant) -> bool) -> Station {
    let Series {
        window,
        samples: mut found,
    } = series;
    let mut suspicions = BTreeMap::from([(PASCAL, use_one_pressure(&mut found))]);
    for (name, check) in [
        (TEMPERATURE, check_temperature as fn(&_) -> _),
        (HUMIDITY, check_stuck),
    ] {
        let samples = found.get(name).map_or(&[][..], Vec::as_slice);
        let good = samples
            .iter()
            .filter(|(time, one)| one.quality() == Quality::Ok && is_reliable(*time));
        let good: Vec<_> = good
            .filter_map(|(time, one)| Some((*time, one.value()?)))
            .collect();
        suspicions.insert(name, check(&good));
    }
    for (name, times) in &suspicions {
        for (time, one) in found.get_mut(name).into_iter().flatten() {
            if times.contains_key(time) && one.quality() == Quality::Ok {
                *one = measured(one.value(), Quality::Suspect);
            }
        }
    }
    for samples in found.values_mut() {
        samples.retain(|(time, _)| *time > window.from.into());
    }
    let mut station = Station::default();
    for (name, unit, ..) in SERIES {
        for (time, measured) in found.remove(name).unwrap_or_default() {
            let one = observation(name, unit, time, measured);
            station.observations.extend(one);
        }
        for (time, reasons) in suspicions.remove(name).unwrap_or_default() {
            let one = |reason| finding(name, time, reason);
            station.findings.extend(reasons.into_iter().filter_map(one));
        }
    }
    station
}

fn finding(key: &str, observed_at: UtcInstant, reason: Suspicion) -> Option<Finding> {
    Some(Finding {
        source: SOURCE.parse().ok()?,
        key: key.parse().ok()?,
        observed_at,
        reason,
    })
}

fn observation(key: &str, unit: &str, time: UtcInstant, measured: Measured) -> Option<Observation> {
    let name = |text: &str| text.parse::<Name>().ok();
    Some(Observation {
        source: name(SOURCE)?,
        key: name(key)?,
        unit: name(unit)?,
        observed_at: Some(time),
        measured,
    })
}

/// Prometheus keeps milliseconds and writes them as a fraction of a second.
fn moment(time: f64) -> Option<UtcInstant> {
    let milliseconds = (time * 1000.0).round();
    // Any time of the calendar is far below the limit of exact numbers.
    if !(0.0..1e15).contains(&milliseconds) {
        return None;
    }
    let milliseconds = milliseconds as i64;
    let nanos = u32::try_from(milliseconds % 1000).ok()? * 1_000_000;
    UtcInstant::from_unix(milliseconds / 1000, nanos).ok()
}

fn judge_one(value: &str, low: f64, high: f64) -> Measured {
    let value = value.parse().ok().filter(|value: &f64| value.is_finite());
    let quality = match value {
        Some(value) if (low..=high).contains(&value) => Quality::Ok,
        _ => Quality::Invalid,
    };
    measured(value, quality)
}

/// Every combination that this file makes is allowed.
fn measured(value: Option<f64>, quality: Quality) -> Measured {
    Measured::new(value, quality).unwrap_or(Measured::INVALID)
}

/// Pascals and millimetres are two views of one measurement. The second one only checks
/// the first, and replaces it when that is absent.
fn use_one_pressure(found: &mut Samples) -> Suspicions {
    let mut suspicions = Suspicions::new();
    let hpa = |one: &Measured, unit| {
        let value = one.value().filter(|_| one.quality() == Quality::Ok)?;
        Pressure::new(value, unit).ok().map(|value| value.hpa())
    };
    let pascals = found.remove(PASCAL).unwrap_or_default();
    if let Some(others) = found.get_mut(MMHG) {
        others.retain(|(time, other)| {
            let limit = i128::try_from(SAME_READING.as_nanos()).unwrap_or(i128::MAX);
            let is_same = |main: &UtcInstant| main.nanos_since(*time).abs() < limit;
            let Some((time, main)) = pascals.iter().find(|(main, _)| is_same(main)) else {
                return true;
            };
            let Some(value) = hpa(main, PressureUnit::Pa) else {
                return true;
            };
            let other = hpa(other, PressureUnit::MmHg);
            if other.is_some_and(|other| (value - other).abs() > PRESSURE_TOLERANCE_HPA) {
                let reasons = suspicions.entry(*time).or_default();
                reasons.insert(Suspicion::Disagreement);
            }
            false
        });
    }
    found.insert(PASCAL, pascals);
    suspicions
}

/// Whether both rows of samples have values for the same time.
fn is_overlapping(one: &[(UtcInstant, Measured)], other: &[(UtcInstant, Measured)]) -> bool {
    let span = |row: &[(UtcInstant, Measured)]| {
        let times = row.iter().map(|(time, _)| *time);
        times.clone().min().zip(times.max())
    };
    span(one)
        .zip(span(other))
        .is_some_and(|((start, end), (from, to))| start <= to && from <= end)
}

/// The window of the given length that ends at a time.
pub fn window_before(to: UtcSecond, seconds: i64) -> Option<Window> {
    let from = to.checked_add(-seconds).ok()?;
    Some(Window { from, to })
}

#[cfg(test)]
mod tests;
