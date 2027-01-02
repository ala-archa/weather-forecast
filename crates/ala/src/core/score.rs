//! Errors of the forecasts against the measurements, always with the number of cases
//! that there should have been.

use std::collections::BTreeSet;

use crate::domain::{UtcHour, UtcOffset};

/// How far ahead a forecast looks. Leads counted from different times are not comparable
/// and never come into one group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Lead {
    /// Hours after the cutoff, that is the number of the frame.
    Frame(u32),
    /// Hours after the start of the only model run.
    Model(u32),
    /// Whole days of the archive of former runs, whose exact hours are not known.
    Day(u32),
}

impl Lead {
    pub fn axis(self) -> &'static str {
        match self {
            Self::Frame(_) => "frame",
            Self::Model(_) => "model",
            Self::Day(_) => "previous_day",
        }
    }

    /// Groups that the lead belongs to, by their first and last leads. The current hour
    /// and the reserve stay apart from the frames that are issued as a forecast.
    pub fn groups(self) -> Vec<(u32, u32)> {
        let (lead, ranges): (_, &[(u32, u32)]) = match self {
            Self::Day(day) => return vec![(day, day)],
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

/// Part of the day or of the year by the clock of the place.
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
    pub fn of(hour: UtcHour, local: UtcOffset) -> [Self; 3] {
        let part = match local.second_of_day(hour.start()) / 3600 {
            9..=16 => Self::Day,
            0..=5 | 21..=23 => Self::Night,
            _ => Self::Twilight,
        };
        let season = match local.date(hour.start()).get(5..7) {
            Some("03" | "04" | "05") => Self::Spring,
            Some("06" | "07" | "08") => Self::Summer,
            Some("09" | "10" | "11") => Self::Autumn,
            _ => Self::Winter,
        };
        [Self::All, part, season]
    }
}

/// One value that a method should have given, with that of the control for the same hour
/// of the same cutoff. Only what was there in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Case {
    pub target: UtcHour,
    pub forecast: Option<f64>,
    pub control: Option<f64>,
    pub truth: Option<f64>,
}

/// Which cases the errors are made of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SampleKind {
    /// All where the control has a value: it is what a user would get instead of a method
    /// that has none. The main one.
    Service,
    /// Only where both have a value. It flatters a method that fails in hard weather.
    Paired,
}

impl SampleKind {
    pub const ALL: [Self; 2] = [Self::Service, Self::Paired];

