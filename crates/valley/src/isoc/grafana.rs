//! Questions to the public panel of the network and its answers.

use std::collections::{BTreeMap, BTreeSet};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use thiserror::Error;

use ala::domain::{Quality, StationSample, TimeError, UtcInstant};
use ala::store::StationWindow;

const DATASOURCE: &str = "nOqid-XVk";
const BUCKET: &str = "iot_all-KG";
const MEASUREMENT: &str = "mqtt_consumer";
/// The measurements themselves.
const ROWS: &str = "A";
/// How many of them the database has, counted by it alone.
const COUNTS: &str = "B";
/// More of one series are cut off by the panel, and it says so.
const MAX_POINTS: u32 = 50_000;
/// Smallest distance of points in a picture, required but without effect on raw rows.
const POINT_MS: u32 = 60_000;
const NANOS_PER_MS: i64 = 1_000_000;
const NAME_MAX_LEN: usize = 200;
/// Of a foreign text in our messages.
const SHOWN_CHARS: usize = 200;

#[derive(Debug, Error)]
pub enum AnswerError {
    #[error("not the answer of a panel: {0}")]
    Json(#[from] serde_json::Error),
    /// Also when there are too many rows.
    #[error("the question is refused: {0:?}")]
    Refused(String),
    #[error("wrong table: {0}")]
    Table(&'static str),
    #[error("{rows} rows of {field} at {host} came, the database has {counted}")]
    Incomplete {
        field: String,
        host: String,
        rows: usize,
        counted: usize,
    },
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Some fields of one topic within a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub channel: String,
    pub fields: BTreeSet<String>,
    pub window: StationWindow,
}

/// What tells the rows of one topic apart.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Tags {
    pub field: String,
    pub host: String,
    /// All other labels, empty as long as the network has none.
    pub device: String,
}

pub type Rows = BTreeMap<Tags, Vec<StationSample>>;

impl Question {
    pub fn json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let fields: Vec<_> = self
            .fields
            .iter()
            .map(|field| format!("r._field == {}", quoted(field)))
            .collect();
        let rows = format!(
            "from(bucket: {})
 |> range(start: v.timeRangeStart, stop: v.timeRangeStop)
 |> filter(fn: (r) => r._measurement == {})
 |> filter(fn: (r) => r.topic == {} and ({}))",
            quoted(BUCKET),
            quoted(MEASUREMENT),
            quoted(&self.channel),
            fields.join(" or ")
        );
        let counts = format!("{rows}\n |> count()");
        let queries: Vec<_> = [(ROWS, rows), (COUNTS, counts)]
            .into_iter()
            .map(|(id, query)| {
                json!({
                    "refId": id,
                    "datasource": {"type": "influxdb", "uid": DATASOURCE},
                    "query": query,
                    "maxDataPoints": MAX_POINTS,
                    "intervalMs": POINT_MS,
                })
            })
            .collect();
        let ms = |seconds: i64| (i128::from(seconds) * 1000).to_string();
        serde_json::to_vec(&json!({
            "from": ms(self.window.0.unix()),
            "to": ms(self.window.1.unix()),
            "queries": queries,
        }))
    }
}

/// The names come from our own list, but a quote would change the whole question.
fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

#[derive(Deserialize)]
struct Reply {
    results: BTreeMap<String, Outcome>,
}

#[derive(Deserialize)]
struct Outcome {
    status: Option<u16>,
    error: Option<String>,
    frames: Option<Vec<Frame>>,
}

#[derive(Deserialize)]
struct Frame {
    schema: Schema,
    data: Data,
}

#[derive(Deserialize)]
struct Schema {
    #[serde(default)]
    fields: Vec<Column>,
    meta: Option<Meta>,
}

#[derive(Deserialize)]
struct Meta {
    notices: Option<Vec<Value>>,
}

#[derive(Deserialize)]
struct Column {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    labels: BTreeMap<String, String>,
}

