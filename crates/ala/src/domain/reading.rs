use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use super::text::serde_as_text;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} is not a quality code")]
pub struct QualityError(String);

/// Quality of a record, in the codes of the observation contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Quality {
    Ok,
    Suspect,
    Invalid,
    Missing,
    ClockUnknown,
}

impl Quality {
    pub const ALL: [Self; 5] = [
        Self::Ok,
        Self::Suspect,
        Self::Invalid,
        Self::Missing,
        Self::ClockUnknown,
    ];
}

impl fmt::Display for Quality {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Ok => "ok",
            Self::Suspect => "suspect",
            Self::Invalid => "invalid",
            Self::Missing => "missing",
            Self::ClockUnknown => "clock_unknown",
        })
    }
}

impl FromStr for Quality {
    type Err = QualityError;

    fn from_str(text: &str) -> Result<Self, QualityError> {
        Self::ALL
            .into_iter()
            .find(|quality| quality.to_string() == text)
            .ok_or_else(|| QualityError(text.to_owned()))
    }
}

serde_as_text!(Quality);

/// Why there is no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gap {
    /// The source did not provide the value.
    Absent,
    /// The value was received but cannot be interpreted.
    Invalid,
    /// The time of the measurement is not known.
    ClockUnknown,
}

/// A value together with its quality state.
///
/// A gap is never a zero, so there is deliberately no way to substitute a default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reading<T> {
    Valid(T),
    /// Kept for diagnostics only.
    Suspect(T),
    Missing(Gap),
}

impl<T> Reading<T> {
    /// The value, if it may take part in a calculation.
    pub fn usable(&self) -> Option<&T> {
        match self {
            Self::Valid(value) => Some(value),
            Self::Suspect(_) | Self::Missing(_) => None,
        }
    }

    pub fn qc(&self) -> Quality {
        match self {
            Self::Valid(_) => Quality::Ok,
            Self::Suspect(_) => Quality::Suspect,
            Self::Missing(Gap::Absent) => Quality::Missing,
            Self::Missing(Gap::Invalid) => Quality::Invalid,
            Self::Missing(Gap::ClockUnknown) => Quality::ClockUnknown,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATES: [Reading<f64>; 5] = [
        Reading::Valid(0.0),
        Reading::Suspect(0.0),
        Reading::Missing(Gap::Absent),
        Reading::Missing(Gap::Invalid),
        Reading::Missing(Gap::ClockUnknown),
    ];

    #[test]
    fn only_valid_values_are_usable() {
        assert_eq!(STATES[0].usable(), Some(&0.0));
        for state in &STATES[1..] {
            assert_eq!(state.usable(), None, "{state:?}");
        }
    }

    #[test]
    fn codes_match_the_observation_contract() {
        let schema = include_str!("../../../../contracts/observations.schema.json");
        let (_, qc) = schema.split_once("\"qc\": {").unwrap();
        let (_, codes) = qc.split_once('[').unwrap();
        let (codes, _) = codes.split_once(']').unwrap();
        let mut expected: Vec<_> = codes
            .split(',')
            .map(|code| code.trim().trim_matches('"'))
            .collect();
        let mut actual: Vec<_> = STATES.iter().map(|state| state.qc().to_string()).collect();
        expected.sort_unstable();
        actual.sort_unstable();
        assert_eq!(actual, expected);
        for quality in Quality::ALL {
            assert_eq!(quality.to_string().parse(), Ok(quality));
        }
        assert!("OK".parse::<Quality>().is_err());
    }
}