    pub fn name(self) -> &'static str {
        match self {
            Self::Service => "service",
            Self::Paired => "paired",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Score {
    pub planned: usize,
    pub truths: usize,
    pub forecasts: usize,
    pub controls: usize,
    /// Cases with errors.
    pub pairs: usize,
    /// How many of the pairs have got the value of the control instead.
    pub control_returns: usize,
    /// Different hours among the pairs. Many forecasts of an hour are one weather.
    pub targets: usize,
    /// Different local dates among the pairs.
    pub days: usize,
    /// Absent without pairs.
    pub errors: Option<Errors>,
    pub control_errors: Option<Errors>,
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

pub fn score<'a>(
    sample: SampleKind,
    cases: impl IntoIterator<Item = &'a Case>,
    local: UtcOffset,
) -> Score {
    let mut score = Score::default();
    let mut targets = BTreeSet::new();
    let (mut errors, mut control_errors) = (Vec::new(), Vec::new());
    for case in cases {
        score.planned += 1;
        score.truths += usize::from(case.truth.is_some());
        score.forecasts += usize::from(case.forecast.is_some());
        score.controls += usize::from(case.control.is_some());
        let (Some(control), Some(truth)) = (case.control, case.truth) else {
            continue;
        };
        let forecast = match (case.forecast, sample) {
            (Some(forecast), _) => forecast,
            (None, SampleKind::Service) => {
                score.control_returns += 1;
                control
            }
            (None, SampleKind::Paired) => continue,
        };
        errors.push(forecast - truth);
        control_errors.push(control - truth);
        targets.insert(case.target);
    }
    let local_day = |hour: &UtcHour| local.day(hour.start());
    score.pairs = errors.len();
    score.targets = targets.len();
    score.days = targets.iter().map(local_day).collect::<BTreeSet<_>>().len();
    score.errors = summary(&errors);
    score.control_errors = summary(&control_errors);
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

    const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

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
        // The first day of the archive of former runs is not the frame 24 either.
        let kinds = [
            Lead::Frame(24),
            Lead::Model(24),
            Lead::Day(1),
            Lead::Day(24),
        ];
        let keys = kinds.map(|lead| (lead.axis(), lead.groups()));
        assert_eq!(keys[2], ("previous_day", vec![(1, 1)]));
        let axes: BTreeSet<_> = keys.iter().map(|(axis, _)| axis).collect();
        assert_eq!(axes.len(), 3);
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
                Period::of(hour(&format!("2026-07-10T{utc}")), BISHKEK)[1],
                part,
                "{utc}"
            );
        }
        assert_eq!(
            Period::of(hour("2027-02-28T17"), BISHKEK),
            [All, Night, Winter]
        );
        assert_eq!(
            Period::of(hour("2027-02-28T18"), BISHKEK),
            [All, Night, Spring]
        );
        assert_eq!(Period::of(hour("2026-08-31T18"), BISHKEK)[2], Autumn);
        assert_eq!(Period::of(hour("2026-05-31T18"), BISHKEK)[2], Summer);
    }

    #[test]
    fn periods_and_days_follow_the_clock_of_another_place() {
        use Period::*;
        let kathmandu = UtcOffset::from_minutes(345);
        // 08:45, 09:45, 16:45, 20:45 and 23:45 there.
        for (utc, part) in [
            ("03", Twilight),
            ("04", Day),
            ("11", Day),
            ("15", Twilight),
            ("18", Night),
        ] {
            let found = Period::of(hour(&format!("2026-08-31T{utc}")), kathmandu);
            assert_eq!(found, [All, part, Summer], "{utc}");
        }
        assert_eq!(Period::of(hour("2026-08-31T19"), kathmandu)[2], Autumn);
        let west = UtcOffset::from_minutes(-300);
        assert_eq!(Period::of(hour("2026-09-01T04"), west)[2], Summer);

        let known = Some(1.0);
        let cases = ["2026-12-30T17", "2026-12-30T18"].map(|one| case(one, [known; 3]));
        let days = |local| score(SampleKind::Paired, &cases, local).days;
        assert_eq!([BISHKEK, kathmandu, west].map(days), [2, 1, 1]);
    }

    fn case(target: &str, [forecast, control, truth]: [Option<f64>; 3]) -> Case {
        Case {
            target: hour(target),
            forecast,
            control,
            truth,
        }
    }

    /// The example of the addendum for T12.
    #[test]
    fn missing_forecast_is_paid_for_by_the_control() {
        let cases = [
            case("2026-12-30T17", [Some(1.0), Some(2.0), Some(0.0)]),
            case("2026-12-30T18", [None, Some(4.0), Some(0.0)]),
        ];
        let of = |sample| {
            let one = score(sample, &cases, BISHKEK);
            let mae = |errors: Option<Errors>| errors.unwrap().mae;
            let errors = (mae(one.errors), mae(one.control_errors));
            (one.pairs, one.control_returns, errors)
        };
        assert_eq!(of(SampleKind::Service), (2, 1, (2.5, 3.0)));
        assert_eq!(of(SampleKind::Paired), (1, 0, (1.0, 2.0)));
    }

    #[test]
    fn what_is_missing_is_counted_and_never_replaced() {
        let known = Some(-5.0);
        let cases = [
            case("2026-12-30T17", [Some(-4.0), known, known]),
            // The same hour in a later forecast, and the next local day.
            case("2026-12-30T17", [Some(-8.0), known, known]),
            case("2026-12-30T18", [known, known, known]),
            // Without the control nothing can stand for it, not even in the service.
            case("2026-12-30T19", [None, None, known]),
            case("2026-12-30T19", [known, None, known]),
            case("2026-12-30T20", [known, known, None]),
        ];
        for sample in SampleKind::ALL {
            let found = score(sample, &cases, BISHKEK);
            let counts = (found.planned, found.truths, found.forecasts, found.controls);
            assert_eq!(counts, (6, 5, 5, 4));
            assert_eq!((found.pairs, found.targets, found.days), (3, 2, 2));
            assert_eq!(found.control_returns, 0);
            let errors = found.errors.unwrap();
            assert!((errors.mae - 4.0 / 3.0).abs() < 1e-12);
            assert!((errors.bias + 2.0 / 3.0).abs() < 1e-12);
            assert!((errors.p90 - 2.6).abs() < 1e-12);
            assert!((errors.rmse - (10.0_f64 / 3.0).sqrt()).abs() < 1e-12);
            assert_eq!(found.control_errors.unwrap().mae, 0.0);
            assert_eq!(score(sample, &cases[3..], BISHKEK).errors, None);
        }
    }
}
