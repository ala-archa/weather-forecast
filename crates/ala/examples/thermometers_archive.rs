//! The thermometers of the hut and of Adygene in the archive of the research, J25, by the
//! rules of the product. Prints counts and mean numbers only.
//!
//! thermometers_archive <directory made by tools/observer_archive.py>

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use ala::core::stations::interval;
use ala::core::{
    AlarmDay, Alarms, Chances, DriftWay, EventLimits, MEMBERS, Outing, PastError, RainFit,
    RegionChances, Votes, at_least, drifts, either_independent,
};
use ala::domain::{Sha256Digest, UtcHour, UtcSecond};
use ala::ingest::{ColdStep, Fact, Truth, cold_fact};

mod common;

use common::{Models, Result, Row, at, by_time, cell, dates, table};

const HISTORY: [(&str, &str, f64); 2] = [
    // Height of the model and of the hut, 0.0065 °C per metre.
    ("Hut", "2026-04-04T00:00:00Z", 0.0065 * (3618.0 - 3370.0)),
    ("Adygene", "2026-08-22T00:00:00Z", 0.0),
];
const TRIED: (&str, &str) = ("2026-08-22T00:00:00Z", "2026-12-29T00:00:00Z");
const CUTS: [f64; 3] = [0.1, 0.2, 0.3];
/// The day of the specification that was not measured whole.
const PARTLY: &str = "2026-12-05T00:00:00Z";
/// Those of the specification and of its archive.
const LIMITS: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -10.0,
    min_water_mm: 1.0,
};
const HOURS: i64 = 12;

type ByTime = BTreeMap<UtcSecond, f64>;

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory] = arguments.as_slice() else {
        return Err("give the directory with the tables".into());
    };
    let directory = Path::new(directory);
    let models = Models::read(directory)?;
    let days = Measured::read(directory)?;
    let mut fits = Vec::new();
    for row in table(directory, "rain_fit.csv")? {
        fits.push(RainFit {
            bias: cell(&row, "bias").parse()?,
            slope: cell(&row, "slope").parse()?,
        });
    }

    let starts = dates(TRIED)?;
    let facts = |site: usize| -> Result<Vec<Fact>> {
        let facts = starts.iter().map(|&start| days.cold(&models, start, site));
        facts.collect()
    };
    let (hut, other) = (facts(0)?, facts(1)?);
    let all: BTreeSet<usize> = (0..starts.len()).collect();
    let both = |one: &usize| hut[*one].is_complete && other[*one].is_complete;
    let both: BTreeSet<usize> = all.iter().copied().filter(both).collect();
    let mut wind = Vec::new();
    for &start in &starts {
        wind.push(days.wind(start)?);
    }
    let has_wind = |one: &usize| wind[*one].iter().all(Option::is_some);
    let windy: BTreeSet<usize> = both.iter().copied().filter(has_wind).collect();
    println!(
        "dates {}, both thermometers {}, and wind {}",
        all.len(),
        both.len(),
        windy.len()
    );

    let cold = |facts: &[Fact], number: usize| facts[number].outcome();
    for (name, mask) in [("both thermometers", &both), ("and wind", &windy)] {
        let count = |test: &dyn Fn(usize) -> bool| mask.iter().filter(|one| test(**one)).count();
        let is = |facts: &[Fact], number| cold(facts, number) == Some(true);
        println!(
            "cold, {name}: hut {}, Adygene {}, at both {}",
            count(&|one| is(&hut, one)),
            count(&|one| is(&other, one)),
            count(&|one| is(&hut, one) && is(&other, one))
        );
    }
    let mut mark = Vec::new();
    for &start in &starts {
        mark.push(days.mark(start)?);
    }

    for lead in 1..=3 {
        let mut tried = Vec::new();
        for site in 0..2 {
            tried.push(forecasts(&models, &days, &starts, (lead, site), &fits)?);
        }
        println!(
            "D{lead}, short history: hut {}, Adygene {}",
            tried[0].short, tried[1].short
        );
        for (site, facts) in [(0, &hut), (1, &other)] {
            let name = HISTORY[site].0;
            let is_cold = |one: usize| (cold(facts, one), facts[one].is_complete);
            let tried = &tried[site].days;
            tell(
                &format!("{name} cold"),
                tried,
                |one| one.cold,
                is_cold,
                &both,
                &starts,
            )?;
            for (way, variant) in DriftWay::ALL.iter().enumerate() {
                let errors = both.iter().filter_map(|one| {
                    let lowest = tried.get(*one)?.get(way)?.lowest;
                    Some((lowest - facts[*one].extreme?).abs())
                });
                let errors: Vec<f64> = errors.collect();
                let size = errors.iter().sum::<f64>() / errors.len() as f64;
                println!("    {}: MAE of the minimum {size:.2}", variant.name());
            }
            let local = |one: usize| {
                let mut answers = wind[one].clone();
                answers.push(cold(facts, one));
                (
                    at_least(1, &answers),
                    facts[one].is_complete && has_wind(&one),
                )
            };
            let either = |one: &Shares| one.local;
            tell(
                &format!("{name} cold or wind"),
                tried,
                either,
                local,
                &windy,
                &starts,
            )?;
            if site == 0 {
                tell(
                    "Hut cold, all dates",
                    tried,
                    |one| one.cold,
                    is_cold,
                    &all,
                    &starts,
                )?;
                tell(
                    "Hut cold or wind, all dates",
                    tried,
                    either,
                    local,
                    &all,
                    &starts,
                )?;
            }
            let region = |one: usize| {
                let (event, is_whole) = local(one);
                let has_mark = mark[one].iter().all(Option::is_some);
                let mark = at_least(1, &mark[one]);
                (at_least(1, &[event, mark]), is_whole && has_mark)
            };
            let wet: BTreeSet<usize> = windy
                .iter()
                .copied()
                .filter(|one| mark[*one].iter().all(Option::is_some))
                .collect();
            let name = format!("{name} cold or wind, or the mark");
            tell(&name, tried, |one| one.region, region, &wet, &starts)?;
        }
        if lead == 1 {
            let day: UtcSecond = PARTLY.parse()?;
            let one = starts
                .iter()
                .position(|start| *start == day)
                .ok_or("no such day")?;
            let votes = tried[0].days[one].map(|one| (one.local * f64::from(MEMBERS)).round());
            println!(
                "day in part: {} of {} hours, cold {:?}, votes {votes:?}",
                hut[one].usable,
                hut[one].expected,
                cold(&hut, one)
            );
        }
    }
    Ok(())
}

