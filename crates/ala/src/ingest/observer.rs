//! What an observer tells about thunderstorms, and about precipitation in the cold, by
//! the codes of the weather in the report.
//!
//! None of it joins the votes for wind, cold and rain, and all of it is about the station
//! itself. Nothing follows for the hut or the ridge, and no ice either.

use super::truth::Truth;
use super::wis2::{Precipitation, WeatherReport};
use crate::core::{at_least, is_freezing};
use crate::domain::{Interval, UtcSecond};

/// Changes together with the meaning of the codes.
pub const OBSERVER_VERSION: &str = "observer-1";

const STEP_S: i64 = 3 * 3600;
/// Thunderstorm in the past weather, table 4561 of WMO.
const PAST_STORM: u8 = 9;

/// Codes of the weather in one report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WeatherCodes {
    /// Of table 4677, several when the source does not tell them apart. None when there
    /// was nothing worth a group. `None` when nothing is known.
    pub present: Option<Vec<u8>>,
    /// Both codes of the period before the report. None when there was nothing worth a
    /// group.
    pub past: Vec<Option<u8>>,
}

impl WeatherCodes {
    const UNKNOWN: [Option<u8>; 2] = [None; 2];

    /// Out of iX and the group 7wwW₁W₂ of a manned station. Without the group only iX=2
    /// says that there was nothing to report.
    pub fn of_synop(ix: Option<u8>, group: &str) -> Self {
        let digits = group.strip_prefix('7').filter(|rest| rest.len() == 4);
        match (ix, digits) {
            (Some(1), Some(digits)) => {
                let code = |place: std::ops::Range<usize>| digits.get(place)?.parse().ok();
                Self {
                    present: code(0..2).map(|one| vec![one]),
                    past: vec![code(2..3), code(3..4)],
                }
            }
            (Some(2), None) if group.is_empty() => Self {
                present: Some(Vec::new()),
                past: Vec::new(),
            },
            _ => Self {
                present: None,
                past: Self::UNKNOWN.to_vec(),
            },
        }
    }

    /// The precipitation of the present weather. Unknown for codes that are not in the
    /// dictionary of the station.
    pub fn precipitation(&self) -> Option<Precipitation> {
        let codes = self.present.as_ref()?;
        let mut found = codes.iter().map(|&code| Precipitation::of_code(code));
        let first = found.next().unwrap_or(Some(Precipitation::None))?;
        found.all(|other| other == Some(first)).then_some(first)
    }
}

impl From<&WeatherReport> for WeatherCodes {
    /// WIS2 does not give iX, so silence is unknown here.
    fn from(report: &WeatherReport) -> Self {
        let past = report.past.iter();
        Self {
            present: report.present.usable().map(|one| one.codes.to_vec()),
            past: past.map(|one| one.usable().map(|one| one.code)).collect(),
        }
    }
}

/// What counts as a thunderstorm. Each has its own answers and its own gaps, so their
/// shares have different denominators.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StormRule {
    /// At the time of the report.
    Now,
    /// Or within the hour before it.
    Recent,
    /// Or some time in the period of the past weather.
    Past,
}

impl StormRule {
    pub const ALL: [Self; 3] = [Self::Now, Self::Recent, Self::Past];

    pub fn name(self) -> &'static str {
        match self {
            Self::Now => "now",
            Self::Recent => "recent",
            Self::Past => "past",
        }
    }

    fn has(self, code: u8) -> bool {
        match code {
            17 | 95..=99 => true,
            29 | 91..=94 => self != Self::Now,
            _ => false,
        }
    }

    /// Whether the report tells of a thunderstorm, `None` when it does not say.
    pub fn answer(self, codes: &WeatherCodes) -> Option<bool> {
        let present = codes.present.as_ref().and_then(|codes| {
            let storms = codes.iter().filter(|&&code| self.has(code)).count();
            match storms {
                0 => Some(false),
                _ => (storms == codes.len()).then_some(true),
            }
        });
        if self != Self::Past {
            return present;
        }
        let past = codes.past.iter();
        let past = past.map(|code| code.map(|code| code == PAST_STORM));
        at_least(1, &past.chain([present]).collect::<Vec<_>>())
    }
}

/// Precipitation at the time of a report that is not above 0 °C. Recent precipitation
/// and the past weather are not at its time. Unknown when a part of the pair is.
pub fn is_cold_and_wet(
    precipitation: Option<Precipitation>,
    temperature: Option<f64>,
) -> Option<bool> {
    let (precipitation, temperature) = (precipitation?, temperature?);
    Some(precipitation == Precipitation::Now && is_freezing(temperature))
}

/// The answer of every report of Ala-Archa in the window, three hours apart, without its
/// start and with its end. Nothing when it does not consist of whole steps.
///
/// Together they answer for the window by `core::at_least`.
pub fn cold_and_wet_marks(
    window: Interval,
    reports: &[WeatherReport],
    temperatures: &[Truth],
) -> Option<Vec<(UtcSecond, Option<bool>)>> {
    if window.start().unix() % STEP_S != 0 || window.duration_s() % STEP_S != 0 {
        return None;
    }
    let mark = |number: i64| {
        let time = window.start().checked_add(number * STEP_S).ok()?;
        let report = reports.iter().find(|one| one.observed_at == time.into());
        let precipitation = report.and_then(|one| WeatherCodes::from(one).precipitation());
        let mut found = temperatures.iter().filter(|one| one.until == time.into());
        let temperature = found.next().filter(|_| found.next().is_none());
        // Of the report itself, not of a time near it.
        let temperature = temperature
            .filter(|one| one.observed_at == Some(time.into()))
            .and_then(|one| one.value.ok());
        Some((time, is_cold_and_wet(precipitation, temperature)))
    };
    (1..=window.duration_s() / STEP_S).map(mark).collect()
}

/// The sign of a thunderstorm in a forecast. It is neither a code of an observer nor a
/// probability.
#[derive(Debug, Clone, PartialEq)]
pub struct StormSignal<S> {
    /// All that two forecasts must have in common: the model, the field and the way it
    /// is asked for.
    pub source: S,
    pub window: Interval,
    /// In the parts of the window, `None` for a gap.
    pub parts: Vec<Option<bool>>,
}

/// Whether the later forecast has taken the thunderstorm of the earlier one back.
/// Unknown when they are not comparable or the later one has a gap instead of an answer.
///
/// A signal that has moved to another part of the window is still there. Ask about the
/// part itself to see that it has left it.
pub fn is_called_off<S: PartialEq>(
    earlier: &StormSignal<S>,
    later: &StormSignal<S>,
) -> Option<bool> {
    let is_same = earlier.source == later.source
        && earlier.window == later.window
        && earlier.parts.len() == later.parts.len()
        && !later.parts.is_empty();
    if !is_same {
        return None;
    }
    let was = at_least(1, &earlier.parts)?;
    Some(was && !at_least(1, &later.parts)?)
}
