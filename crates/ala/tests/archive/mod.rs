//! The control tables of the research: 130 days of measurements and three forecasts for
//! each of them. Read here only for counting, the numbers stay out of messages.

// Every test takes a part of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{
    Chances, Drift, DriftWay, EventLimits, MEMBERS, Outing, PastError, RainFit, RegionChances,
    Window, at_least, drifts,
};
use ala::domain::{UtcHour, UtcOffset, UtcSecond};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

/// Those of the specification and of its archive.
pub const LIMITS: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -10.0,
    min_water_mm: 1.0,
};

pub type Row = BTreeMap<String, String>;
pub type Table = Vec<Row>;
/// Date of the outing and its distance from the run in days.
pub type Key = (String, u32);

pub fn table(name: &str) -> Table {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-spec-v1.3.1-weather-windows/reference/"
    );
    let text = fs::read_to_string(format!("{path}{name}")).unwrap();
    let mut lines = text.lines().map(|line| line.split(',').map(str::to_owned));
    let names: Vec<String> = lines.next().unwrap().collect();
    lines
        .map(|line| names.iter().cloned().zip(line).collect())
        .collect()
}

pub fn numbers(row: &Row, name: &str, count: usize) -> Vec<Option<f64>> {
    (0..count)
        .map(|place| row[&format!("{name}{place}")].parse().ok())
        .collect()
}

fn known(row: &Row, name: &str, count: usize) -> Vec<f64> {
    let all: Option<Vec<_>> = numbers(row, name, count).into_iter().collect();
    all.unwrap()
}

pub fn is_near(one: f64, other: f64) -> bool {
    (one - other).abs() < 1e-7
}

/// The cell holds this number.
pub fn has(row: &Row, name: &str, value: f64) -> bool {
    row[name].parse().is_ok_and(|other| is_near(value, other))
}

pub fn midnight(date: &str) -> UtcSecond {
    format!("{}T00:00:00Z", &date[..10]).parse().unwrap()
}

pub fn date_after(date: &str, days: i64) -> String {
    let time = midnight(date).checked_add(days * 24 * 3600).unwrap();
    time.to_string()[..10].to_owned()
}

/// Wind, cold and the mark of rain, `None` for what the measurements do not tell.
pub type Factors = [Option<bool>; 3];

/// Measurements from 06 to 18 of the local time.
pub struct Day {
    pub temperature: Vec<Option<f64>>,
    pub gust: Vec<Option<f64>>,
    pub rain: Vec<Option<f64>>,
}

impl Day {
    fn new(row: &Row) -> Self {
        Self {
            temperature: numbers(row, "c", 5),
            gust: numbers(row, "gust", 12),
            rain: numbers(row, "r", 4),
        }
    }

    pub fn factors(&self) -> Factors {
        self.between(0, 2)
    }

    /// The same of a half of the day: 0 is the morning, 1 is the afternoon.
    pub fn half(&self, number: usize) -> Factors {
        self.between(number, number + 1)
    }

    fn between(&self, first: usize, last: usize) -> Factors {
        let met = |values: &[Option<f64>], is_it: fn(f64) -> bool| {
            let answers: Vec<_> = values.iter().map(|one| one.map(is_it)).collect();
            at_least(1, &answers)
        };
        [
            met(&self.gust[6 * first..6 * last], |value| value >= 15.0),
            met(&self.temperature[2 * first..=2 * last], |value| {
                value <= -10.0
            }),
            met(&self.rain[2 * first..2 * last], |value| value > 0.0),
        ]
    }

    /// Of wind and cold at Adygene.
    pub fn local(&self) -> Option<bool> {
        at_least(1, &self.factors()[..2])
    }

    /// Of all three.
    pub fn region(&self) -> Option<bool> {
        at_least(1, &self.factors())
    }

    pub fn is_local_full(&self) -> bool {
        self.temperature
            .iter()
            .chain(&self.gust)
            .all(Option::is_some)
    }

    pub fn is_region_full(&self) -> bool {
        self.is_local_full() && self.rain.iter().all(Option::is_some)
    }
}

pub struct Archive {
    pub outings: BTreeMap<Key, Outing>,
    pub days: BTreeMap<String, Day>,
}

