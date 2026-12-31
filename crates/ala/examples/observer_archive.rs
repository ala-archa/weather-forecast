//! Counts of thunderstorms and of precipitation in the cold in the archive of the
//! research, by the rules of the product. Prints numbers of days only.
//!
//! observer_archive <directory made by tools/observer_archive.py>

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ala::core::{ColdRain, MEMBERS, Outing, PastError, Window, at_least, drifts};
use ala::domain::{Interval, UtcHour, UtcSecond};
use ala::ingest::{StormRule, StormSignal, WeatherCodes, is_called_off, is_cold_and_wet};

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Row = BTreeMap<String, String>;

const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;
/// 0.0065 °C per metre from the model at 3618 m down to the station at 2140 m.
const LIFT: f64 = 9.607;
/// Days of the reports, their first and last dates.
const STORMS: (&str, &str) = ("2024-01-01T00:00:00Z", "2026-12-29T00:00:00Z");
const COLD: (&str, &str) = ("2026-04-04T00:00:00Z", "2026-12-29T00:00:00Z");

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory] = arguments.as_slice() else {
        return Err("give the directory with the tables".into());
    };
    let directory = Path::new(directory);
    storms(directory)?;
    airport(directory)?;
    cold(directory)
}

fn table(directory: &Path, name: &str) -> Result<Vec<Row>> {
    let text = fs::read_to_string(directory.join(name))?;
    let mut lines = text.lines().map(|line| line.split(',').map(str::to_owned));
    let names: Vec<String> = lines.next().ok_or("the table is empty")?.collect();
    Ok(lines
        .map(|line| names.iter().cloned().zip(line).collect())
        .collect())
}

fn cell<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get(name).map_or("", String::as_str)
}

fn time(row: &Row) -> Result<UtcSecond> {
    let text = cell(row, "t").replace(' ', "T");
    // The airport gives no seconds.
    let seconds = if text.len() == 16 { ":00" } else { "" };
    Ok(format!("{text}{seconds}Z").parse()?)
}

/// By the time. A time that comes twice is an error.
fn by_time(rows: impl IntoIterator<Item = Row>) -> Result<BTreeMap<UtcSecond, Row>> {
    let mut found = BTreeMap::new();
    for row in rows {
        if found.insert(time(&row)?, row).is_some() {
            return Err("a time comes twice".into());
        }
    }
    Ok(found)
}

fn codes(row: &Row) -> WeatherCodes {
    WeatherCodes::of_synop(cell(row, "ix").parse().ok(), cell(row, "group7"))
}

/// Starts of the days, 06 of the local time.
fn dates((first, last): (&str, &str)) -> Result<Vec<UtcSecond>> {
    let (first, last): (UtcSecond, UtcSecond) = (first.parse()?, last.parse()?);
    let count = (last.unix() - first.unix()) / DAY_S;
    let all = (0..=count).map(|number| first.checked_add(number * DAY_S));
    Ok(all.collect::<std::result::Result<_, _>>()?)
}

/// So many hours after the start, one after another.
fn at(start: UtcSecond, hours: impl IntoIterator<Item = i64>) -> Result<Vec<UtcSecond>> {
    let all = hours
        .into_iter()
        .map(|hour| start.checked_add(hour * HOUR_S));
    Ok(all.collect::<std::result::Result<_, _>>()?)
}

fn counts(answers: &[Option<bool>]) -> String {
    let count = |answer| answers.iter().filter(|one| **one == answer).count();
    let [yes, no, unknown] = [Some(true), Some(false), None].map(count);
    format!("{yes} yes, {no} no, {unknown} unknown")
}

