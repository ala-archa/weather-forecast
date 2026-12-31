//! Errors of the forecasts against the measurements, always with the number of cases
//! that there should have been.

use std::collections::BTreeSet;

use crate::domain::{UtcHour, UtcSecond};

/// Bishkek has had no other time since 2005.
const LOCAL_S: i64 = 6 * 3600;

/// How far ahead a forecast looks. Leads counted from different times are not comparable
/// and never come into one group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lead {
    /// Hours after the cutoff, that is the number of the frame.
    Frame(u32),
    /// Hours after the start of the only model run.
    Model(u32),
}

impl Lead {
    pub fn axis(self) -> &'static str {
        match self {
            Self::Frame(_) => "frame",
            Self::Model(_) => "model",
        }
    }

    /// Groups that the lead belongs to, by their first and last leads. The current hour
    /// and the reserve stay apart from the frames that are issued as a forecast.
    pub fn groups(self) -> Vec<(u32, u32)> {
        let (lead, ranges): (_, &[(u32, u32)]) = match self {
            Self::Frame(lead) => (
                lead,
                &[
                    (0, 0),
                    (1, 71),
                    (1, 6),
                    (7, 24),
                    (25, 48),
                    (49, 71),
                    (72, 83),
                ],
            ),
            Self::Model(lead) => (lead, &[(1, 6), (7, 24), (25, 48), (49, 72), (73, 96)]),
        };
        let around = |(first, last): &(u32, u32)| (*first..=*last).contains(&lead);
        ranges.iter().copied().filter(around).collect()
    }
}

/// Part of the day or of the year in Bishkek.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Period {
    All,
    /// From 09:00 to 16:59.
    Day,
    /// From 21:00 to 05:59.
    Night,
    /// Between the day and the night.
    Twilight,
    Winter,
    Spring,
    Summer,
    Autumn,
}

impl Period {
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::Day => "day",
            Self::Night => "night",
            Self::Twilight => "other_hours",
            Self::Winter => "winter",
            Self::Spring => "spring",
            Self::Summer => "summer",
            Self::Autumn => "autumn",
        }
    }

    /// All periods that an hour belongs to.
    pub fn of(hour: UtcHour) -> [Self; 3] {
        let local = hour.start().unix() + LOCAL_S;
        let part = match local.rem_euclid(86_400) / 3600 {
            9..=16 => Self::Day,
            0..=5 | 21..=23 => Self::Night,
            _ => Self::Twilight,
        };
        let date = UtcSecond::from_unix(local).map(|local| local.to_string());
        let season = match date.as_deref().unwrap_or_default().get(5..7) {
            Some("03" | "04" | "05") => Self::Spring,
            Some("06" | "07" | "08") => Self::Summer,
            Some("09" | "10" | "11") => Self::Autumn,
            _ => Self::Winter,
        };
        [Self::All, part, season]
    }
}

/// One value that a method should have given.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Case {
    pub target: UtcHour,
    pub forecast: Option<f64>,
    pub truth: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Score {
    pub planned: usize,
    pub truths: usize,
    pub forecasts: usize,
    pub pairs: usize,
    /// Different hours among the pairs. Many forecasts of an hour are one weather.
    pub targets: usize,
    /// Different local dates among the pairs.
    pub days: usize,
    /// Absent without pairs.
    pub errors: Option<Errors>,
}

/// Of the forecast minus the measurement.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Errors {
    pub mae: f64,
    pub bias: f64,
    /// Not exceeded by 90 % of the absolute errors, linear between two of them.
    pub p90: f64,
    pub rmse: f64,
}

pub fn score<'a>(cases: impl IntoIterator<Item = &'a Case>) -> Score {
    let mut score = Score::default();
    let mut targets = BTreeSet::new();
    let mut errors = Vec::new();
    for case in cases {
        score.planned += 1;
        score.truths += usize::from(case.truth.is_some());
        score.forecasts += usize::from(case.forecast.is_some());
        if let (Some(forecast), Some(truth)) = (case.forecast, case.truth) {
            errors.push(forecast - truth);
            targets.insert(case.target);
        }
    }
    let local_day = |hour: &UtcHour| (hour.start().unix() + LOCAL_S).div_euclid(86_400);
    score.pairs = errors.len();
    score.targets = targets.len();
    score.days = targets.iter().map(local_day).collect::<BTreeSet<_>>().len();
    score.errors = summary(&errors);
    score
}

