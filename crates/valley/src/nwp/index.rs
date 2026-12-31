//! Indexes that NOAA and ECMWF publish next to their files.

mod ecmwf;

use std::fmt::Debug;
use std::str::FromStr;

use thiserror::Error;

use ala::domain::UtcSecond;

pub use self::ecmwf::{CONTROL, EcmwfKey};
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
    #[error("different fields {0}")]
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
    /// Finds the field with exactly this key. The other ones that have it too must pass
    /// for its repeats.
    fn only(
        &self,
        key: &K,
        is_repeat: impl Fn(ByteRange, ByteRange) -> bool,
    ) -> Result<ByteRange, IndexError> {
        let mut found = self.records.iter().filter(|(one, _)| one == key);
        let Some((_, range)) = found.next() else {
            return Err(IndexError::Missing(format!("{key:?}")));
        };
        if found.all(|(_, other)| is_repeat(*range, *other)) {
            Ok(*range)
        } else {
            Err(IndexError::Ambiguous(format!("{key:?}")))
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
    /// The sum from the start of a run is written twice while its six hours last. Both
    /// messages are the same, so repeats of one length are not a contradiction.
    pub fn find(&self, key: &NoaaKey) -> Result<ByteRange, IndexError> {
        self.only(key, |one, other| one.length == other.length)
    }

    /// Reads a whole `.idx`. A field that is described in an unknown way cannot be found,
    /// just as those of the last message while the size of the file is not known.
    pub fn noaa(bytes: &[u8], file_bytes: Option<u64>) -> Result<Self, IndexError> {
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
            let Some(end) = ends.get(position).copied().or(file_bytes) else {
                break;
            };
            let range = ByteRange::new(
                offset,
                end.saturating_sub(offset),
                file_bytes.unwrap_or(end),
            )
            .map_err(|reason| IndexError::Line {
                line: position + 1,
                reason,
            })?;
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