fn storms(directory: &Path) -> Result<()> {
    let messages = table(directory, "messages.csv")?;
    let forecasts = table(directory, "exact.csv")?;
    for site in ["38359", "38486"] {
        let of_site = |rows: &[Row]| {
            let rows = rows.iter().filter(|row| cell(row, "site") == site);
            by_time(rows.cloned().collect::<Vec<_>>())
        };
        let reports = of_site(&messages)?;
        let answer = |start, hours: i64, rule: StormRule| -> Result<Option<bool>> {
            let times = at(start, (3..=hours).step_by(3))?;
            let told = times.iter().map(|time| {
                let codes = reports.get(time).map(codes);
                codes.and_then(|codes| rule.answer(&codes))
            });
            Ok(at_least(1, &told.collect::<Vec<_>>()))
        };
        for rule in StormRule::ALL {
            for hours in [12, 18] {
                let answers = dates(STORMS)?.into_iter();
                let answers = answers.map(|start| answer(start, hours, rule));
                let answers = answers.collect::<Result<Vec<_>>>()?;
                println!(
                    "storm {site} {} {hours} h: {}",
                    rule.name(),
                    counts(&answers)
                );
            }
        }

        let forecasts = of_site(&forecasts)?;
        let signal = |start: UtcSecond, name: &str| -> Result<StormSignal<&str>> {
            let ends = at(start, [6, 12, 18])?;
            let part = |time| {
                let count: f64 = cell(forecasts.get(time)?, name).parse().ok()?;
                Some(count > 0.0)
            };
            Ok(StormSignal {
                source: "icon_global",
                window: Interval::new(start, start.checked_add(18 * HOUR_S)?)?,
                parts: ends.iter().map(part).collect(),
            })
        };
        let mut called_off = Vec::new();
        for start in dates(STORMS)? {
            if is_called_off(&signal(start, "ts2")?, &signal(start, "ts1")?) == Some(true) {
                called_off.push(start);
            }
        }
        println!("storm {site} called off: {}", called_off.len());
        for rule in StormRule::ALL {
            let answers = called_off.iter().map(|&start| answer(start, 18, rule));
            let answers = answers.collect::<Result<Vec<_>>>()?;
            println!("  then {}: {}", rule.name(), counts(&answers));
        }
    }
    Ok(())
}

/// Half-hourly reports of the airport. The table has them without the trend already.
fn airport(directory: &Path) -> Result<()> {
    let reports = by_time(table(directory, "metar.csv")?)?;
    for hours in [12, 18] {
        for (name, what) in [("ts", "at the airport"), ("vc", "near it")] {
            let mut answers = Vec::new();
            for start in dates(STORMS)? {
                let told = (1..=2 * hours).map(|half| {
                    let time = start.checked_add(half * HOUR_S / 2).ok()?;
                    Some(cell(reports.get(&time)?, name) == "1")
                });
                answers.push(at_least(1, &told.collect::<Vec<_>>()));
            }
            println!("storm UCFM {what} {hours} h: {}", counts(&answers));
        }
    }
    Ok(())
}

/// Values of all leads and members of each run.
fn runs(directory: &Path, name: &str) -> Result<BTreeMap<UtcSecond, Vec<Vec<f64>>>> {
    let mut found = BTreeMap::new();
    for line in fs::read_to_string(directory.join(name))?.lines() {
        let (run, values) = line.split_once(',').ok_or("a line without values")?;
        let values: std::result::Result<Vec<f64>, _> = values.split(',').map(str::parse).collect();
        let values = values?;
        let leads = values.chunks(usize::from(MEMBERS)).map(<[f64]>::to_vec);
        found.insert(format!("{run}T00:00:00Z").parse()?, leads.collect());
    }
    Ok(found)
}

/// The outing of the ensemble so many days after its run, without gusts.
fn outing(
    (temperature, flow): (&[Vec<f64>], &[Vec<f64>]),
    window: Window,
    days: usize,
) -> Option<Outing> {
    // The first lead is of 3 h, and the outing begins at 00 UTC.
    let first = days * 8 - 1;
    let temperature = temperature.get(first..first + 5)?;
    let flow = flow.get(first + 1..first + 5)?;
    let of_members = |leads: &[Vec<f64>], unit: f64| -> Option<Vec<Vec<f64>>> {
        let members = 0..usize::from(MEMBERS);
        let member = |number: usize| {
            let values = leads.iter().map(|lead| Some(lead.get(number)? * unit));
            values.collect()
        };
        members.map(member).collect()
    };
    Some(Outing {
        window,
        temperature: Ok(of_members(temperature, 1.0)?),
        gust: Err(Vec::new()),
        water: Ok(of_members(flow, 10_800.0)?),
    })
}

