//! Hours and spells of cold: which of them a forecast has missed and which it has made up.

use std::collections::BTreeMap;

use crate::domain::UtcHour;

/// In °C, the threshold itself is cold already.
pub const COLD_C: [f64; 3] = [0.0, -10.0, -15.0];

/// Measured cold hours in a row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spell {
    pub first: UtcHour,
    pub last: UtcHour,
    /// A warm hour was measured on both sides. Otherwise its real length is not known.
    pub is_complete: bool,
}

impl Spell {
    pub fn hours(&self) -> i64 {
        self.last.hours_since(self.first) + 1
    }
}

/// Spells of one place by its measurements only, in the order of time. An hour that is
/// not there is neither cold nor warm: it ends a spell and leaves it incomplete.
pub fn cold_spells(measured: &BTreeMap<UtcHour, f64>, limit: f64) -> Vec<Spell> {
    let is_warm = |hour: Option<UtcHour>| {
        let value = hour.and_then(|hour| measured.get(&hour));
        value.is_some_and(|value| *value > limit)
    };
    let mut rows: Vec<(UtcHour, UtcHour)> = Vec::new();
    for (&hour, _) in measured.iter().filter(|(_, value)| **value <= limit) {
        match rows.last_mut() {
            Some((_, last)) if hour.hours_since(*last) == 1 => *last = hour,
            _ => rows.push((hour, hour)),
        }
    }
    let spell = |(first, last): (UtcHour, UtcHour)| Spell {
        first,
        last,
        is_complete: is_warm(first.checked_add(-1).ok()) && is_warm(last.checked_add(1).ok()),
    };
    rows.into_iter().map(spell).collect()
}

/// A planned hour of one lead with what was forecast for it and measured in it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColdCase {
    pub target: UtcHour,
    pub forecast: Option<f64>,
    pub truth: Option<f64>,
}

/// What the forecasts of one lead make of the cold.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Risk {
    /// Hours with both a forecast and a measurement, all other numbers of hours but the
    /// next one are among them.
    pub pairs: usize,
    /// Cold hours that have no forecast, they are neither missed nor told.
    pub cold_unknown: usize,
    pub cold: usize,
    pub missed: usize,
    pub told: usize,
    /// Told, but it was warm.
    pub made_up: usize,
    /// Complete spells with a forecast for every hour, the numbers below are among them.
    pub spells: usize,
    /// Complete spells left out, because some hour has no forecast.
    pub spells_unknown: usize,
    /// Not a single hour was told.
    pub spells_missed: usize,
    /// The first hour was not told.
    pub starts_missed: usize,
    /// Hours from the start of a spell to the first told one, for the spells that were
    /// not missed as a whole.
    pub delays_h: Vec<i64>,
}

impl Risk {
    /// Among the cold hours. Unknown without them.
    pub fn missed_share(&self) -> Option<f64> {
        share(self.missed, self.cold)
    }

    /// Among the hours that were told to be cold.
    pub fn made_up_share(&self) -> Option<f64> {
        share(self.made_up, self.told)
    }
}

fn share(part: usize, all: usize) -> Option<f64> {
    (all > 0).then(|| part as f64 / all as f64)
}

/// Compares the forecasts of one lead, one for an hour, with the cold that was measured.
/// The spells come from all measurements of the place, so that a gap of the forecasts
/// cannot cut them.
pub fn cold_risk(cases: &[ColdCase], spells: &[Spell], limit: f64) -> Risk {
    let mut risk = Risk::default();
    let mut told = BTreeMap::new();
    for case in cases {
        let Some(truth) = case.truth else { continue };
        let is_cold = truth <= limit;
        let Some(forecast) = case.forecast else {
            risk.cold_unknown += usize::from(is_cold);
            continue;
        };
        let is_told = forecast <= limit;
        told.insert(case.target, is_told);
        risk.pairs += 1;
        risk.cold += usize::from(is_cold);
        risk.missed += usize::from(is_cold && !is_told);
        risk.told += usize::from(is_told);
        risk.made_up += usize::from(is_told && !is_cold);
    }
    for spell in spells.iter().filter(|spell| spell.is_complete) {
        let hours = told.range(spell.first..=spell.last);
        let hours: Vec<bool> = hours.map(|(_, is_told)| *is_told).collect();
        if hours.len() as i64 != spell.hours() {
            risk.spells_unknown += 1;
            continue;
        }
        risk.spells += 1;
        risk.starts_missed += usize::from(hours.first() == Some(&false));
        match (0..).zip(&hours).find(|(_, is_told)| **is_told) {
            Some((delay, _)) => risk.delays_h.push(delay),
            None => risk.spells_missed += 1,
        }
    }
    risk
}

