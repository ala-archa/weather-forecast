//! Generator of synthetic model output. None of its values is a forecast.

use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

use ala::domain::UtcHour;
use lab::Outcome;
use serde_json::{Value, json};

/// The run is that much older than the first hour of the stand.
pub const RUN_AGE_H: i64 = 6;
const LAST_HOUR: u32 = 96;
/// Four corners around the hut: index, latitude, longitude.
const NODES: [(u32, f64, f64); 4] = [
    (0, 42.75, 74.5),
    (1, 42.75, 74.75),
    (2, 42.5, 74.5),
    (3, 42.5, 74.75),
];
/// The value of this node and hour is missing.
const GAP: (u32, u32) = (3, 30);

/// Writes one file for every hour, the index comes last.
pub fn write_run(dir: &Path, run: UtcHour) -> Outcome<()> {
    let mut items = Vec::new();
    for hour in 0..=LAST_HOUR {
        let name = format!("h{hour:03}.json");
        fs::write(dir.join(&name), serde_json::to_vec(&file(run, hour)?)?)?;
        items.push(json!({
            "source": "demo-nwp",
            "key": format!("{run}/h{hour:03}"),
            "file": name,
        }));
    }
    let index = json!({ "schema": 1, "items": items });
    fs::write(dir.join("index.json"), serde_json::to_vec_pretty(&index)?)?;
    Ok(())
}

fn file(run: UtcHour, hour: u32) -> Outcome<Value> {
    let time = run.checked_add(i64::from(hour))?;
    let field = |variable: &str, unit: &str, height: u16, value: &dyn Fn(u32) -> Option<f64>| {
        json!({
            "variable": variable, "unit": unit, "level": { "above_ground_m": height },
            "member": null, "statistic": "instant",
            "start": time.to_string(), "end": time.to_string(),
            "nodes": nodes(value),
        })
    };
    // Hours of the day in Bishkek, the warmest one is 15.
    let clock = (time.start().unix() / 3600 + 6).rem_euclid(24);
    let phase = TAU * (f64::from(i32::try_from(clock)?) - 9.0) / 24.0;
    let lead = f64::from(hour);
    let mut messages = vec![
        field("2t", "K", 2, &|node| {
            let value = 266.0 + 4.0 * phase.sin() + 0.01 * lead - 0.5 * f64::from(node);
            ((node, hour) != GAP).then_some(value)
        }),
        field("10u", "m s**-1", 10, &|node| {
            Some(2.0 + phase.cos() + 0.1 * f64::from(node))
        }),
        field("10v", "m s**-1", 10, &|_| Some(-1.0 + 0.5 * phase.sin())),
    ];
    // Nothing has accumulated yet at the start of the run.
    if hour > 0 {
        messages.push(json!({
            "variable": "tp", "unit": "kg m**-2", "level": "surface",
            "member": null, "statistic": "sum",
            "start": run.to_string(), "end": time.to_string(),
            "nodes": nodes(&|_| Some(precipitation(hour))),
        }));
    }
    Ok(json!({ "format": "ala-demo-1", "run": run.to_string(), "messages": messages }))
}

/// Total since the start of the run: 0.5 mm in every hour of the wet six out of 24.
fn precipitation(hour: u32) -> f64 {
    let wet = (1..=hour).filter(|hour| (12..18).contains(&(hour % 24)));
    0.5 * f64::from(u32::try_from(wet.count()).unwrap_or(u32::MAX))
}

fn nodes(value: &dyn Fn(u32) -> Option<f64>) -> Vec<Value> {
    // Rounding hides differences between mathematical libraries.
    let round = |value: f64| (value * 1000.0).round() / 1000.0;
    NODES
        .iter()
        .map(|&(index, lat, lon)| {
            json!({ "index": index, "lat": lat, "lon": lon, "value": value(index).map(round) })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use ala::domain::{Gap, Message, Reading, Statistic, Timing};
    use ala::ingest::{Decoder, DemoDecoder};

    use super::*;

    fn decoded(hour: u32) -> Vec<Message> {
        let run = "2025-12-31T18:00:00Z".parse().unwrap();
        let bytes = serde_json::to_vec(&file(run, hour).unwrap()).unwrap();
        assert_eq!(
            bytes,
            serde_json::to_vec(&file(run, hour).unwrap()).unwrap()
        );
        DemoDecoder.decode(&bytes).unwrap()
    }

    #[test]
    fn hours_differ_and_precipitation_accumulates() {
        let mut seen = HashSet::new();
        let mut total = 0.0;
        for hour in 0..=LAST_HOUR {
            let messages = decoded(hour);
            let values: Vec<_> = messages[..3]
                .iter()
                .flat_map(|message| &message.nodes)
                .map(|node| node.value.usable().map(|value| value.to_bits()))
                .collect();
            assert!(seen.insert(values), "hour {hour} repeats another one");
            let Some(tp) = messages.get(3) else {
                assert_eq!(hour, 0);
                continue;
            };
            assert!(matches!(tp.timing, Timing::Over(over, Statistic::Sum)
                if over.duration_s() == i64::from(hour) * 3600));
            let value = *tp.nodes[0].value.usable().unwrap();
            assert!(value >= total);
            total = value;
        }
        assert_eq!(total, 12.0);
        let gap = &decoded(GAP.1)[0].nodes[GAP.0 as usize];
        assert_eq!(gap.value, Reading::Missing(Gap::Absent));
    }
}