#[derive(Deserialize)]
struct Data {
    #[serde(default)]
    values: Vec<Vec<Value>>,
    /// Parts of a millisecond for the columns with times.
    nanos: Option<Vec<Option<Vec<i64>>>>,
    /// Places of the numbers that JSON cannot write, null stands there instead.
    entities: Option<Vec<Option<Map<String, Value>>>>,
}

/// Reads all rows of an answer. Any doubt refuses all of it: a part must not pass for
/// the whole.
pub fn read(answer: &[u8], question: &Question) -> Result<Rows, AnswerError> {
    let mut reply: Reply = serde_json::from_slice(answer)?;
    let mut frames = |id| {
        let outcome = reply.results.remove(id);
        outcome
            .ok_or(AnswerError::Table("a result is missing"))
            .and_then(checked)
    };
    let (rows, counts) = (frames(ROWS)?, frames(COUNTS)?);
    let rows = read_rows(rows, question)?;
    let mut counts = read_counts(counts, question)?;
    let compared = rows
        .iter()
        .map(|(tags, samples)| (tags.clone(), samples.len(), counts.remove(tags)))
        .collect::<Vec<_>>();
    let uncounted = counts
        .into_iter()
        .map(|(tags, counted)| (tags, 0, Some(counted)));
    for (tags, rows, counted) in compared.into_iter().chain(uncounted) {
        let counted = counted.unwrap_or(0);
        if rows != counted {
            return Err(AnswerError::Incomplete {
                field: tags.field,
                host: tags.host,
                rows,
                counted,
            });
        }
    }
    Ok(rows)
}

fn checked(outcome: Outcome) -> Result<Vec<Frame>, AnswerError> {
    let refused = |text: &str| AnswerError::Refused(text.chars().take(SHOWN_CHARS).collect());
    if let Some(error) = outcome.error.filter(|error| !error.is_empty()) {
        return Err(refused(&error));
    }
    if let Some(status) = outcome.status.filter(|status| *status != 200) {
        return Err(refused(&format!("status {status}")));
    }
    let frames = outcome
        .frames
        .ok_or(AnswerError::Table("there are no tables"))?;
    let notices = frames
        .iter()
        .filter_map(|frame| frame.schema.meta.as_ref()?.notices.as_ref())
        .flatten();
    for notice in notices {
        if notice.get("severity").and_then(Value::as_str) != Some("info") {
            return Err(refused(&notice.to_string()));
        }
    }
    Ok(frames)
}

fn read_rows(frames: Vec<Frame>, question: &Question) -> Result<Rows, AnswerError> {
    let mut rows = Rows::new();
    for frame in frames {
        let columns = &frame.schema.fields;
        if columns.len() != frame.data.values.len() {
            return Err(AnswerError::Table("columns do not fit their description"));
        }
        let (Some((time, columns)), Some((times, values))) =
            (columns.split_first(), frame.data.values.split_first())
        else {
            continue;
        };
        if time.kind != "time" {
            return Err(AnswerError::Table("the first column is not a time"));
        }
        let nanos = frame.data.nanos.as_deref().and_then(|all| all.first());
        let times = read_times(times, nanos.and_then(Option::as_deref), question.window)?;
        for (number, (column, values)) in columns.iter().zip(values).enumerate() {
            if column.kind != "number" {
                return Err(AnswerError::Table("a measurement is not a number"));
            }
            if values.len() != times.len() {
                return Err(AnswerError::Table("columns have different lengths"));
            }
            let entities = frame.data.entities.as_deref();
            let entities = entities.and_then(|all| all.get(number + 1)?.as_ref());
            let tags = read_tags(column.name.clone(), &column.labels, question)?;
            let samples = rows.entry(tags).or_default();
            for (row, (&(observed_at, is_rounded), value)) in times.iter().zip(values).enumerate() {
                let (value, qc) = read_value(value, entities, row)?;
                samples.push(StationSample {
                    observed_at,
                    is_rounded,
                    value,
                    qc,
                });
            }
        }
    }
    rows.retain(|_, samples| !samples.is_empty());
    for samples in rows.values_mut() {
        samples.sort_by_key(|one| one.observed_at);
        if samples
            .windows(2)
            .any(|pair| pair[0].observed_at == pair[1].observed_at)
        {
            return Err(AnswerError::Table("one time comes twice"));
        }
    }
    Ok(rows)
}

