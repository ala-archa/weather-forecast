//! Indexes that NOAA and ECMWF publish next to their files.

use std::fmt::Debug;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, de};
use thiserror::Error;

use ala::domain::UtcSecond;

use super::Statistic;

#[derive(Debug, Error)]
pub enum IndexError {
    #[error("the index is not UTF-8")]
    NotText,
    #[error("the index is empty or cut off")]
    Incomplete,
    #[error("line {line}: {reason}")]
    Line { line: usize, reason: String },
    #[error("no field {0}")]
    Missing(String),
    #[error("more than one field {0}")]
    Ambiguous(String),
}

/// Place of one GRIB message in a file. It is never empty and never ends after the file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

impl ByteRange {
    fn new(offset: u64, length: u64, file_bytes: u64) -> Result<Self, String> {
        match offset.checked_add(length) {
            Some(end) if length > 0 && end <= file_bytes => Ok(Self { offset, length }),
            _ => Err(format!(
                "{length} bytes from {offset} are not a part of {file_bytes}"
            )),
        }
    }
}

/// Fields of one file in the order of the index.
#[derive(Debug)]
pub struct Index<K> {
    records: Vec<(K, ByteRange)>,
}

impl<K: PartialEq + Debug> Index<K> {
    /// Finds the only field with exactly this key.
    pub fn find(&self, key: &K) -> Result<ByteRange, IndexError> {
        let mut found = self.records.iter().filter(|(one, _)| one == key);
        match (found.next(), found.next()) {
            (Some((_, range)), None) => Ok(*range),
            (None, _) => Err(IndexError::Missing(format!("{key:?}"))),
            (Some(_), Some(_)) => Err(IndexError::Ambiguous(format!("{key:?}"))),
        }
    }
}

/// Hours after the run, from the start to the end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub statistic: Statistic,
    pub start_h: u32,
    pub end_h: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoaaKey {
    pub run: UtcSecond,
    /// As in the index: `TMP`.
    pub parameter: String,
    /// As in the index: `2 m above ground`.
    pub level: String,
    pub period: Period,
    /// The control is 0, a deterministic model has none.
    pub member: Option<u8>,
}

impl Index<NoaaKey> {
    /// Reads a whole `.idx`. A field that is described in an unknown way cannot be found.
    pub fn noaa(bytes: &[u8], file_bytes: u64) -> Result<Self, IndexError> {
        let mut messages: Vec<(u64, Vec<NoaaKey>)> = Vec::new();
        for (line, text) in lines(bytes)? {
            let fail = |reason: &str| IndexError::Line {
                line,
                reason: reason.to_owned(),
            };
            let parts: Vec<&str> = text.splitn(7, ':').collect();
            let [number, offset, run, parameter, level, period, member] = parts[..] else {
                return Err(fail("it does not have seven parts"));
            };
            let offset = decimal(offset).ok_or_else(|| fail("the offset is not a number"))?;
            // Fields of one message are numbered 5.1, 5.2 and share the offset.
            let number: usize = decimal(number.split_once('.').map_or(number, |(main, _)| main))
                .ok_or_else(|| fail("it has no number"))?;
            let count = messages.len();
            match messages.last() {
                Some((last, _)) if number == count && offset == *last => {}
                // A lost line would make the message before it too long.
                Some((last, _)) if number == count + 1 && offset > *last => {
                    messages.push((offset, Vec::new()));
                }
                None if number == 1 => messages.push((offset, Vec::new())),
                _ => return Err(fail("it does not follow the line before")),
            }
            let run = run
                .strip_prefix("d=")
                .and_then(|run| run.split_at_checked(8))
                .and_then(|(date, hour)| start(date, hour))
                .ok_or_else(|| fail("the run is not a time"))?;
            if let (Some(period), Some(member), Some((_, keys))) = (
                noaa_period(period),
                noaa_member(member),
                messages.last_mut(),
            ) {
                keys.push(NoaaKey {
                    run,
                    parameter: parameter.to_owned(),
                    level: level.to_owned(),
                    period,
                    member,
                });
            }
        }
        let mut records = Vec::new();
        let ends: Vec<u64> = messages.iter().skip(1).map(|(offset, _)| *offset).collect();
        for (position, (offset, keys)) in messages.into_iter().enumerate() {
            let end = ends.get(position).copied().unwrap_or(file_bytes);
            let range = ByteRange::new(offset, end.saturating_sub(offset), file_bytes).map_err(
                |reason| IndexError::Line {
                    line: position + 1,
                    reason,
                },
            )?;
            records.extend(keys.into_iter().map(|key| (key, range)));
        }
        Ok(Self { records })
    }
}

