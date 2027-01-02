use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::text::serde_as_text;

const SECONDS_PER_HOUR: i64 = 3600;
const SECONDS_PER_DAY: i64 = 24 * SECONDS_PER_HOUR;
const NANOS_PER_SECOND: u32 = 1_000_000_000;
/// 0000-01-01T00:00:00Z.
const MIN_UNIX: i64 = -62_167_219_200;
/// 9999-12-31T23:59:59Z.
const MAX_UNIX: i64 = 253_402_300_799;
/// Digits are marked with `0`, all other characters must match literally.
const TIMESTAMP_SHAPE: &[u8] = b"0000-00-00T00:00:00Z";

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TimeError {
    #[error("timestamp {0:?} is not a valid YYYY-MM-DDTHH:MM:SSZ time")]
    Malformed(String),
    #[error("time is outside of years 0000 to 9999")]
    OutOfRange,
    #[error("{0} is not on a whole UTC hour")]
    NotWholeHour(UtcSecond),
    #[error("interval must end after it starts")]
    EmptyInterval,
}

/// Whole second of UTC time between the years 0000 and 9999.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcSecond(i64);

impl UtcSecond {
    pub fn from_unix(seconds: i64) -> Result<Self, TimeError> {
        if (MIN_UNIX..=MAX_UNIX).contains(&seconds) {
            Ok(Self(seconds))
        } else {
            Err(TimeError::OutOfRange)
        }
    }

    pub fn unix(self) -> i64 {
        self.0
    }

    pub fn checked_add(self, seconds: i64) -> Result<Self, TimeError> {
        let sum = self.0.checked_add(seconds).ok_or(TimeError::OutOfRange)?;
        Self::from_unix(sum)
    }
}

impl FromStr for UtcSecond {
    type Err = TimeError;

    /// Accepts only the exact form that `Display` produces.
    fn from_str(text: &str) -> Result<Self, TimeError> {
        let malformed = || TimeError::Malformed(text.to_owned());
        // The Rfc3339 parser also takes offsets, fractions and any separator.
        let shape_matches = text.len() == TIMESTAMP_SHAPE.len()
            && text
                .bytes()
                .zip(TIMESTAMP_SHAPE)
                .all(|(byte, &expected)| match expected {
                    b'0' => byte.is_ascii_digit(),
                    literal => byte == literal,
                });
        if !shape_matches {
            return Err(malformed());
        }
        let parsed = OffsetDateTime::parse(text, &Rfc3339).map_err(|_| malformed())?;
        // A leap second is reported as the last nanosecond before it.
        if parsed.nanosecond() != 0 {
            return Err(malformed());
        }
        Self::from_unix(parsed.unix_timestamp())
    }
}

impl fmt::Display for UtcSecond {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let t = OffsetDateTime::from_unix_timestamp(self.0).map_err(|_| fmt::Error)?;
        write!(
            f,
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            t.year(),
            u8::from(t.month()),
            t.day(),
            t.hour(),
            t.minute(),
            t.second()
        )
    }
}

/// Exact moment of UTC time, for deciding what was known at a cutoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcInstant {
    second: UtcSecond,
    nanos: u32,
}

impl UtcInstant {
    /// Takes seconds and nanoseconds since the Unix epoch, as clocks report them.
    pub fn from_unix(seconds: i64, nanos: u32) -> Result<Self, TimeError> {
        if nanos >= NANOS_PER_SECOND {
            return Err(TimeError::OutOfRange);
        }
        let second = UtcSecond::from_unix(seconds)?;
        Ok(Self { second, nanos })
    }

    /// Reads a time that a device has written with the offset of its zone. Everything that
    /// this program writes is in UTC and is read by `from_str`.
    pub fn from_rfc3339(text: &str) -> Result<Self, TimeError> {
        let parsed = OffsetDateTime::parse(text, &Rfc3339)
            .map_err(|_| TimeError::Malformed(text.to_owned()))?;
        Self::from_unix(parsed.unix_timestamp(), parsed.nanosecond())
    }

    /// Nanoseconds since the Unix epoch, for the years 1678 to 2261.
    pub fn from_unix_nanos(nanos: i64) -> Result<Self, TimeError> {
        let billion = i64::from(NANOS_PER_SECOND);
        let rest = u32::try_from(nanos.rem_euclid(billion)).map_err(|_| TimeError::OutOfRange)?;
        Self::from_unix(nanos.div_euclid(billion), rest)
    }

    pub fn unix_nanos(self) -> Result<i64, TimeError> {
        let nanos =
            i128::from(self.second.0) * i128::from(NANOS_PER_SECOND) + i128::from(self.nanos);
        i64::try_from(nanos).map_err(|_| TimeError::OutOfRange)
    }