/// The number stays exact: milliseconds and their parts are never put into a float.
fn read_times(
    times: &[Value],
    nanos: Option<&[i64]>,
    (from, to): StationWindow,
) -> Result<Vec<(UtcInstant, bool)>, AnswerError> {
    if nanos.is_some_and(|nanos| nanos.len() != times.len()) {
        return Err(AnswerError::Table("parts of milliseconds do not fit times"));
    }
    let window = UtcInstant::from(from)..UtcInstant::from(to);
    let read_one = |(row, time): (usize, &Value)| {
        let part = nanos.map_or(0, |nanos| nanos[row]);
        if !(0..NANOS_PER_MS).contains(&part) {
            return Err(AnswerError::Table("a part is longer than a millisecond"));
        }
        let time = time
            .as_i64()
            .ok_or(AnswerError::Table("a time is not a whole number"))?
            .checked_mul(NANOS_PER_MS)
            .and_then(|time| time.checked_add(part))
            .ok_or(TimeError::OutOfRange)?;
        let time = UtcInstant::from_unix_nanos(time)?;
        if !window.contains(&time) {
            return Err(AnswerError::Table("a time was not asked for"));
        }
        Ok((time, nanos.is_none()))
    };
    times.iter().enumerate().map(read_one).collect()
}

fn read_value(
    value: &Value,
    entities: Option<&Map<String, Value>>,
    row: usize,
) -> Result<(Option<f64>, Quality), AnswerError> {
    if !value.is_null() {
        let value = value
            .as_f64()
            .ok_or(AnswerError::Table("a value is not a number"))?;
        return Ok((Some(value), Quality::Ok));
    }
    let is_not_finite = entities
        .into_iter()
        .flat_map(Map::values)
        .filter_map(Value::as_array)
        .flatten()
        .any(|place| place.as_u64() == u64::try_from(row).ok());
    let qc = if is_not_finite {
        Quality::Invalid
    } else {
        Quality::Missing
    };
    Ok((None, qc))
}

fn read_tags(
    field: String,
    labels: &BTreeMap<String, String>,
    question: &Question,
) -> Result<Tags, AnswerError> {
    if !question.fields.contains(&field) || labels.get("topic") != Some(&question.channel) {
        return Err(AnswerError::Table("a series was not asked for"));
    }
    let host = labels
        .get("host")
        .ok_or(AnswerError::Table("a series has no host"))?;
    let device: Vec<_> = labels
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "topic" | "host"))
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    let device = device.join(",");
    // They get into messages and keys.
    let is_clean = |text: &str| text.len() <= NAME_MAX_LEN && !text.contains(char::is_control);
    if host.is_empty() || !is_clean(host) || !is_clean(&device) {
        return Err(AnswerError::Table("a label is not a name"));
    }
    Ok(Tags {
        field,
        host: host.clone(),
        device,
    })
}

fn read_counts(
    frames: Vec<Frame>,
    question: &Question,
) -> Result<BTreeMap<Tags, usize>, AnswerError> {
    let wrong = || AnswerError::Table("a count is not clear");
    let mut counts = BTreeMap::new();
    for frame in frames {
        for (column, values) in frame.schema.fields.into_iter().zip(frame.data.values) {
            let mut labels = column.labels;
            let field = labels.remove("_field").ok_or_else(wrong)?;
            labels.remove("_start");
            labels.remove("_stop");
            let tags = read_tags(field, &labels, question)?;
            let [count] = values.as_slice() else {
                return Err(wrong());
            };
            let count = count.as_u64().and_then(|count| usize::try_from(count).ok());
            if counts.insert(tags, count.ok_or_else(wrong)?).is_some() {
                return Err(wrong());
            }
        }
    }
    Ok(counts)
}
