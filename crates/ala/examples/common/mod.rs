//! Tables made by tools/observer_archive.py.

// Every example takes a part of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ala::core::{MEMBERS, Outing, Window};
use ala::domain::{UtcHour, UtcOffset, UtcSecond};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

pub type Result<T> = std::result::Result<T, Box<dyn Error>>;
pub type Row = BTreeMap<String, String>;

const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;

pub fn table(directory: &Path, name: &str) -> Result<Vec<Row>> {
    let text = fs::read_to_string(directory.join(name))?;
    let mut lines = text.lines().map(|line| line.split(',').map(str::to_owned));
    let names: Vec<String> = lines.next().ok_or("the table is empty")?.collect();
    Ok(lines
        .map(|line| names.iter().cloned().zip(line).collect())
        .collect())
}

pub fn cell<'a>(row: &'a Row, name: &str) -> &'a str {
    row.get(name).map_or("", String::as_str)
}

pub fn time(row: &Row) -> Result<UtcSecond> {
    let text = cell(row, "t").replace(' ', "T");
    // The airport gives no seconds.
    let seconds = if text.len() == 16 { ":00" } else { "" };
    Ok(format!("{text}{seconds}Z").parse()?)
}

/// By the time. A time that comes twice is an error.
pub fn by_time(rows: impl IntoIterator<Item = Row>) -> Result<BTreeMap<UtcSecond, Row>> {
    let mut found = BTreeMap::new();
    for row in rows {
        if found.insert(time(&row)?, row).is_some() {
            return Err("a time comes twice".into());
        }
    }
    Ok(found)
}

/// Starts of the days, 06 of the local time.
pub fn dates((first, last): (&str, &str)) -> Result<Vec<UtcSecond>> {
    let (first, last): (UtcSecond, UtcSecond) = (first.parse()?, last.parse()?);
    let count = (last.unix() - first.unix()) / DAY_S;
    let all = (0..=count).map(|number| first.checked_add(number * DAY_S));
    Ok(all.collect::<std::result::Result<_, _>>()?)
}

/// So many hours after the start, one after another.
pub fn at(start: UtcSecond, hours: impl IntoIterator<Item = i64>) -> Result<Vec<UtcSecond>> {
    let all = hours
        .into_iter()
        .map(|hour| start.checked_add(hour * HOUR_S));
    Ok(all.collect::<std::result::Result<_, _>>()?)
}

/// Values of all leads and members of each run.
pub fn runs(directory: &Path, name: &str) -> Result<BTreeMap<UtcSecond, Vec<Vec<f64>>>> {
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

/// Temperature, gusts and water of all runs.
pub struct Models {
    fields: [BTreeMap<UtcSecond, Vec<Vec<f64>>>; 3],
}

impl Models {
    pub fn read(directory: &Path) -> Result<Self> {
        let read = |name| runs(directory, name);
        Ok(Self {
            fields: [read("T.csv")?, read("W.csv")?, read("P.csv")?],
        })
    }

    /// The outing so many days after its run. It begins at 06 of the local time.
    pub fn outing(&self, start: UtcSecond, lead: u32, hours: u32) -> Result<Outing> {
        let run = start.checked_add(-i64::from(lead) * 24 * HOUR_S)?;
        let cutoff = UtcHour::try_from(run.checked_add(12 * HOUR_S)?)?;
        // The first lead is of 3 h, and the outing begins at 00 UTC.
        let first = usize::try_from(lead)? * 8 - 1;
        let blocks = usize::try_from(hours)? / 3;
        let [temperature, wind, water] = &self.fields;
        let cut = |field: &BTreeMap<_, Vec<Vec<f64>>>, first: usize, count: usize, unit: f64| {
            let leads = field.get(&run)?.get(first..first + count)?;
            let member = |number: usize| -> Option<Vec<f64>> {
                let values = leads.iter().map(|lead| Some(lead.get(number)? * unit));
                values.collect()
            };
            (0..usize::from(MEMBERS))
                .map(member)
                .collect::<Option<Vec<_>>>()
        };
        // Temperature is there from earlier than the others, so each may be absent alone.
        Ok(Outing {
            window: Window::after(cutoff, BISHKEK, lead, 6, hours).ok_or("no such window")?,
            temperature: cut(temperature, first, blocks + 1, 1.0).ok_or_else(Vec::new),
            gust: cut(wind, first + 1, blocks, 1.0).ok_or_else(Vec::new),
            water: cut(water, first + 1, blocks, 10_800.0).ok_or_else(Vec::new),
        })
    }
}
