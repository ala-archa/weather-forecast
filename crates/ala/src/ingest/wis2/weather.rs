//! The weather of the reports of Ala-Archa: codes of the present and of the past weather
//! and amounts of water, as they were known at a cutoff.
//!
//! The node gives the words of a code table instead of the code. It does not tell why a
//! report has no weather: nothing to report and nobody has looked are the same silence,
//! so silence is never a dry time.

use std::collections::BTreeMap;

use super::{Amount, PRECIPITATION, WIS2, precipitation};
use crate::domain::{Gap, Quality, Reading, StationSeries, UtcHour, UtcInstant};
use crate::ingest::label::LabelError;
use crate::store::{KnownSample, KnownSeries};

/// Changes together with the words and their meaning.
pub const WEATHER_VERSION: &str = "wis2-weather-1";

const ALA_ARCHA: &str = "0-417-0-38486";
const PRESENT: &str = "present_weather";
const PAST: [&str; 2] = ["past_weather1", "past_weather2"];
const CODES: &str = "CODE TABLE";
const HOUR_S: i64 = 3600;

/// When the station has had precipitation, as the present weather tells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Precipitation {
    Now,
    /// Within the hour before the report, but not at its time.
    Recent,
    /// Neither of them.
    None,
}

impl Precipitation {
    /// Of a code of table 4677 that the station has used.
    pub fn of_code(code: u8) -> Option<Self> {
        let words = PRESENT_WORDS.iter().find(|one| one.codes.contains(&code));
        words.map(|one| one.precipitation)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PresentWeather {
    /// All codes of WMO table 4677 with these words. The strength of rain or snow is lost
    /// when there are several of them.
    pub codes: &'static [u8],
    pub precipitation: Precipitation,
}

/// Why the past weather belongs to its period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodReason {
    /// The node tells the same.
    Told,
    /// The node tells one hour or nothing. The rule of WMO is six hours at 00, 06, 12
    /// and 18 UTC and three hours at 03, 09, 15 and 21 UTC, and the program that turns
    /// the reports into BUFR writes just that.
    HourOfReport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PastWeather {
    /// Of WMO table 4561.
    pub code: u8,
    pub is_wet: bool,
    /// Where the period begins, it ends with the report. When exactly within it the
    /// weather was is not known.
    pub since: UtcInstant,
    pub reason: PeriodReason,
    /// The beginning as the node tells it.
    pub told_since: Option<UtcInstant>,
}

/// One report. Whatever it does not say is unknown.
#[derive(Debug, Clone, PartialEq)]
pub struct WeatherReport {
    pub observed_at: UtcInstant,
    /// A gap is `Absent` without the group and `Invalid` with words that are not in the
    /// dictionary.
    pub present: Reading<PresentWeather>,
    pub past: [Reading<PastWeather>; 2],
    /// By the beginning of the sum. Empty when nobody has measured, or has not told how
    /// much: the node does not tell these two apart.
    pub amounts: Vec<(Option<UtcInstant>, Reading<Amount>)>,
    /// The last one that has changed anything in the report.
    pub revision: i64,
    /// When the last change was available.
    pub ready_at: UtcInstant,
}

struct Words {
    text: &'static str,
    codes: &'static [u8],
    precipitation: Precipitation,
}

const fn words(text: &'static str, codes: &'static [u8], precipitation: Precipitation) -> Words {
    Words {
        text,
        codes,
        precipitation,
    }
}

/// The codes that the station has used from 2025 to 2026, in the words of BUFR table
/// 0 20 003. Observers use only codes below 100: "SNOW" of an automatic station may
/// mean another time.
const PRESENT_WORDS: &[Words] = &[
    words(
        "CLOUD DEVELOPMENT NOT OBSERVED OR NOT OBSERVABLE",
        &[0],
        Precipitation::None,
    ),
    words(
        "STATE OF SKY ON THE WHOLE UNCHANGED",
        &[2],
        Precipitation::None,
    ),
    words("RAIN (NOT FREEZING)", &[21], Precipitation::Recent),
    words("SNOW", &[22], Precipitation::Recent),
    words("SHOWER(S) OF RAIN", &[25], Precipitation::Recent),
    words(
        "SHOWER(S) OF SNOW, OR OF RAIN AND SNOW",
        &[26],
        Precipitation::Recent,
    ),
    words(
        "RAIN, NOT FREEZING, CONTINUOUS",
        &[61, 63, 65],
        Precipitation::Now,
    ),
    words(
        "CONTINUOUS FALL OF SNOWFLAKES",
        &[71, 73, 75],
        Precipitation::Now,
    ),
    words(
        "SNOW GRAINS (WITH OR WITHOUT FOG)",
        &[77],
        Precipitation::Now,
    ),
    words("RAIN SHOWER(S), SLIGHT", &[80], Precipitation::Now),
    words(
        "RAIN SHOWER(S), MODERATE OR HEAVY",
        &[81],
        Precipitation::Now,
    ),
    words(
        "SHOWER(S) OF RAIN AND SNOW MIXED, SLIGHT",
        &[83],
        Precipitation::Now,
    ),
    words("SNOW SHOWER(S), SLIGHT", &[85], Precipitation::Now),
    words(
        "THUNDERSTORM, SLIGHT OR MODERATE, WITHOUT HAIL, BUT WITH RAIN AND/OR SNOW AT TIME \
         OF OBSERVATION",
        &[95],
        Precipitation::Now,
    ),
];

/// Codes from 0 to 9 in the words of BUFR table 0 20 004.
const PAST_WORDS: [&str; 10] = [
    "CLOUD COVERING 1/2 OR LESS OF THE SKY THROUGHOUT THE APPROPRIATE PERIOD",
    "CLOUD COVERING MORE THAN 1/2 OF THE SKY DURING PART OF THE APPROPRIATE PERIOD AND \
     COVERING 1/2 OR LESS DURING PART OF THE PERIOD",
    "CLOUD COVERING MORE THAN 1/2 OF THE SKY THROUGHOUT THE APPROPRIATE PERIOD",
    "SANDSTORM, DUSTSTORM OR BLOWING SNOW",
    "FOG OR ICE FOG OR THICK HAZE",
    "DRIZZLE",
    "RAIN",
    "SNOW, OR RAIN AND SNOW MIXED",
    "SHOWER(S)",
    "THUNDERSTORM(S) WITH OR WITHOUT PRECIPITATION",
];
/// A thunderstorm may have been dry.
const WET: std::ops::RangeInclusive<u8> = 5..=8;

/// Everything that the observers of Ala-Archa have reported about the weather, in the
/// order of time. Takes what was known at the cutoff, so nothing older than the last
/// revision of a part comes back.
///
/// Only this station: which of the others are automatic was not checked.
pub fn weather_reports(
    cutoff: UtcHour,
    known: &KnownSeries,
) -> Result<Vec<WeatherReport>, LabelError> {
    let mut reports = BTreeMap::<UtcInstant, Vec<(&StationSeries, &KnownSample)>>::new();
    for (series, samples) in known {
        if series.source.to_string() != WIS2 || series.channel != ALA_ARCHA {
            continue;
        }
        for one in samples {
            if one.ready_at > cutoff.start().into() {
                return Err(LabelError::AfterCutoff);
            }
            let report = reports.entry(one.sample.observed_at).or_default();
            report.push((series, one));
        }
    }
    let reports = reports.into_iter();
    Ok(reports
        .filter_map(|(observed_at, parts)| report(observed_at, &parts))
        .collect())
}

fn report(
    observed_at: UtcInstant,
    parts: &[(&StationSeries, &KnownSample)],
) -> Option<WeatherReport> {
    let mut amounts: Vec<_> = parts
        .iter()
        .filter(|(series, one)| series.field == PRECIPITATION && one.sample.qc != Quality::Missing)
        .filter_map(|(series, one)| Some((one.sample.since, precipitation(series, &one.sample)?)))
        .collect();
    amounts.sort_by_key(|(since, _)| *since);
    Some(WeatherReport {
        observed_at,
        present: match told(parts, PRESENT) {
            Ok((text, _)) => PRESENT_WORDS.iter().find(|one| one.text == text).map_or(
                Reading::Missing(Gap::Invalid),
                |one| {
                    Reading::Valid(PresentWeather {
                        codes: one.codes,
                        precipitation: one.precipitation,
                    })
                },
            ),
            Err(gap) => Reading::Missing(gap),
        },
        past: PAST.map(|field| match told(parts, field) {
            Ok((text, since)) => past(observed_at, text, since)
                .map_or(Reading::Missing(Gap::Invalid), Reading::Valid),
            Err(gap) => Reading::Missing(gap),
        }),
        amounts,
        revision: parts.iter().map(|(_, one)| one.revision).max()?,
        ready_at: parts.iter().map(|(_, one)| one.ready_at).max()?,
    })
}

/// The words of a code and the beginning of its period. Two different ones in a report
/// are a conflict that nobody can solve here.
fn told<'a>(
    parts: &[(&StationSeries, &'a KnownSample)],
    field: &str,
) -> Result<(&'a str, Option<UtcInstant>), Gap> {
    let mut found = parts
        .iter()
        .filter(|(series, one)| series.field == field && one.sample.qc != Quality::Missing)
        .map(|(series, one)| {
            let is_good = series.unit == CODES && one.sample.qc == Quality::Ok;
            let text = one.sample.text.as_deref().filter(|_| is_good);
            Ok((text.ok_or(Gap::Invalid)?, one.sample.since))
        });
    let first = found.next().ok_or(Gap::Absent)??;
    if found.all(|other| other == Ok(first)) {
        Ok(first)
    } else {
        Err(Gap::Invalid)
    }
}

fn past(
    observed_at: UtcInstant,
    text: &str,
    told_since: Option<UtcInstant>,
) -> Option<PastWeather> {
    let code = PAST_WORDS.iter().position(|one| *one == text)?;
    let code = u8::try_from(code).ok()?;
    let time = observed_at.second();
    if UtcInstant::from(time) != observed_at {
        return None;
    }
    let length_s = match time.unix() {
        unix if unix % (6 * HOUR_S) == 0 => 6 * HOUR_S,
        unix if unix % (3 * HOUR_S) == 0 => 3 * HOUR_S,
        _ => return None,
    };
    let since = observed_at.shifted(-length_s).ok()?;
    let one_hour = observed_at.shifted(-HOUR_S).ok()?;
    let reason = match told_since {
        Some(told) if told == since => PeriodReason::Told,
        None => PeriodReason::HourOfReport,
        Some(told) if told == one_hour => PeriodReason::HourOfReport,
        // Another station or another program, the rule may not hold.
        Some(_) => return None,
    };
    Some(PastWeather {
        code,
        is_wet: WET.contains(&code),
        since,
        reason,
        told_since,
    })
}