/// The three variants next to each other on the dates of a mask.
fn tell(
    name: &str,
    tried: &[[Shares; 3]],
    share: impl Fn(&Shares) -> f64,
    event: impl Fn(usize) -> (Option<bool>, bool),
    mask: &BTreeSet<usize>,
    starts: &[UtcSecond],
) -> Result<()> {
    println!("  {name}: {} dates", mask.len());
    for (way, variant) in DriftWay::ALL.iter().enumerate().skip(1) {
        for cut in CUTS {
            let days: Vec<AlarmDay> = mask
                .iter()
                .map(|&one| {
                    let (event, is_whole) = event(one);
                    AlarmDay {
                        control: Some(share(&tried[one][0])),
                        candidate: Some(share(&tried[one][way])),
                        event,
                        is_whole,
                    }
                })
                .collect();
            let found = Alarms::of(&days, cut).ok_or("not a share")?;
            println!(
                "    {} at {cut}: hits {} -> {} of {} ({} in part, {} unknown), false {} -> {}",
                variant.name(),
                found.control.hits,
                found.candidate.hits,
                found.confirmed,
                found.confirmed_in_part,
                found.unknown,
                found.control.false_alarms,
                found.candidate.false_alarms
            );
            // The other masks leave out the days that decide.
            if mask.len() == starts.len() {
                let changed = |is_added: bool| {
                    let pairs = mask.iter().zip(&days);
                    let is_alarm = |share: Option<f64>| share.is_some_and(|one| one >= cut);
                    let dates = pairs.filter(move |(_, day)| {
                        let (was, is) = (is_alarm(day.control), is_alarm(day.candidate));
                        was != is && is == is_added
                    });
                    let dates = dates.map(|(&one, _)| starts[one].to_string()[..10].to_owned());
                    dates.collect::<Vec<_>>().join(" ")
                };
                println!(
                    "      change of the hits {:?}, {:?}",
                    found.change,
                    found.detection()
                );
                println!(
                    "      alarms added: {}; gone: {}",
                    changed(true),
                    changed(false)
                );
            }
        }
        let mut losses = Vec::new();
        let mut sums = [0.0; 2];
        for &one in mask {
            // Only of the days that were measured whole, a confirmed one would count more.
            if let (Some(is_event), true) = event(one) {
                let truth = f64::from(u8::from(is_event));
                let loss = |way: usize| (share(&tried[one][way]) - truth).powi(2);
                sums = [sums[0] + loss(0), sums[1] + loss(way)];
                losses.push((UtcHour::try_from(starts[one])?, loss(way) - loss(0)));
            }
        }
        let count = losses.len() as f64;
        let mean = |cases: &[&f64]| {
            let sum: f64 = cases.iter().copied().sum();
            (!cases.is_empty()).then(|| sum / cases.len() as f64)
        };
        let (blocks, bounds) = interval(losses[0].0, &losses, mean);
        println!(
            "    {}: BS {:.4} -> {:.4} on {count} whole days, {bounds:.4?} by {blocks} blocks",
            variant.name(),
            sums[0] / count,
            sums[1] / count
        );
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Shares {
    cold: f64,
    /// Of wind at Adygene or cold at the station.
    local: f64,
    /// Of that or the mark of the lower station.
    region: f64,
    /// Mean of the lowest temperatures of the members.
    lowest: f64,
}

struct Tried {
    days: Vec<[Shares; 3]>,
    /// Dates with a moment that has too few dates in its history.
    short: usize,
}

fn forecasts(
    models: &Models,
    days: &Measured,
    starts: &[UtcSecond],
    (lead, site): (u32, usize),
    fits: &[RainFit],
) -> Result<Tried> {
    let (_, first, lift) = HISTORY[site];
    let mut past = Vec::new();
    for start in dates((first, TRIED.1))? {
        let outing = models.outing(start, lead, 12)?;
        for (slot, time) in outing.window.moments().into_iter().enumerate() {
            let members = members(&outing)?
                .iter()
                .filter_map(|member| member.get(slot));
            let mean = members.sum::<f64>() / f64::from(MEMBERS);
            past.extend(days.temperature[site].get(&time).map(|measured| PastError {
                days: lead,
                time,
                error: measured - (mean + lift),
            }));
        }
    }
    let fit = fits.get(lead as usize - 1).ok_or("no fit")?;
    let (mut found, mut short) = (Vec::new(), 0);
    for &start in starts {
        let raw = models.outing(start, lead, 12)?;
        let drifts = drifts(raw.window, lead, &past);
        short += usize::from(drifts.iter().any(|one| one.is_history_short()));
        let mut of_day = Vec::new();
        for way in DriftWay::ALL {
            let outing = raw.with_drift(lift, &drifts, way).ok_or("no temperature")?;
            let chances = Chances::of(&outing, LIMITS);
            let share = |votes: Option<Votes>| votes.map(Votes::share).ok_or("no votes");
            let local = share(chances.wind_or_cold)?;
            let mark = RegionChances::of(&outing, fit, LIMITS)
                .ok_or("no mark")?
                .mark;
            let lowest = members(&outing)?
                .iter()
                .map(|one| one.iter().copied().fold(f64::MAX, f64::min));
            of_day.push(Shares {
                cold: share(chances.cold)?,
                local,
                region: either_independent(local, mark).ok_or("not a share")?,
                lowest: lowest.sum::<f64>() / f64::from(MEMBERS),
            });
        }
        found.push(<[Shares; 3]>::try_from(of_day).map_err(|_| "not three variants")?);
    }
    Ok(Tried { days: found, short })
}

fn members(outing: &Outing) -> Result<&[Vec<f64>]> {
    Ok(outing
        .temperature
        .as_deref()
        .map_err(|_| "no temperature")?)
}

struct Measured {
    /// Of the hut and of Adygene.
    temperature: [ByTime; 2],
    wind: ByTime,
    reports: BTreeMap<UtcSecond, Row>,
}

impl Measured {
    fn read(directory: &Path) -> Result<Self> {
        let stations = table(directory, "stations.csv")?;
        let numbers = |rows: Vec<Row>, name: &str| -> Result<ByTime> {
            let rows = by_time(rows)?.into_iter();
            Ok(rows
                .filter_map(|(time, row)| Some((time, cell(&row, name).parse().ok()?)))
                .collect())
        };
        let of = |site: &str| {
            let rows = stations.iter().filter(|row| cell(row, "site") == site);
            numbers(rows.cloned().collect(), "temp_c")
        };
        let wind = table(directory, "wind.csv")?.into_iter().map(|mut row| {
            let time = cell(&row, "utc").to_owned();
            row.insert("t".to_owned(), time);
            row
        });
        Ok(Self {
            temperature: [of(HISTORY[0].0)?, of(HISTORY[1].0)?],
            wind: numbers(wind.collect(), "gust")?,
            reports: by_time(table(directory, "synop.csv")?)?,
        })
    }

    /// By 13 temperatures.
    fn cold(&self, models: &Models, start: UtcSecond, site: usize) -> Result<Fact> {
        let window = models.outing(start, 1, 12)?.window.interval();
        let truth = |time: UtcSecond| {
            let value = *self.temperature[site].get(&time)?;
            Some(Truth {
                point: HISTORY[site].0.to_owned(),
                version: Sha256Digest::of(b"archive"),
                since: None,
                until: time.into(),
                value: Ok(value),
                observed_at: None,
                ready_at: None,
                is_repeat: false,
            })
        };
        let truths: Vec<Truth> = at(start, 0..=HOURS)?
            .into_iter()
            .filter_map(truth)
            .collect();
        Ok(cold_fact(window, ColdStep::Hour, &truths, LIMITS).ok_or("no such window")?)
    }

    fn wind(&self, start: UtcSecond) -> Result<Vec<Option<bool>>> {
        let hours = at(start, 1..=HOURS)?.into_iter();
        Ok(hours
            .map(|time| Some(*self.wind.get(&time)? >= 15.0))
            .collect())
    }

    fn mark(&self, start: UtcSecond) -> Result<Vec<Option<bool>>> {
        let answer = |time: UtcSecond| {
            // The long reports are about 6 h, the others tell of the last hours apart.
            let name = if time.unix() % (6 * 3600) == 0 {
                "mark"
            } else {
                "now_recent"
            };
            let mark: f64 = cell(self.reports.get(&time)?, name).parse().ok()?;
            Some(mark > 0.0)
        };
        Ok(at(start, (3..=HOURS).step_by(3))?
            .into_iter()
            .map(answer)
            .collect())
    }
}
