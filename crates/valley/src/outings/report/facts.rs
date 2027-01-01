//! What was measured in the hours of the forecasts: the wind at Adygene, the cold at the hut.

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fmt::Write as _;

use ala::config::{Loaded, ValleySettings};
use ala::core::{EventLimits, at_least};
use ala::domain::{Interval, UtcHour, UtcInstant, UtcSecond};
use ala::ingest::isoc::{ADYGENE, ISOC, STREAMS, WindHour, wind_hour, wind_window};
use ala::ingest::{
    ColdStep, ControlPoint, Fact, LabelError, Truth, cold_fact, label_window, temperatures,
    wind_fact,
};
use ala::store::{Archive, Stations};

use super::super::evening::{COLD_PLACE, WIND_PLACE};
use super::{cell, outcome};

/// Bishkek has had no other time since 2005.
pub const LOCAL_H: i64 = 6;
const HOUR_S: i64 = 3600;
/// Hours in which the wind and the cold come together.
const BLOCK_H: i64 = 3;
const MAIN_H: i64 = 12;
/// Two definitions of the cold. They are never one series, the first one is the main.
pub const STEPS: [(ColdStep, &str); 2] = [(ColdStep::ThreeHours, "3h"), (ColdStep::Hour, "1h")];
/// The main one.
pub const STEP: ColdStep = STEPS[0].0;

/// Of a part of an outing. A part with another length has facts of its own.
pub struct Facts {
    pub wind: Fact,
    /// By the definition.
    cold: [Fact; 2],
    /// The wind and the cold of every three hours.
    blocks: Vec<(Fact, [Fact; 2])>,
    /// When the first of the used measurements may have been made at the earliest.
    pub first_seen: Option<UtcInstant>,
}

impl Facts {
    fn of(
        hours: Interval,
        winds: &[WindHour],
        truths: &[Truth],
        limits: EventLimits,
    ) -> Option<Self> {
        let cold = |hours| {
            let [first, second] = STEPS.map(|(step, _)| cold_fact(hours, step, truths, limits));
            Some([first?, second?])
        };
        let edge = |number: i64| hours.start().checked_add(number * BLOCK_H * HOUR_S).ok();
        let blocks = (0..hours.duration_s() / (BLOCK_H * HOUR_S)).map(|number| {
            let block = Interval::new(edge(number)?, edge(number + 1)?).ok()?;
            Some((wind_fact(block, winds, limits)?, cold(block)?))
        });
        let wind = wind_fact(hours, winds, limits)?;
        let times = UtcInstant::from(hours.start())..=UtcInstant::from(hours.end());
        let used = truths.iter().filter(|one| times.contains(&one.until));
        let seen = used.filter_map(|one| one.value.ok().and(one.observed_at));
        // The time of a message within its hour is not kept.
        let windy = winds.iter().filter(|one| one.messages > 0);
        let windy = windy.filter_map(|one| {
            let start = one.end.checked_add(-1).ok()?.start();
            (hours.start() <= start && start < hours.end()).then_some(start.into())
        });
        Some(Self {
            wind,
            cold: cold(hours)?,
            blocks: blocks.collect::<Option<_>>()?,
            first_seen: seen.chain(windy).min(),
        })
    }

    pub fn cold(&self, step: ColdStep) -> &Fact {
        let [first, second] = &self.cold;
        if step == STEP { first } else { second }
    }

    /// Whether an event has happened, and whether nothing is absent that it depends on.
    pub fn about(&self, event: &str, step: ColdStep) -> (Option<bool>, bool) {
        let (wind, cold) = (&self.wind, self.cold(step));
        let factors = [wind.outcome(), cold.outcome()];
        let truth = match event {
            "wind" => return (wind.outcome(), wind.is_complete),
            "cold" => return (cold.outcome(), cold.is_complete),
            "wind_or_cold" => at_least(1, &factors),
            "wind_and_cold" => at_least(2, &factors),
            "wind_and_cold_in_a_block" => {
                let together = |(wind, [first, second]): &(Fact, [Fact; 2])| {
                    let cold = if step == STEP { first } else { second };
                    at_least(2, &[wind.outcome(), cold.outcome()])
                };
                at_least(1, &self.blocks.iter().map(together).collect::<Vec<_>>())
            }
            // Nobody has measured it.
            _ => return (None, false),
        };
        (truth, wind.is_complete && cold.is_complete)
    }

