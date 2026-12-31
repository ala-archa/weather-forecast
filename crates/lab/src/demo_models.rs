//! Generator of synthetic runs for the forecast. They have the fields and the leads of IFS
//! at a quarter of a degree, but none of the values is a forecast.
//!
//! The weather depends only on the time and the place. So the same run is always the same,
//! and all runs agree about every hour.

use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

use ala::domain::UtcSecond;
use lab::Outcome;
use serde_json::{Value, json};

const SOURCE: &str = "ifs025";
const HOUR_S: i64 = 3600;
const RUN_PERIOD_S: i64 = 6 * HOUR_S;
const STEP_H: usize = 3;
const LAST_LEAD_H: i64 = 96;
/// Nodes around the area: the first latitude and longitude, then the side of the square.
const CORNER: [f64; 2] = [42.25, 74.25];
const SIDE: u32 = 3;
const NODE_STEP: f64 = 0.25;

/// Writes the runs that a stand can need for the given time, one file for each. The index
/// comes last.
pub fn write_runs(dir: &Path, now: UtcSecond, seconds: i64) -> Outcome<usize> {
    let last = now.unix() + seconds;
    // The latest run may have not arrived yet, then the one before it is needed.
    let first = now.unix() - now.unix().rem_euclid(RUN_PERIOD_S) - RUN_PERIOD_S;
    let mut items = Vec::new();
    for start in (first..=last).step_by(RUN_PERIOD_S as usize) {
        let run = UtcSecond::from_unix(start)?;
        let name = format!("{start}.json");
        fs::write(dir.join(&name), serde_json::to_vec(&file(run)?)?)?;
        items.push(json!({ "source": SOURCE, "key": run.to_string(), "file": name }));
    }
    let index = json!({ "schema": 1, "items": items });
    fs::write(dir.join("index.json"), serde_json::to_vec_pretty(&index)?)?;
    Ok(items.len())
}

fn file(run: UtcSecond) -> Outcome<Value> {
    let surface = field(
        "orog",
        "m",
        json!("surface"),
        [run, run],
        "instant",
        &surface_m,
    );
    let mut messages = vec![surface];
    for lead in (0..=LAST_LEAD_H).step_by(STEP_H) {
        let time = run.checked_add(lead * HOUR_S)?;
        let weather = |node| Weather::new(time.unix(), surface_m(node));
        let above = |height: u16| json!({ "above_ground_m": height });
        let mut moment = |variable, unit, level, value: &dyn Fn(Weather) -> f64| {
            let value = |node| value(weather(node));
            messages.push(field(
                variable,
                unit,
                level,
                [time, time],
                "instant",
                &value,
            ));
        };
        moment("2t", "K", above(2), &|one| one.kelvin);
        moment("2d", "K", above(2), &|one| one.kelvin - 3.0);
        moment("10u", "m s**-1", above(10), &|one| 2.0 + one.phase.cos());
        moment("10v", "m s**-1", above(10), &|one| {
            -1.0 + 0.5 * one.phase.sin()
        });
        moment("sp", "Pa", json!("surface"), &|one| one.pascals);
        moment("tcc", "%", json!("atmosphere"), &|one| {
            50.0 + 40.0 * one.phase.sin()
        });
        // Nothing has passed yet at the start of the run.
        if lead > 0 {
            let before = time.checked_add(-(STEP_H as i64) * HOUR_S)?;
            let water = water(run.unix(), time.unix());
            messages.push(field(
                "tp",
                "kg m**-2",
                json!("surface"),
                [run, time],
                "sum",
                &|_| water,
            ));
            messages.push(field(
                "10fg",
                "m s**-1",
                above(10),
                [before, time],
                "max",
                &|node| 9.0 + 3.0 * weather(node).phase.cos(),
            ));
        }
    }
    Ok(json!({ "format": "ala-demo-1", "run": run.to_string(), "messages": messages }))
}

struct Weather {
    /// Of the day in Bishkek, its warmest hour is 15.
    phase: f64,
    kelvin: f64,
    pascals: f64,
}

impl Weather {
    fn new(time: i64, height_m: f64) -> Self {
        let clock = (time / HOUR_S + 6).rem_euclid(24);
        let phase = TAU * (clock as f64 - 9.0) / 24.0;
        Self {
            phase,
            kelvin: 266.0 + 4.0 * phase.sin() - 0.0065 * (height_m - 3300.0),
            pascals: 101_325.0 * (1.0 - height_m / 44_330.0).powf(5.255),
        }
    }
}

/// Near the middle of the heights of the area, no temperature is moved further than 1200 m.
fn surface_m(node: u32) -> f64 {
    3800.0 + 40.0 * f64::from(node)
}

/// Half of a millimetre in every hour of the wet six out of 24.
fn water(from: i64, to: i64) -> f64 {
    let hours = (from / HOUR_S..to / HOUR_S).filter(|hour| (12..18).contains(&(hour % 24)));
    0.5 * hours.count() as f64
}

fn field(
    variable: &str,
    unit: &str,
    level: Value,
    [start, end]: [UtcSecond; 2],
    statistic: &str,
    value: &dyn Fn(u32) -> f64,
) -> Value {
    let nodes = (0..SIDE * SIDE).map(|node| {
        let [row, col] = [node / SIDE, node % SIDE].map(f64::from);
        // Rounding hides differences between mathematical libraries.
        let value = (value(node) * 1000.0).round() / 1000.0;
        json!({
            "index": node,
            "lat": CORNER[0] + row * NODE_STEP,
            "lon": CORNER[1] + col * NODE_STEP,
            "value": value,
        })
    });
    json!({
        "variable": variable, "unit": unit, "level": level,
        "member": null, "statistic": statistic,
        "start": start.to_string(), "end": end.to_string(),
        "nodes": nodes.collect::<Vec<_>>(),
    })
}