impl Archive {
    pub fn read() -> Self {
        let (members, observations) = (table("members.csv"), table("obs.csv"));
        assert_eq!((members.len(), observations.len()), (19_890, 130));
        Self::new(&members, &observations)
    }

    /// A key that is there twice, or a member that is absent, is an error.
    pub fn new(members: &Table, observations: &Table) -> Self {
        let mut rows = BTreeMap::new();
        for row in members {
            let number = |name: &str| row[name].parse::<u32>().unwrap();
            let key = (row["t"].clone(), number("d"), number("member"));
            assert!(rows.insert(key, row).is_none());
        }
        let mut outings = BTreeMap::new();
        for ((date, days, member), row) in rows {
            let noon = midnight(&row["init"]).checked_add(12 * 3600).unwrap();
            let cutoff = UtcHour::try_from(noon).unwrap();
            let empty = || Outing {
                window: Window::after(cutoff, BISHKEK, days, 6, 12).unwrap(),
                temperature: Ok(Vec::new()),
                gust: Ok(Vec::new()),
                water: Ok(Vec::new()),
            };
            let outing = outings.entry((date, days)).or_insert_with(empty);
            let flow = known(row, "prate", 4);
            let water = flow.iter().map(|one| one * 10_800.0).collect();
            outing
                .temperature
                .as_mut()
                .unwrap()
                .push(known(row, "t", 5));
            outing.gust.as_mut().unwrap().push(known(row, "w", 4));
            outing.water.as_mut().unwrap().push(water);
            assert_eq!(outing.gust.as_ref().unwrap().len(), member as usize + 1);
        }
        let days = observations
            .iter()
            .map(|row| (row["t"].clone(), Day::new(row)));
        Self {
            outings,
            days: days.collect(),
        }
    }

    pub fn drifts(&self) -> BTreeMap<Key, Vec<Drift>> {
        let mut past = Vec::new();
        for ((date, days), outing) in &self.outings {
            let members = outing.temperature.as_ref().unwrap();
            for (slot, time) in outing.window.moments().into_iter().enumerate() {
                let Some(measured) = self.days[date].temperature[slot] else {
                    continue;
                };
                let sum: f64 = members.iter().map(|member| member[slot]).sum();
                past.push(PastError {
                    days: *days,
                    time,
                    error: measured - sum / f64::from(MEMBERS),
                });
            }
        }
        let outings = self.outings.iter();
        outings
            .map(|(key, one)| (key.clone(), drifts(one.window, key.1, &past)))
            .collect()
    }

    /// Every forecast with the temperature after three weeks and the calibrated mark.
    pub fn forecasts(&self) -> BTreeMap<Key, Forecast> {
        let (drifts, fits) = (self.drifts(), fits());
        let outings = self.outings.iter();
        outings
            .map(|(key, raw)| {
                let outing = raw.with_drift(0.0, &drifts[key], DriftWay::T21).unwrap();
                let forecast = Forecast {
                    chances: Chances::of(&outing, LIMITS),
                    region: RegionChances::of(&outing, &fits[&key.1], LIMITS).unwrap(),
                    outing,
                };
                (key.clone(), forecast)
            })
            .collect()
    }
}

pub struct Forecast {
    pub outing: Outing,
    pub chances: Chances,
    pub region: RegionChances,
}

impl Forecast {
    /// Of wind or cold at Adygene.
    pub fn local(&self) -> f64 {
        self.chances.wind_or_cold.unwrap().share()
    }

    /// Of wind, cold or the mark.
    pub fn any(&self) -> f64 {
        self.region.any.unwrap()
    }

    pub fn factors(&self) -> [f64; 3] {
        let share = |votes: Option<ala::core::Votes>| votes.unwrap().share();
        [
            share(self.chances.wind),
            share(self.chances.cold),
            self.region.mark,
        ]
    }
}

/// The fits of the archive by the lead. They are for tests only.
pub fn fits() -> BTreeMap<u32, RainFit> {
    let fit = |row: &Row| {
        let number = |name: &str| row[name].parse::<f64>().unwrap();
        let fit = RainFit {
            bias: number("bias"),
            slope: number("slope"),
        };
        (row["d"].parse().unwrap(), fit)
    };
    table("rain_fit.csv").iter().map(fit).collect()
}
