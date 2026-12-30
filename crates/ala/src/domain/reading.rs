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

    /// Quality code of the observation contract.
    pub fn qc(&self) -> &'static str {
        match self {
            Self::Valid(_) => "ok",
            Self::Suspect(_) => "suspect",
            Self::Missing(Gap::Absent) => "missing",
            Self::Missing(Gap::Invalid) => "invalid",
            Self::Missing(Gap::ClockUnknown) => "clock_unknown",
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
        let mut actual: Vec<_> = STATES.iter().map(Reading::qc).collect();
        expected.sort_unstable();
        actual.sort_unstable();
        assert_eq!(actual, expected);
    }
}
