//! Tables made by tools/observer_archive.py.

// Every example takes a part of it.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::Path;

use ala::core::MEMBERS;
use ala::domain::UtcSecond;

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
