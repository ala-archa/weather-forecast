//! Measurements of the station in the answers of Prometheus.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::Deserialize;
use thiserror::Error;

use ala::domain::{Pressure, PressureUnit, Quality, UtcInstant, UtcSecond};
use ala::store::{Measured, Observation, Window};
use ala::wire::Name;

pub const SOURCE: &str = "hut";
const HUMIDITY: &str = "bsbmp_humidity_percent";
const PASCAL: &str = "bsbmp_pressure_pascal";
const MMHG: &str = "bsbmp_pressure_mmhg";
/// Name, unit and possible values. The altitude is derived from the pressure, and what
/// the camera analysis finds has no place among measurements: they are not asked for.
const SERIES: [(&str, &str, f64, f64); 6] = [
    ("bsbmp_temp_celsius", "degC", -70.0, 55.0),
    (PASCAL, "Pa", 45_000.0, 110_000.0),
    // The same limits in the other unit.
    (MMHG, "mmHg", 337.53, 825.07),
    (HUMIDITY, "percent", 0.0, 100.0),
    ("veml7700_lux", "lux", 0.0, f64::MAX),
    ("veml7700_white", "count", 0.0, f64::MAX),
];
/// Both pressures come from one device, the second one may differ only by rounding.
const PRESSURE_TOLERANCE_HPA: f64 = 1.0;

/// A humidity that does not change for so long is stuck, usually at 100 %.
const STUCK_AFTER_NS: i128 = 3600 * 1_000_000_000;
/// A longer pause ends the row of equal values.
const STUCK_MAX_PAUSE: Duration = Duration::from_secs(150);
/// Values before a window that are enough to find a stuck humidity.
const LOOKBACK_S: i64 = 3600 + 150;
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
    let seconds = window.to.unix() - window.from.unix() + LOOKBACK_S;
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
    result: Vec<Series>,
}

#[derive(Deserialize)]
struct Series {
    metric: BTreeMap<String, String>,
    values: Vec<(f64, String)>,
}

/// Takes the measurements of the window out of an answer. Without any it is an error
/// only if the station has to be working in that time.
pub fn observations(
    answer: &[u8],
    window: Window,
    is_working: bool,
) -> Result<Vec<Observation>, AnswerError> {
    let answer: Answer = serde_json::from_slice(answer)?;
    let data = answer.data.filter(|data| data.kind == "matrix");
    let (Some(data), "success") = (data, answer.status.as_str()) else {
        return Err(AnswerError::Refused);
    };
    let mut found: BTreeMap<&str, Vec<(UtcInstant, Measured)>> = BTreeMap::new();
    for series in &data.result {
        let name = series.metric.get("__name__").map_or("", String::as_str);
        let Some(&(name, _, low, high)) = SERIES.iter().find(|(known, ..)| *known == name) else {
            continue;
        };
        let values = series.values.iter().filter_map(|(time, value)| {
            let time = moment(*time)?;
            (time <= window.to.into()).then(|| (time, judge(value, low, high)))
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
    use_one_pressure(&mut found);
    if let Some(humidity) = found.get_mut(HUMIDITY) {
        mark_stuck(humidity);
    }
    for samples in found.values_mut() {
        samples.retain(|(time, _)| *time > window.from.into());
    }
    if is_working && found.values().all(Vec::is_empty) {
        return Err(AnswerError::Nothing);
    }
    Ok(SERIES
        .iter()
        .flat_map(|&(name, unit, ..)| {
            let samples = found.remove(name).unwrap_or_default();
            samples
                .into_iter()
                .filter_map(move |(time, measured)| observation(name, unit, time, measured))
        })
        .collect())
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

fn judge(value: &str, low: f64, high: f64) -> Measured {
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
fn use_one_pressure(found: &mut BTreeMap<&str, Vec<(UtcInstant, Measured)>>) {
    let hpa = |one: &Measured, unit| {
        let value = one.value().filter(|_| one.quality() == Quality::Ok)?;
        Pressure::new(value, unit).ok().map(|value| value.hpa())
    };
    let mut pascals = found.remove(PASCAL).unwrap_or_default();
    if let Some(others) = found.get_mut(MMHG) {
        others.retain(|(time, other)| {
            let limit = i128::try_from(SAME_READING.as_nanos()).unwrap_or(i128::MAX);
            let is_same = |main: &UtcInstant| main.nanos_since(*time).abs() < limit;
            let Some((_, main)) = pascals.iter_mut().find(|(main, _)| is_same(main)) else {
                return true;
            };
            let Some(value) = hpa(main, PressureUnit::Pa) else {
                return true;
            };
            let other = hpa(other, PressureUnit::MmHg);
            if other.is_some_and(|other| (value - other).abs() > PRESSURE_TOLERANCE_HPA) {
                *main = measured(main.value(), Quality::Suspect);
            }
            false
        });
    }
    found.insert(PASCAL, pascals);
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

/// Marks values that have not changed for a long time. Takes them in the order of time.
fn mark_stuck(samples: &mut [(UtcInstant, Measured)]) {
    // Beginning of the row of equal values, its last member and the value.
    let mut row: Option<(UtcInstant, UtcInstant, f64)> = None;
    for (time, one) in samples {
        row = one.value().map(|value| match row {
            Some((start, last, same))
                if same == value && is_within(last, *time, STUCK_MAX_PAUSE) =>
            {
                (start, *time, same)
            }
            _ => (*time, *time, value),
        });
        let is_stuck = row.is_some_and(|(start, ..)| time.nanos_since(start) >= STUCK_AFTER_NS);
        if is_stuck && one.quality() == Quality::Ok {
            *one = measured(one.value(), Quality::Suspect);
        }
    }
}

fn is_within(from: UtcInstant, to: UtcInstant, limit: Duration) -> bool {
    to.nanos_since(from) <= i128::try_from(limit.as_nanos()).unwrap_or(i128::MAX)
}

/// The window of the given length that ends at a time.
pub fn window_before(to: UtcSecond, seconds: i64) -> Option<Window> {
    let from = to.checked_add(-seconds).ok()?;
    Some(Window { from, to })
}

#[cfg(test)]
mod tests;