#[cfg(test)]
mod tests {
    use super::*;

    const TRUTH: [Option<f64>; 6] = [
        Some(-9.0),
        Some(-10.0),
        Some(-11.0),
        Some(-9.0),
        Some(-12.0),
        Some(-9.0),
    ];
    const FORECAST: [f64; 6] = [-10.0, -9.0, -11.0, -9.0, -8.0, -9.0];

    /// Six hours over midnight and the end of a year.
    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-31T22:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn judged(truth: &[Option<f64>], forecast: &[Option<f64>]) -> (Vec<Spell>, Risk) {
        let hours = (0..).map(hour);
        let measured = hours.clone().zip(truth);
        let measured = measured.filter_map(|(hour, value)| Some((hour, (*value)?)));
        let spells = cold_spells(&measured.collect(), -10.0);
        let cases = hours.zip(truth.iter().zip(forecast));
        let cases: Vec<_> = cases
            .map(|(target, (truth, forecast))| ColdCase {
                target,
                forecast: *forecast,
                truth: *truth,
            })
            .collect();
        let risk = cold_risk(&cases, &spells, -10.0);
        (spells, risk)
    }

    #[test]
    fn t14_missed_and_made_up_cold() {
        let forecast = FORECAST.map(Some);
        let (spells, risk) = judged(&TRUTH, &forecast);
        let spell = |first, last| Spell {
            first: hour(first),
            last: hour(last),
            is_complete: true,
        };
        assert_eq!(spells, [spell(1, 2), spell(4, 4)]);
        let expected = Risk {
            pairs: 6,
            cold: 3,
            missed: 2,
            told: 2,
            made_up: 1,
            spells: 2,
            spells_missed: 1,
            starts_missed: 2,
            delays_h: vec![1],
            ..Risk::default()
        };
        assert_eq!(risk, expected);
        assert_eq!(risk.missed_share(), Some(2.0 / 3.0));
        assert_eq!(risk.made_up_share(), Some(0.5));
    }

    #[test]
    fn t14_lost_measurement_is_not_a_warm_hour() {
        let forecast = FORECAST.map(Some);
        for lost in [1, 2] {
            let mut truth = TRUTH;
            truth[lost] = None;
            let (spells, risk) = judged(&truth, &forecast);
            let complete = spells.iter().map(|spell| spell.is_complete);
            assert_eq!(complete.collect::<Vec<_>>(), [false, true], "{lost}");
            assert_eq!((risk.pairs, risk.cold, risk.spells), (5, 2, 1));
            // Nor is it made up where nothing was measured.
            assert_eq!(risk.made_up, 1);
        }
        // A gap within a spell does not join its parts.
        let truth = [Some(-9.0), Some(-11.0), None, Some(-11.0), Some(-9.0)];
        let (spells, _) = judged(&truth, &[None; 5]);
        assert_eq!(spells.len(), 2);
        assert!(spells.iter().all(|spell| !spell.is_complete));
        // Neither do the edges of the measurements complete it.
        let (spells, _) = judged(&[Some(-11.0), Some(-9.0), Some(-11.0)], &[None; 3]);
        assert!(spells.iter().all(|spell| !spell.is_complete));
    }

    #[test]
    fn spell_without_a_forecast_for_an_hour_is_left_out_as_a_whole() {
        let mut forecast = FORECAST.map(Some);
        forecast[2] = None;
        let (spells, risk) = judged(&TRUTH, &forecast);
        assert_eq!(spells.len(), 2);
        assert_eq!((risk.spells, risk.spells_unknown), (1, 1));
        assert_eq!((risk.spells_missed, risk.starts_missed), (1, 1));
        assert_eq!((risk.pairs, risk.cold, risk.cold_unknown), (5, 2, 1));
    }

    #[test]
    fn nothing_to_divide_by_is_no_share() {
        let warm = [Some(5.0); 6];
        let (spells, risk) = judged(&warm, &warm);
        assert_eq!((spells.len(), risk.pairs), (0, 6));
        assert_eq!((risk.missed_share(), risk.made_up_share()), (None, None));
    }
}
