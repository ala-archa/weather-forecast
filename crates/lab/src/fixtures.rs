//! Real samples of the sources and the values that a decoder has to read from them.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

use ala::domain::{
    GridNode, Interval, Level, Message, Reading, Sha256Digest, Statistic, Timing, UtcSecond,
};
use ala::ingest::{DecodeError, Decoder};
use serde::Deserialize;

use crate::Outcome;

const SUMS: &str = "SHA256SUMS";
const MODEL_DIR: &str = "nwp/fixtures/";
const OTHERS: [&str; 4] = [
    "contracts/observations.example.json",
    "inputs/isoc.synthetic.json",
    "inputs/prometheus.synthetic.json",
    "inputs/wis2.sample.json",
];
const COORDINATE_TOLERANCE: f64 = 0.000_01;
const VALUE_TOLERANCE: f64 = 0.000_1;

/// Copies the samples out of the specification bundle, returns their number.
pub fn install(spec: &Path, dir: &Path) -> Outcome<usize> {
    let sums = read(&spec.join(SUMS))?;
    let mut own_sums = String::new();
    let mut count = 0;
    for (digest, path) in parse_sums(&String::from_utf8(sums)?)? {
        let Some(name) = sample_name(&path) else {
            continue;
        };
        let bytes = read(&spec.join(&path))?;
        verify(&path, &bytes, digest)?;
        fs::write(dir.join(name), bytes)?;
        own_sums += &format!("{digest}  {name}\n");
        count += 1;
    }
    if count <= OTHERS.len() {
        return Err("the bundle has no model samples".into());
    }
    fs::write(dir.join(SUMS), own_sums)?;
    Ok(count)
}

fn sample_name(path: &str) -> Option<&str> {
    let name = path.rsplit('/').next()?;
    let is_model = path.strip_prefix(MODEL_DIR) == Some(name) && name != "README.md";
    (is_model || OTHERS.contains(&path)).then_some(name)
}

/// Checks that all samples are present, unchanged and readable.
pub fn check(dir: &Path) -> Outcome<()> {
    let sums = parse_sums(&String::from_utf8(read(&dir.join(SUMS))?)?)?;
    let mut expected: BTreeSet<_> = sums.iter().map(|(_, name)| name.clone()).collect();
    expected.insert(SUMS.to_owned());
    let mut present = BTreeSet::new();
    for entry in fs::read_dir(dir)? {
        present.insert(entry?.file_name().to_string_lossy().into_owned());
    }
    if let Some(name) = expected.symmetric_difference(&present).next() {
        return Err(format!("{name} is missing or not expected").into());
    }
    for (digest, name) in &sums {
        let bytes = read(&dir.join(name))?;
        verify(name, &bytes, *digest)?;
        if Path::new(name)
            .extension()
            .is_some_and(|kind| kind == "json")
        {
            serde_json::from_slice::<serde::de::IgnoredAny>(&bytes)
                .map_err(|error| format!("{name}: {error}"))?;
        }
    }
    let samples = Samples::open(dir)?;
    let fields = samples.check_decoder(&samples.decoder())?;
    println!("{} fixtures are intact, {fields} fields match", sums.len());
    Ok(())
}

fn read(path: &Path) -> Outcome<Vec<u8>> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()).into())
}

fn verify(name: &str, bytes: &[u8], digest: Sha256Digest) -> Outcome<()> {
    if Sha256Digest::of(bytes) == digest {
        Ok(())
    } else {
        Err(format!("{name} is changed").into())
    }
}

fn parse_sums(text: &str) -> Outcome<Vec<(Sha256Digest, String)>> {
    text.lines()
        .map(|line| {
            let (digest, name) = line.split_once("  ").ok_or("malformed checksum list")?;
            let name = name.strip_prefix("./").unwrap_or(name);
            Ok((digest.parse()?, name.to_owned()))
        })
        .collect()
}

/// GRIB2 messages together with the reference values read by `ecCodes`.
pub struct Samples {
    samples: Vec<Sample>,
}

pub struct Sample {
    pub file: String,
    pub bytes: Vec<u8>,
    /// Only the nodes with reference values.
    pub message: Message,
}

