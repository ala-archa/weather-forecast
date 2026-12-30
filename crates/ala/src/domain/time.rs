use std::fmt;
use std::str::FromStr;

use thiserror::Error;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use super::text::serde_as_text;

const SECONDS_PER_HOUR: i64 = 3600;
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

serde_as_text!(UtcSecond, UtcHour);

/// Non-empty time span `(start, end]` of a sum, mean or maximum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Interval {
    start: UtcSecond,
    end: UtcSecond,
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
}