    /// The whole second that contains this moment.
    pub fn second(self) -> UtcSecond {
        self.second
    }

    pub fn checked_add(self, time: Duration) -> Result<Self, TimeError> {
        let nanos = self.nanos + time.subsec_nanos();
        let carry = nanos / NANOS_PER_SECOND;
        let seconds = i64::try_from(time.as_secs())
            .ok()
            .and_then(|seconds| seconds.checked_add(i64::from(carry)))
            .ok_or(TimeError::OutOfRange)?;
        Ok(Self {
            second: self.second.checked_add(seconds)?,
            nanos: nanos % NANOS_PER_SECOND,
        })
    }

    /// Moves by whole seconds in any direction.
    pub fn shifted(self, seconds: i64) -> Result<Self, TimeError> {
        Ok(Self {
            second: self.second.checked_add(seconds)?,
            nanos: self.nanos,
        })
    }

    /// Signed distance from `earlier` to `self`.
    pub fn nanos_since(self, earlier: Self) -> i128 {
        let seconds = i128::from(self.second.0) - i128::from(earlier.second.0);
        seconds * i128::from(NANOS_PER_SECOND) + i128::from(self.nanos) - i128::from(earlier.nanos)
    }
}

impl From<UtcSecond> for UtcInstant {
    fn from(second: UtcSecond) -> Self {
        Self { second, nanos: 0 }
    }
}

impl FromStr for UtcInstant {
    type Err = TimeError;

    /// Like `UtcSecond`, with up to nine digits of a fraction. More are refused,
    /// rounding could move the moment across a cutoff.
    fn from_str(text: &str) -> Result<Self, TimeError> {
        let malformed = || TimeError::Malformed(text.to_owned());
        let Some((whole, rest)) = text.split_once('.') else {
            return text.parse().map(UtcSecond::into);
        };
        let digits = rest.strip_suffix('Z').ok_or_else(malformed)?;
        if !(1..=9).contains(&digits.len()) || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(malformed());
        }
        let second = format!("{whole}Z").parse().map_err(|_| malformed())?;
        let nanos = format!("{digits:0<9}").parse().map_err(|_| malformed())?;
        Ok(Self { second, nanos })
    }
}

impl fmt::Display for UtcInstant {
    /// The shortest form, so equal moments always give the same text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.nanos == 0 {
            return self.second.fmt(f);
        }
        let whole = self.second.to_string();
        let digits = format!("{:09}", self.nanos);
        write!(
            f,
            "{}.{}Z",
            whole.trim_end_matches('Z'),
            digits.trim_end_matches('0')
        )
    }
}

/// Start of a whole UTC hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UtcHour(UtcSecond);

impl UtcHour {
    /// The hour that contains the given second.
    pub fn floor(second: UtcSecond) -> Self {
        // The lower bound of the range is a whole hour, so this cannot leave it.
        Self(UtcSecond(second.0 - second.0.rem_euclid(SECONDS_PER_HOUR)))
    }

    pub fn start(self) -> UtcSecond {
        self.0
    }

    pub fn checked_add(self, hours: i64) -> Result<Self, TimeError> {
        let seconds = hours
            .checked_mul(SECONDS_PER_HOUR)
            .ok_or(TimeError::OutOfRange)?;
        self.0.checked_add(seconds).map(Self)
    }

    /// Signed number of hours from `earlier` to `self`.
    pub fn hours_since(self, earlier: Self) -> i64 {
        (self.0.0 - earlier.0.0) / SECONDS_PER_HOUR
    }

    /// `count` consecutive hours starting with this one.
    pub fn range(self, count: u32) -> Result<impl Iterator<Item = Self>, TimeError> {
        if count > 0 {
            self.checked_add(i64::from(count) - 1)?;
        }
        Ok((0..i64::from(count))
            .map(move |offset| Self(UtcSecond(self.0.0 + offset * SECONDS_PER_HOUR))))
    }
}

impl TryFrom<UtcSecond> for UtcHour {
    type Error = TimeError;

    fn try_from(second: UtcSecond) -> Result<Self, TimeError> {
        let hour = Self::floor(second);
        if hour.0 == second {
            Ok(hour)
        } else {
            Err(TimeError::NotWholeHour(second))
        }
    }
}

impl fmt::Display for UtcHour {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for UtcHour {
    type Err = TimeError;