    /// Wind and cold, only when nothing is absent.
    pub fn factors(&self) -> Option<[bool; 2]> {
        let cold = self.cold(STEP);
        let is_full = self.wind.is_complete && cold.is_complete;
        let factors = [self.wind.outcome()?, cold.outcome()?];
        is_full.then_some(factors)
    }
}

/// The twelve hours of the outing that starts then.
pub fn main_hours(start: UtcSecond) -> Option<Interval> {
    Interval::new(start, start.checked_add(MAIN_H * HOUR_S).ok()?).ok()
}

pub fn local_date(time: UtcSecond) -> String {
    let local = time.checked_add(LOCAL_H * HOUR_S);
    let date = local.map(|local| local.to_string()).unwrap_or_default();
    date.get(..10).unwrap_or_default().to_owned()
}

/// As it was known at the time of the report. All the hours must be over.
pub fn find(
    config: &Loaded<ValleySettings>,
    (stations, archive): (&Stations, &Archive),
    limits: EventLimits,
    as_of: UtcHour,
    parts: &BTreeSet<(UtcSecond, UtcSecond)>,
) -> Result<BTreeMap<(UtcSecond, UtcSecond), Facts>, Box<dyn Error>> {
    let station = &config.project.station;
    let hut = ControlPoint::hut(station.location(), station.elevation_m);
    let mut hours = BTreeSet::new();
    for (start, end) in parts {
        let start = UtcHour::try_from(*start)?;
        let count = UtcHour::try_from(*end)?.hours_since(start) + 1;
        hours.extend(start.range(u32::try_from(count)?)?);
    }
    let (source, none) = (ISOC.parse()?, BTreeMap::new());
    let (mut winds, mut truths) = (Vec::new(), Vec::new());
    for hour in hours {
        let known = archive.known_at(as_of, label_window(hour)?)?;
        match temperatures(hour, as_of, std::slice::from_ref(&hut), &known, &none) {
            Ok(found) => truths.extend(found),
            // The last measurements of the day may still be on their way.
            Err(LabelError::WindowOpen(_)) => {}
            Err(error) => return Err(error.into()),
        }
        let known = stations.known_at(as_of, &source, wind_window(hour)?)?;
        winds.extend(wind_hour(hour, as_of, ADYGENE.name, &known, STREAMS)?.ok());
    }
    let of = |&(start, end): &(UtcSecond, UtcSecond)| {
        let hours = Interval::new(start, end)?;
        let facts = Facts::of(hours, &winds, &truths, limits);
        Ok(((start, end), facts.ok_or("the hours are not whole")?))
    };
    parts.iter().map(of).collect()
}

pub fn table(facts: &BTreeMap<(UtcSecond, UtcSecond), Facts>) -> String {
    let mut text = "place,start,end,factor,definition,outcome,confirmed,usable,expected,\
                    complete,extreme,ready_at\n"
        .to_owned();
    for ((start, end), one) in facts {
        let colds = STEPS.iter().zip(&one.cold);
        let colds = colds.map(|((_, name), fact)| (COLD_PLACE, "cold", *name, fact));
        let wind = [(WIND_PLACE, "wind", "1h", &one.wind)];
        for (place, factor, definition, fact) in wind.into_iter().chain(colds) {
            let _ = writeln!(
                text,
                "{},{start},{end},{factor},{definition},{},{},{},{},{},{},{}",
                place.id(),
                outcome(fact.outcome()),
                fact.confirmed,
                fact.usable,
                fact.expected,
                fact.is_complete,
                cell(fact.extreme),
                cell(fact.ready_at),
            );
        }
    }
    text
}
