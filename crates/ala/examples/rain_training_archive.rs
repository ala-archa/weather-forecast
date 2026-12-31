//! Trains the calibration for the mark of rain on the days of the research and compares it
//! with the numbers of the specification.
//!
//! cargo run --release -p ala --example rain_training_archive -- <rain_days.csv>
//!
//! The table is made of the archive and is for the team only, see reports/W34.md.

use std::collections::BTreeMap;
use std::error::Error;

use ala::core::{RainDay, train_rain};

/// Hours, days ahead, dates, marks, constant and slope of the specification.
const WANTED: [(u32, u32, usize, usize, f64, f64); 5] = [
    (12, 1, 131, 52, -2.10752413, 1.60427373),
    (12, 2, 131, 52, -2.07462026, 1.57123864),
    (12, 3, 131, 52, -2.14896692, 1.64529850),
    (18, 1, 130, 58, -2.094015857973416, 1.589895019279239),
    (18, 2, 130, 58, -2.0737080386512505, 1.5678199154769494),
];
/// The research stopped its search earlier.
const NEAR: f64 = 1e-3;

fn main() -> Result<(), Box<dyn Error>> {
    let path = std::env::args_os().nth(1).ok_or("no table is given")?;
    let text = std::fs::read_to_string(path)?;
    let mut parts: BTreeMap<(String, u32, u32), Vec<RainDay>> = BTreeMap::new();
    for line in text.lines().skip(1) {
        let [part, hours, days, _, water, mark] = line.split(',').collect::<Vec<_>>()[..] else {
            return Err(format!("not a row: {line}").into());
        };
        let key = (part.to_owned(), hours.parse()?, days.parse()?);
        parts.entry(key).or_default().push(RainDay {
            water: water.parse()?,
            is_marked: mark == "1",
        });
    }
    let of = |part: &str, hours, days| {
        let key = (part.to_owned(), hours, days);
        parts.get(&key).ok_or(format!("no days for {key:?}"))
    };
    for (hours, days, count, marked, bias, slope) in WANTED {
        let found = train_rain(of("train", hours, days)?)?;
        let is_same = (found.days, found.marked) == (count, marked)
            && (found.fit.bias - bias).abs() < NEAR
            && (found.fit.slope - slope).abs() < NEAR;
        if !is_same {
            return Err(format!("{hours} h, day {days}: {found:?}").into());
        }
        let later = of("later", hours, days)?;
        let usual = marked as f64 / count as f64;
        let (mut fitted, mut constant) = (0.0, 0.0);
        for day in later {
            let truth = f64::from(u8::from(day.is_marked));
            let share = found.fit.probability(day.water).ok_or("no share")?;
            fitted += (share - truth).powi(2);
            constant += (usual - truth).powi(2);
        }
        let count = later.len() as f64;
        println!(
            "{hours} h, day {days}: {:.8} {:.8} in {} steps; later {} days, Brier {:.4}, of the frequency {:.4}",
            found.fit.bias,
            found.fit.slope,
            found.steps,
            later.len(),
            fitted / count,
            constant / count,
        );
    }
    Ok(())
}