    fn from_str(text: &str) -> Result<Self, TimeError> {
        text.parse::<UtcSecond>()?.try_into()
    }
}

serde_as_text!(UtcSecond, UtcInstant, UtcHour);

/// How far the clocks of a place are ahead of UTC, always the same. Everything is kept in
/// UTC, this only tells the dates and the hours of the day of the people there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcOffset {
    minutes: i32,
}

impl UtcOffset {
    pub const fn from_minutes(minutes: i32) -> Self {
        Self { minutes }
    }

    pub fn seconds(self) -> i64 {
        i64::from(self.minutes) * 60
    }

    /// Number of the local date.
    pub fn day(self, time: UtcSecond) -> i64 {
        (time.0 + self.seconds()).div_euclid(SECONDS_PER_DAY)
    }

    /// Since the local midnight.
    pub fn second_of_day(self, time: UtcSecond) -> i64 {
        (time.0 + self.seconds()).rem_euclid(SECONDS_PER_DAY)
    }

    /// The local date as YYYY-MM-DD, empty at the ends of the calendar.
    pub fn date(self, time: UtcSecond) -> String {
        let local = time.checked_add(self.seconds());
        let text = local.map(|local| local.to_string()).unwrap_or_default();
        text.get(..10).unwrap_or_default().to_owned()
    }
}

/// Non-empty time span `(start, end]` of a sum, mean or maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "(UtcSecond, UtcSecond)", into = "(UtcSecond, UtcSecond)")]
pub struct Interval {
    start: UtcSecond,
    end: UtcSecond,
}

impl TryFrom<(UtcSecond, UtcSecond)> for Interval {
    type Error = TimeError;

    fn try_from((start, end): (UtcSecond, UtcSecond)) -> Result<Self, TimeError> {
        Self::new(start, end)
    }
}

impl From<Interval> for (UtcSecond, UtcSecond) {
    fn from(interval: Interval) -> Self {
        (interval.start, interval.end)
    }
}

impl Interval {
    pub fn new(start: UtcSecond, end: UtcSecond) -> Result<Self, TimeError> {
        if start < end {
            Ok(Self { start, end })
        } else {
            Err(TimeError::EmptyInterval)
        }
    }

    /// For sources that label an interval with its end.
    pub fn ending_at(end: UtcSecond, duration_s: u32) -> Result<Self, TimeError> {
        Self::new(end.checked_add(-i64::from(duration_s))?, end)
    }

    pub fn hour(hour: UtcHour) -> Result<Self, TimeError> {
        Self::new(hour.start(), hour.start().checked_add(SECONDS_PER_HOUR)?)
    }

    pub fn start(self) -> UtcSecond {
        self.start
    }

    pub fn end(self) -> UtcSecond {
        self.end
    }