/// Reads `anl`, `72 hour fcst`, `66-71 hour acc fcst` and `0-3 day acc fcst`.
fn noaa_period(text: &str) -> Option<Period> {
    if text == "anl" {
        return Some(Period {
            statistic: Statistic::Instant,
            start_h: 0,
            end_h: 0,
        });
    }
    let (times, rest) = text.split_once(' ')?;
    let (unit, kind) = rest.split_once(' ')?;
    let unit_h = match unit {
        "hour" => 1,
        "day" => 24,
        _ => return None,
    };
    let hours = |text| decimal::<u32>(text)?.checked_mul(unit_h);
    let (statistic, start_h, end_h) = match (kind, times.split_once('-')) {
        ("fcst", None) => (Statistic::Instant, hours(times)?, hours(times)?),
        ("acc fcst", Some((start, end))) => (Statistic::Sum, hours(start)?, hours(end)?),
        ("ave fcst", Some((start, end))) => (Statistic::Mean, hours(start)?, hours(end)?),
        ("max fcst", Some((start, end))) => (Statistic::Max, hours(start)?, hours(end)?),
        ("min fcst", Some((start, end))) => (Statistic::Min, hours(start)?, hours(end)?),
        _ => return None,
    };
    Some(Period {
        statistic,
        start_h,
        end_h,
    })
}

/// The outer option is empty when the text is not known.
fn noaa_member(text: &str) -> Option<Option<u8>> {
    match text {
        "" => Some(None),
        "ENS=low-res ctl" => Some(Some(0)),
        _ => decimal(text.strip_prefix("ENS=+")?).map(Some),
    }
}

/// Names are those of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcmwfKey {
    pub run: UtcSecond,
    pub step_h: u32,
    /// `od` for IFS, `ai` for AIFS.
    pub class: String,
    pub stream: String,
    /// `fc`, `cf` or `pf`.
    pub kind: String,
    pub parameter: String,
    /// `sfc` for the surface, `pl` for a level of pressure in hPa.
    pub level_type: String,
    pub level: Option<u32>,
    pub member: Option<u8>,
}

/// Numbers of the index are written as text, but that is not promised.
#[derive(Deserialize)]
struct EcmwfLine {
    date: Text,
    time: Text,
    step: Text,
    class: String,
    stream: String,
    #[serde(rename = "type")]
    kind: String,
    param: String,
    levtype: String,
    levelist: Option<Text>,
    number: Option<Text>,
    #[serde(rename = "_offset")]
    offset: u64,
    #[serde(rename = "_length")]
    length: u64,
}

struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::String(text) => Ok(Self(text)),
            serde_json::Value::Number(number) => Ok(Self(number.to_string())),
            _ => Err(de::Error::custom("neither text nor a number")),
        }
    }
}

impl Index<EcmwfKey> {
    /// Reads a whole `.index`.
    pub fn ecmwf(bytes: &[u8], file_bytes: u64) -> Result<Self, IndexError> {
        let mut records = Vec::new();
        for (line, text) in lines(bytes)? {
            let record = ecmwf_record(text, file_bytes)
                .map_err(|reason| IndexError::Line { line, reason })?;
            records.push(record);
        }
        Ok(Self { records })
    }
}

fn ecmwf_record(text: &str, file_bytes: u64) -> Result<(EcmwfKey, ByteRange), String> {
    let line: EcmwfLine = serde_json::from_str(text).map_err(|error| error.to_string())?;
    // 0000, 600 and 1200 are hours with minutes.
    let hour = line.time.0.strip_suffix("00").unwrap_or(&line.time.0);
    let run = start(&line.date.0, &format!("{hour:0>2}")).ok_or("the run is not a time")?;
    let key = EcmwfKey {
        run,
        step_h: decimal(&line.step.0).ok_or("the step is not in hours")?,
        class: line.class,
        stream: line.stream,
        kind: line.kind,
        parameter: line.param,
        level_type: line.levtype,
        level: whole(line.levelist).ok_or("the level is not a number")?,
        member: whole(line.number).ok_or("the member is not a number")?,
    };
    let range = ByteRange::new(line.offset, line.length, file_bytes)?;
    Ok((key, range))
}

/// The outer option is empty when there is a text that is not a number.
fn whole<T: FromStr>(text: Option<Text>) -> Option<Option<T>> {
    match text {
        Some(text) => decimal(&text.0).map(Some),
        None => Some(None),
    }
}

/// Lines with their numbers. The last one has to be finished, otherwise the index is cut off.
fn lines(bytes: &[u8]) -> Result<impl Iterator<Item = (usize, &str)>, IndexError> {
    let text = str::from_utf8(bytes).map_err(|_| IndexError::NotText)?;
    let text = text.strip_suffix('\n').ok_or(IndexError::Incomplete)?;
    Ok((1..).zip(text.split('\n')))
}

/// The usual parser also takes a sign.
fn decimal<T: FromStr>(text: &str) -> Option<T> {
    let is_plain = text.bytes().all(|byte| byte.is_ascii_digit());
    is_plain.then(|| text.parse().ok())?
}

/// Start of a run from `20261229` and `00`.
fn start(date: &str, hour: &str) -> Option<UtcSecond> {
    let (year, day) = date.split_at_checked(4)?;
    let (month, day) = day.split_at_checked(2)?;
    format!("{year}-{month}-{day}T{hour}:00:00Z").parse().ok()
}