fn summary(errors: &[f64]) -> Option<Errors> {
    let mut sizes: Vec<f64> = errors.iter().map(|error| error.abs()).collect();
    sizes.sort_unstable_by(f64::total_cmp);
    let count = sizes.len() as f64;
    let place = 0.9 * (count - 1.0);
    let at = |place: f64| sizes.get(place as usize).copied();
    let (low, high) = (at(place.floor())?, at(place.ceil())?);
    Some(Errors {
        mae: sizes.iter().sum::<f64>() / count,
        bias: errors.iter().sum::<f64>() / count,
        p90: low + (high - low) * place.fract(),
        rmse: (errors.iter().map(|error| error * error).sum::<f64>() / count).sqrt(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(text: &str) -> UtcHour {
        format!("{text}:00:00Z").parse().unwrap()
    }

    #[test]
    fn leads_of_different_kinds_and_the_reserve_stay_apart() {
        let frame = |lead| Lead::Frame(lead).groups();
        assert_eq!(frame(0), [(0, 0)]);
        assert_eq!(frame(1), [(1, 71), (1, 6)]);
        assert_eq!(frame(24), [(1, 71), (7, 24)]);
        assert_eq!(frame(71), [(1, 71), (49, 71)]);
        assert_eq!(frame(72), [(72, 83)]);
        assert_eq!(frame(84), []);
        assert_eq!(Lead::Model(72).groups(), [(49, 72)]);
        assert_ne!(Lead::Model(24), Lead::Frame(24));
        assert_ne!(Lead::Model(24).axis(), Lead::Frame(24).axis());
    }

    #[test]
    fn periods_follow_the_clock_of_bishkek() {
        use Period::*;
        // 09:00, 16:00, 17:00, 21:00, 05:00 and 06:00 there.
        for (utc, part) in [
            ("03", Day),
            ("10", Day),
            ("11", Twilight),
            ("15", Night),
            ("23", Night),
            ("00", Twilight),
        ] {
            assert_eq!(
                Period::of(hour(&format!("2026-07-10T{utc}")))[1],
                part,
                "{utc}"
            );
        }
        assert_eq!(Period::of(hour("2027-02-28T17")), [All, Night, Winter]);
        assert_eq!(Period::of(hour("2027-02-28T18")), [All, Night, Spring]);
        assert_eq!(Period::of(hour("2026-08-31T18"))[2], Autumn);
        assert_eq!(Period::of(hour("2026-05-31T18"))[2], Summer);
    }

    #[test]
    fn what_is_missing_is_counted_and_never_replaced() {
        let case = |target, forecast, truth| Case {
            target: hour(target),
            forecast,
            truth,
        };
        let cases = [
            case("2026-12-30T17", Some(-4.0), Some(-5.0)),
            // The same hour in a later forecast, and the next local day.
            case("2026-12-30T17", Some(-8.0), Some(-5.0)),
            case("2026-12-30T18", Some(-5.0), Some(-5.0)),
            case("2026-12-30T19", None, Some(-5.0)),
            case("2026-12-30T20", Some(-5.0), None),
        ];
        let found = score(&cases);
        assert_eq!((found.planned, found.truths, found.forecasts), (5, 4, 4));
        assert_eq!((found.pairs, found.targets, found.days), (3, 2, 2));
        let errors = found.errors.unwrap();
        assert!((errors.mae - 4.0 / 3.0).abs() < 1e-12);
        assert!((errors.bias + 2.0 / 3.0).abs() < 1e-12);
        assert!((errors.p90 - 2.6).abs() < 1e-12);
        assert!((errors.rmse - (10.0_f64 / 3.0).sqrt()).abs() < 1e-12);
        assert_eq!(score(&cases[3..]).errors, None);
    }
}
