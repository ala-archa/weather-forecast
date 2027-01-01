use std::collections::HashSet;

use serde::Deserialize;

use super::{DecodeError, Decoder};
use crate::domain::{
    Gap, GridNode, Interval, Level, Message, Reading, SourceUnit, Statistic, Timing, UtcSecond,
};

/// Decoder of the synthetic format of the test stand, stands in for GRIB2.
#[derive(Debug, Clone, Copy)]
pub struct DemoDecoder;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    format: Format,
    run: UtcSecond,
    messages: Vec<RawMessage>,
}

#[derive(Deserialize)]
enum Format {
    #[serde(rename = "ala-demo-1")]
    V1,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawMessage {
    variable: String,
    unit: String,
    level: Level,
    member: Option<u16>,
    statistic: RawStatistic,
    start: UtcSecond,
    end: UtcSecond,
    nodes: Vec<RawNode>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
enum RawStatistic {
    Instant,
    Sum,
    Mean,
    Max,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNode {
    index: u32,
    lat: f64,
    lon: f64,
    // Without a default for the absent key: a gap has to be written explicitly.
    #[serde(deserialize_with = "Option::deserialize")]
    value: Option<f64>,
}

impl Decoder for DemoDecoder {
    fn decode(&self, bytes: &[u8]) -> Result<Vec<Message>, DecodeError> {
        let file: RawFile = serde_json::from_slice(bytes).map_err(error)?;
        let Format::V1 = file.format;
        if file.messages.is_empty() {
            return Err(error("there are no messages"));
        }
        file.messages
            .into_iter()
            .map(|raw| message(file.run, raw))
            .collect()
    }
}

fn error(reason: impl ToString) -> DecodeError {
    DecodeError(reason.to_string())
}

fn message(run: UtcSecond, raw: RawMessage) -> Result<Message, DecodeError> {
    let unit: SourceUnit = raw.unit.parse().map_err(error)?;
    let expected = match raw.variable.as_str() {
        "2t" | "2d" => SourceUnit::Kelvin,
        "10u" | "10v" | "10fg" | "u" | "v" => SourceUnit::MetrePerSecond,
        "sp" => SourceUnit::Pascal,
        "tcc" => SourceUnit::Percent,
        // Height of the model surface, it belongs to the whole run.
        "orog" | "gh" => SourceUnit::Metre,
        "tp" => SourceUnit::KilogramPerSquareMetre,
        other => return Err(error(format!("unknown variable {other:?}"))),
    };
    if unit != expected {
        return Err(error(format!("{} cannot be in {unit}", raw.variable)));
    }
    if raw.start < run {
        return Err(error("the field starts before its run"));
    }
    let over = |statistic| {
        Interval::new(raw.start, raw.end)
            .map(|interval| Timing::Over(interval, statistic))
            .map_err(error)
    };
    let timing = match raw.statistic {
        RawStatistic::Instant if raw.start == raw.end => Timing::Instant(raw.start),
        RawStatistic::Instant => return Err(error("an instant has no duration")),
        RawStatistic::Sum => over(Statistic::Sum)?,
        RawStatistic::Mean => over(Statistic::Mean)?,
        RawStatistic::Max => over(Statistic::Max)?,
    };
    Ok(Message {
        run,
        timing,
        variable: raw.variable,
        unit,
        level: raw.level,
        member: raw.member,
        nodes: nodes(raw.nodes)?,
    })
}

fn nodes(raw: Vec<RawNode>) -> Result<Vec<GridNode>, DecodeError> {
    if raw.is_empty() {
        return Err(error("there are no nodes"));
    }
    let mut seen = HashSet::new();
    raw.into_iter()
        .map(|node| {
            if !seen.insert(node.index) {
                return Err(error(format!("node {} is repeated", node.index)));
            }
            if !(-90.0..=90.0).contains(&node.lat) || !(-180.0..=360.0).contains(&node.lon) {
                return Err(error(format!("node {} is not on the globe", node.index)));
            }
            Ok(GridNode {
                index: node.index,
                lat: node.lat,
                lon: node.lon,
                value: node
                    .value
                    .map_or(Reading::Missing(Gap::Absent), Reading::Valid),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r#"{"format": "ala-demo-1", "run": "2025-12-31T18:00:00Z", "messages": [
        {"variable": "2t", "unit": "K", "level": {"above_ground_m": 2}, "member": null,
         "statistic": "instant", "start": "2025-12-31T19:00:00Z", "end": "2025-12-31T19:00:00Z",
         "nodes": [{"index": 1, "lat": 42.5, "lon": 74.5, "value": 0.0},
                   {"index": 2, "lat": 42.5, "lon": 74.75, "value": null}]},
        {"variable": "tp", "unit": "kg m**-2", "level": "surface", "member": 3,
         "statistic": "sum", "start": "2025-12-31T18:00:00Z", "end": "2025-12-31T19:00:00Z",
         "nodes": [{"index": 1, "lat": 42.5, "lon": 74.5, "value": 0.5}]}]}"#;

    #[test]
    fn reads_fields_and_keeps_gaps() {
        let messages = DemoDecoder.decode(GOOD.as_bytes()).unwrap();
        let [t, tp] = messages.as_slice() else {
            panic!("{messages:?}");
        };
        assert!(matches!(t.timing, Timing::Instant(_)));
        assert_eq!(t.level, Level::AboveGroundM(2));
        assert_eq!(t.nodes[0].value, Reading::Valid(0.0));
        assert_eq!(t.nodes[1].value, Reading::Missing(Gap::Absent));
        assert_eq!(tp.member, Some(3));
        assert!(
            matches!(tp.timing, Timing::Over(over, Statistic::Sum) if over.duration_s() == 3600)
        );
    }

    #[test]
    fn rejects_everything_else() {
        for (from, to) in [
            ("ala-demo-1", "ala-demo-2"),
            ("\"member\": 3", "\"member\": 3, \"extra\": 1"),
            ("\"K\"", "\"degC\""),
            ("\"K\"", "\"m s**-1\""),
            ("\"2t\"", "\"gust\""),
            ("\"sum\"", "\"min\""),
            ("\"sum\"", "\"instant\""),
            ("\"instant\"", "\"max\""),
            ("0.5}", "NaN}"),
            ("0.5}", "1e999}"),
            ("0.5}", "\"0.5\"}"),
            (", \"value\": 0.5", ""),
            ("\"index\": 2", "\"index\": 1"),
            (
                "\"lat\": 42.5, \"lon\": 74.75",
                "\"lat\": 92.5, \"lon\": 74.75",
            ),
            ("\"run\": \"2025-12-31T18", "\"run\": \"2025-12-31T19"),
            ("\"above_ground_m\": 2", "\"above_ground_m\": -2"),
            ("]}]}", "]}]"),
        ] {
            assert_eq!(GOOD.matches(from).count(), 1, "{from}");
            let bad = GOOD.replace(from, to);
            assert!(DemoDecoder.decode(bad.as_bytes()).is_err(), "{to}");
        }
        let empty = r#"{"format": "ala-demo-1", "run": "2025-12-31T18:00:00Z", "messages": []}"#;
        assert!(DemoDecoder.decode(empty.as_bytes()).is_err());
        assert!(DemoDecoder.decode(b"GRIB").is_err());
    }
}