fn cold(directory: &Path) -> Result<()> {
    let reports = by_time(table(directory, "synop.csv")?)?;
    let temperature = |time: &UtcSecond| cell(reports.get(time)?, "tair").parse::<f64>().ok();
    let mark = |time: &UtcSecond| {
        let codes = reports.get(time).map(codes);
        is_cold_and_wet(codes?.precipitation(), temperature(time))
    };
    let mut days = BTreeMap::new();
    for start in dates(COLD)? {
        let marks: Vec<_> = at(start, [3, 6, 9, 12])?.iter().map(mark).collect();
        days.insert(start, marks);
    }
    let answers: Vec<_> = days.values().map(|marks| at_least(1, marks)).collect();
    println!("cold and wet 38486: {}", counts(&answers));
    let is_full = |marks: &[Option<bool>]| marks.iter().all(Option::is_some);
    days.retain(|_, marks| is_full(marks));
    let answers: Vec<_> = days.values().map(|marks| at_least(1, marks)).collect();
    println!("  of them with all four reports: {}", counts(&answers));

    let (temperatures, flows) = (runs(directory, "T.csv")?, runs(directory, "P.csv")?);
    for lead in 1..=3_u32 {
        let ahead = usize::try_from(lead)?;
        let mut outings = BTreeMap::new();
        let mut past = Vec::new();
        for (run, values) in &temperatures {
            let cutoff = UtcHour::try_from(run.checked_add(12 * HOUR_S)?)?;
            let window = Window::after(cutoff, lead, 6, 12).ok_or("no such window")?;
            let flow = flows.get(run).ok_or("a run without water")?;
            let outing = outing((values, flow), window, ahead).ok_or("a run is too short")?;
            let members = outing
                .temperature
                .as_deref()
                .map_err(|_| "no temperature")?;
            for (slot, time) in window.moments().into_iter().enumerate() {
                let sum: f64 = members.iter().filter_map(|member| member.get(slot)).sum();
                past.extend(temperature(&time).map(|measured| PastError {
                    days: lead,
                    time,
                    error: measured - sum / f64::from(MEMBERS),
                }));
            }
            outings.insert(window.interval().start(), outing);
        }
        let [mut hits, mut false_alarms, mut right_time] = [0; 3];
        let [mut hits_apart, mut false_apart, mut short] = [0; 3];
        for (start, marks) in &days {
            let outing = outings.get(start).ok_or("a day without a run")?;
            let drifts = drifts(outing.window, lead, &past);
            short += usize::from(drifts.iter().any(|one| one.is_history_short()));
            let rain = ColdRain::of(outing, &drifts, LIFT).ok_or("no votes")?;
            let is_met = at_least(1, marks) == Some(true);
            // A fifth of 51 members.
            let is_signal = |votes: ala::core::Votes| votes.count() >= 11;
            hits += usize::from(is_met && is_signal(rain.together));
            false_alarms += usize::from(!is_met && is_signal(rain.together));
            hits_apart += usize::from(is_met && is_signal(rain.in_the_window));
            false_apart += usize::from(!is_met && is_signal(rain.in_the_window));
            let mut blocks = rain.blocks.iter().zip(marks);
            let is_right = |(votes, mark): (&ala::core::Votes, &Option<bool>)| {
                is_signal(*votes) && *mark == Some(true)
            };
            right_time += usize::from(blocks.any(is_right));
            if lead == 1 && *start == "2026-12-04T00:00:00Z".parse()? {
                let blocks: Vec<_> = rain.blocks.iter().map(|one| one.count()).collect();
                println!(
                    "  4 December: {} votes, in the blocks {blocks:?}",
                    rain.together.count()
                );
            }
        }
        println!(
            "D{lead} together: {hits} hits, {right_time} at the right time, \
             {false_alarms} false; in one window: {hits_apart} hits, {false_apart} false; \
             {short} days with a short history"
        );
    }
    Ok(())
}