#[derive(Deserialize)]
struct RawSample {
    file: String,
    length: usize,
    sha256: Sha256Digest,
    grib: RawKeys,
    nodes: Vec<RawNode>,
    wet_test_node: Option<RawNode>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawKeys {
    data_date: u32,
    data_time: u32,
    short_name: String,
    units: String,
    type_of_level: String,
    level: u16,
    step_type: String,
    start_step: u32,
    end_step: u32,
    perturbation_number: Option<u16>,
}

#[derive(Deserialize)]
struct RawNode {
    index: u32,
    lat: f64,
    lon: f64,
    value: f64,
}

impl Samples {
    pub fn open(dir: &Path) -> Outcome<Self> {
        let raw: Vec<RawSample> = serde_json::from_slice(&read(&dir.join("expected.json"))?)?;
        let samples = raw
            .into_iter()
            .map(|raw| {
                let bytes = read(&dir.join(&raw.file))?;
                verify(&raw.file, &bytes, raw.sha256)?;
                if bytes.len() != raw.length {
                    return Err(format!("{} has a wrong length", raw.file).into());
                }
                Ok(Sample {
                    message: raw.message()?,
                    file: raw.file,
                    bytes,
                })
            })
            .collect::<Outcome<Vec<_>>>()?;
        if samples.is_empty() {
            return Err("there are no reference messages".into());
        }
        Ok(Self { samples })
    }

    pub fn iter(&self) -> impl Iterator<Item = &Sample> {
        self.samples.iter()
    }

    /// Stands in for a GRIB2 decoder and knows only these samples.
    pub fn decoder(&self) -> FixtureDecoder<'_> {
        FixtureDecoder(self)
    }

    /// The acceptance test of any GRIB2 decoder. Returns the number of checked fields.
    pub fn check_decoder(&self, decoder: &impl Decoder) -> Outcome<usize> {
        for sample in &self.samples {
            let decoded = decoder.decode(&sample.bytes)?;
            let [actual] = decoded.as_slice() else {
                return Err(format!("{}: {} fields, not one", sample.file, decoded.len()).into());
            };
            compare(actual, &sample.message)
                .map_err(|reason| format!("{}: {reason}", sample.file))?;
        }
        Ok(self.samples.len())
    }
}

fn compare(actual: &Message, expected: &Message) -> Result<(), String> {
    let keys = |message: &Message| Message {
        nodes: Vec::new(),
        ..message.clone()
    };
    if keys(actual) != keys(expected) {
        return Err(format!(
            "{:?} instead of {:?}",
            keys(actual),
            keys(expected)
        ));
    }
    for node in &expected.nodes {
        let found = actual
            .nodes
            .iter()
            .find(|other| other.index == node.index)
            .ok_or_else(|| format!("node {} is absent", node.index))?;
        let same = close(found.lat, node.lat, COORDINATE_TOLERANCE)
            && close(found.lon, node.lon, COORDINATE_TOLERANCE)
            && match (found.value.usable(), node.value.usable()) {
                (Some(found), Some(value)) => close(*found, *value, VALUE_TOLERANCE),
                _ => false,
            };
        if !same {
            return Err(format!("{found:?} instead of {node:?}"));
        }
    }
    Ok(())
}

fn close(left: f64, right: f64, tolerance: f64) -> bool {
    (left - right).abs() <= tolerance
}

impl RawSample {
    fn message(&self) -> Outcome<Message> {
        let keys = &self.grib;
        let run = run_time(keys.data_date, keys.data_time)?;
        let step = |hours: u32| run.checked_add(i64::from(hours) * 3600);
        let (start, end) = (step(keys.start_step)?, step(keys.end_step)?);
        let timing = match keys.step_type.as_str() {
            "instant" if start == end => Timing::Instant(end),
            "accum" => Timing::Over(Interval::new(start, end)?, Statistic::Sum),
            other => return Err(format!("{}: unsupported step type {other}", self.file).into()),
        };
        let level = match keys.type_of_level.as_str() {
            "surface" => Level::Surface,
            "isobaricInhPa" => Level::PressureHpa(keys.level),
            other => return Err(format!("{}: unsupported level {other}", self.file).into()),
        };
        Ok(Message {
            run,
            timing,
            variable: keys.short_name.clone(),
            unit: keys.units.parse()?,
            level,
            member: keys.perturbation_number,
            nodes: self
                .nodes
                .iter()
                .chain(&self.wet_test_node)
                .map(|node| GridNode {
                    index: node.index,
                    lat: node.lat,
                    lon: node.lon,
                    value: Reading::Valid(node.value),
                })
                .collect(),
        })
    }
}

/// From `20261229` and `1200`.
fn run_time(date: u32, time: u32) -> Outcome<UtcSecond> {
    let (year, month, day) = (date / 10_000, date / 100 % 100, date % 100);
    let (hour, minute) = (time / 100, time % 100);
    let text = format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:00Z");
    Ok(text.parse()?)
}

/// Returns the reference values of a known message and refuses anything else, so it
/// can never pass one real hour for another.
pub struct FixtureDecoder<'a>(&'a Samples);

impl Decoder for FixtureDecoder<'_> {
    fn decode(&self, bytes: &[u8]) -> Result<Vec<Message>, DecodeError> {
        self.0
            .iter()
            .find(|sample| sample.bytes == bytes)
            .map(|sample| vec![sample.message.clone()])
            .ok_or_else(|| DecodeError("this message is not one of the samples".to_owned()))
    }
}