    pub fn duration_s(self) -> i64 {
        self.end.0 - self.start.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> UtcSecond {
        text.parse().unwrap()
    }

    fn hour(text: &str) -> UtcHour {
        at(text).try_into().unwrap()
    }

    #[test]
    fn text_round_trips() {
        for (text, unix) in [
            ("1970-01-01T00:00:00Z", 0),
            ("1969-12-31T23:59:59Z", -1),
            ("2026-12-29T00:00:00Z", 1_798_502_400),
            ("2028-02-29T12:34:56Z", 1_835_440_496),
            ("0000-01-01T00:00:00Z", MIN_UNIX),
            ("9999-12-31T23:59:59Z", MAX_UNIX),
        ] {
            assert_eq!(at(text).unix(), unix, "{text}");
            assert_eq!(UtcSecond::from_unix(unix).unwrap().to_string(), text);
        }
    }

    #[test]
    fn nanoseconds_are_exact_and_never_overflow() {
        for (text, nanos) in [
            ("2026-12-29T00:00:00.000000111Z", 1_798_502_400_000_000_111),
            ("1969-12-31T23:59:59.999999999Z", -1),
            ("1970-01-01T00:00:00Z", 0),
        ] {
            let time: UtcInstant = text.parse().unwrap();
            assert_eq!(time.unix_nanos(), Ok(nanos));
            assert_eq!(UtcInstant::from_unix_nanos(nanos), Ok(time));
        }
        for nanos in [i64::MIN, i64::MAX] {
            let time = UtcInstant::from_unix_nanos(nanos).unwrap();
            assert_eq!(time.unix_nanos(), Ok(nanos));
        }
        assert_eq!(
            UtcInstant::from(at("2262-04-12T00:00:00Z")).unix_nanos(),
            Err(TimeError::OutOfRange)
        );
    }

    #[test]
    fn other_timestamp_forms_are_rejected() {
        for text in [
            "",
            "2026-12-29",
            "2026-12-29T00:00:00",
            "2026-12-29T00:00:00z",
            "2026-12-29t00:00:00Z",
            "2026-12-29 00:00:00Z",
            "2026-12-29T00:00:00.0Z",
            "2026-12-29T00:00:00+00:00",
            "2026-12-29T06:00:00+06:00",
            " 2026-12-29T00:00:00Z",
            "2026-12-31T23:59:60Z",
            "2026-12-29T24:00:00Z",
            "2027-02-29T00:00:00Z",
            "2026-13-01T00:00:00Z",
            "+026-12-29T00:00:00Z",
            "２26-12-29T00:00:00Z",
        ] {
            assert_eq!(
                text.parse::<UtcSecond>(),
                Err(TimeError::Malformed(text.to_owned()))
            );
        }
    }

    #[test]
    fn exact_moments_keep_every_digit() {
        for (text, shortest) in [
            ("2026-12-30T10:00:00Z", "2026-12-30T10:00:00Z"),
            ("2026-12-30T10:00:00.000Z", "2026-12-30T10:00:00Z"),
            ("2026-12-30T10:00:00.7Z", "2026-12-30T10:00:00.7Z"),
            ("2026-12-30T10:00:00.700Z", "2026-12-30T10:00:00.7Z"),
            (
                "2026-12-30T10:00:00.000000001Z",
                "2026-12-30T10:00:00.000000001Z",
            ),
            (
                "1969-12-31T23:59:59.999999999Z",
                "1969-12-31T23:59:59.999999999Z",
            ),
            (
                "9999-12-31T23:59:59.999999999Z",
                "9999-12-31T23:59:59.999999999Z",
            ),
        ] {
            assert_eq!(text.parse::<UtcInstant>().unwrap().to_string(), shortest);
        }
        for text in [
            "2026-12-30T10:00:00.Z",
            "2026-12-30T10:00:00.5",
            "2026-12-30T10:00:00,5Z",
            "2026-12-30T10:00:00.0000000001Z",
            "2026-12-30T10:00:00.+5Z",
            "2026-12-30T10:00:00.5.5Z",
            "2026-12-30T10:00:00.5+06:00",
            "2026-12-31T23:59:60.5Z",
            ".5Z",
        ] {
            assert_eq!(
                text.parse::<UtcInstant>(),
                Err(TimeError::Malformed(text.to_owned()))
            );
        }
    }

    #[test]
    fn time_of_a_zone_becomes_utc() {
        for (text, utc) in [
            ("2026-12-31T22:10:01+06:00", "2026-12-31T16:10:01Z"),
            ("2027-01-01T05:59:59.5+06:00", "2026-12-31T23:59:59.5Z"),
            ("2026-12-31T22:10:01Z", "2026-12-31T22:10:01Z"),
            ("2026-12-31T22:10:01-00:30", "2026-12-31T22:40:01Z"),
        ] {
            let read = UtcInstant::from_rfc3339(text).unwrap();
            assert_eq!(read.to_string(), utc);
        }
        for text in [
            "",
            "2026-12-31T22:10:01",
            "2026-12-31",
            "2026-12-31T25:10:01+06:00",
        ] {
            let refused = Err(TimeError::Malformed(text.to_owned()));
            assert_eq!(UtcInstant::from_rfc3339(text), refused);
        }
        // Midnight of the first year is still in the year before.
        let early = UtcInstant::from_rfc3339("0000-01-01T00:00:00+06:00");
        assert_eq!(early, Err(TimeError::OutOfRange));
    }

    #[test]
    fn exact_moments_are_ordered_and_added() {
        let moment = |text: &str| text.parse::<UtcInstant>().unwrap();
        let first = moment("2026-12-30T22:07:57.761Z");
        let second = moment("2026-12-30T22:07:57.762Z");
        assert!(first < second && first > at("2026-12-30T22:07:57Z").into());
        assert_eq!(second.nanos_since(first), 1_000_000);
        assert_eq!(first.nanos_since(second), -1_000_000);
        assert_eq!(first.second(), second.second());
        assert_eq!(first.checked_add(Duration::from_millis(1)), Ok(second));
        assert_eq!(
            first.checked_add(Duration::from_millis(1239)),
            Ok(moment("2026-12-30T22:07:59Z"))
        );
        // Before the epoch the fraction still counts forwards.
        let before = moment("1969-12-31T23:59:59.75Z");
        assert_eq!(before, UtcInstant::from_unix(-1, 750_000_000).unwrap());
        assert_eq!(before.shifted(-1), Ok(moment("1969-12-31T23:59:58.75Z")));

        let last = moment("9999-12-31T23:59:59.999999999Z");
        for time in [Duration::from_nanos(1), Duration::MAX] {
            assert_eq!(last.checked_add(time), Err(TimeError::OutOfRange));
        }
        assert_eq!(last.shifted(1), Err(TimeError::OutOfRange));
        assert!(UtcInstant::from_unix(0, 1_000_000_000).is_err());
    }

    #[test]
    fn hours_across_midnight_are_not_lost() {
        for (first, last) in [
            ("2026-12-30T10:00:00Z", "2027-01-02T21:00:00Z"),
            ("2028-02-27T10:00:00Z", "2028-03-01T21:00:00Z"),
        ] {
            let hours: Vec<_> = hour(first).range(84).unwrap().collect();
            assert_eq!(hours.len(), 84);
            assert_eq!(hours[83].to_string(), last);
            for pair in hours.windows(2) {
                assert_eq!(pair[1].hours_since(pair[0]), 1);
                // Adjacent hourly intervals share a boundary, with no hole between them.
                assert_eq!(
                    Interval::hour(pair[0]).unwrap().end(),
                    Interval::hour(pair[1]).unwrap().start()
                );
            }
        }
    }

    #[test]
    fn midnight_end_label_belongs_to_previous_day() {
        let interval = Interval::ending_at(at("2027-01-01T00:00:00Z"), 3600).unwrap();
        assert_eq!(interval.start(), at("2026-12-31T23:00:00Z"));
        assert_eq!(
            interval,
            Interval::hour(hour("2026-12-31T23:00:00Z")).unwrap()
        );
        assert_eq!(interval.duration_s(), 3600);
    }

    #[test]
    fn floor_and_whole_hours() {
        assert_eq!(
            UtcHour::floor(at("2026-12-29T23:59:59Z")),
            hour("2026-12-29T23:00:00Z")
        );
        assert_eq!(
            UtcHour::floor(at("1969-12-31T23:59:59Z")),
            hour("1969-12-31T23:00:00Z")
        );
        let partial = at("2026-12-29T00:00:01Z");
        assert_eq!(
            UtcHour::try_from(partial),
            Err(TimeError::NotWholeHour(partial))
        );
        assert_eq!(
            hour("2026-12-29T00:00:00Z").hours_since(hour("2026-12-30T01:00:00Z")),
            -25
        );
    }

    #[test]
    fn overflow_is_an_error() {
        let last = hour("9999-12-31T23:00:00Z");
        assert_eq!(UtcSecond::from_unix(i64::MAX), Err(TimeError::OutOfRange));
        assert_eq!(UtcSecond::from_unix(i64::MIN), Err(TimeError::OutOfRange));
        assert_eq!(
            last.start().checked_add(i64::MAX),
            Err(TimeError::OutOfRange)
        );
        assert_eq!(last.checked_add(i64::MAX), Err(TimeError::OutOfRange));
        assert_eq!(last.checked_add(1), Err(TimeError::OutOfRange));
        assert_eq!(Interval::hour(last), Err(TimeError::OutOfRange));
        assert_eq!(last.range(1).unwrap().count(), 1);
        assert_eq!(last.range(0).unwrap().count(), 0);
        assert!(last.range(2).is_err());
    }

    #[test]
    fn empty_and_reversed_intervals_are_rejected() {
        let (a, b) = (at("2026-12-29T00:00:00Z"), at("2026-12-29T01:00:00Z"));
        assert_eq!(Interval::new(a, a), Err(TimeError::EmptyInterval));
        assert_eq!(Interval::new(b, a), Err(TimeError::EmptyInterval));
        assert_eq!(Interval::ending_at(a, 0), Err(TimeError::EmptyInterval));
    }

    #[test]
    fn local_dates_follow_the_offset() {
        let time: UtcSecond = "2026-12-31T18:15:00Z".parse().unwrap();
        let of = |minutes| {
            let local = UtcOffset::from_minutes(minutes);
            (local.date(time), local.second_of_day(time))
        };
        assert_eq!(of(360), ("2027-01-01".to_owned(), 900));
        assert_eq!(of(345), ("2027-01-01".to_owned(), 0));
        assert_eq!(of(344), ("2026-12-31".to_owned(), 86_340));
        assert_eq!(of(-300), ("2026-12-31".to_owned(), 13 * 3600 + 900));
        let day = |minutes| UtcOffset::from_minutes(minutes).day(time);
        assert_eq!(day(360), day(0) + 1);
        let last = UtcSecond::from_unix(MAX_UNIX).unwrap();
        assert_eq!(UtcOffset::from_minutes(1).date(last), "");
    }
}
