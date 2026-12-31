use std::str::FromStr;

use serde::{Deserialize, Deserializer, de};

use ala::domain::UtcSecond;

use super::{ByteRange, Index, IndexError, decimal, lines, start};

/// Type of the control of an ensemble.
pub const CONTROL: &str = "cf";

/// Names are those of the index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EcmwfKey {
    pub run: UtcSecond,
    pub step_h: u32,
    /// `od` for IFS, `ai` for AIFS.
    pub class: String,
    pub stream: String,
    /// `fc`, `cf` or `pf`.
    pub kind: String,
    pub parameter: String,
    /// `sfc` for the surface, `pl` for a level of pressure in hPa.
    pub level_type: String,
    pub level: Option<u32>,
    pub member: Option<u8>,
}

/// Numbers of the index are written as text, but that is not promised.
#[derive(Deserialize)]
struct EcmwfLine {
    date: Text,
    time: Text,
    step: Text,
    class: String,
    stream: String,
    #[serde(rename = "type")]
    kind: String,
    param: String,
    levtype: String,
    levelist: Option<Text>,
    number: Option<Text>,
    #[serde(rename = "_offset")]
    offset: u64,
    #[serde(rename = "_length")]
    length: u64,
}

struct Text(String);

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match serde_json::Value::deserialize(deserializer)? {
            serde_json::Value::String(text) => Ok(Self(text)),
            serde_json::Value::Number(number) => Ok(Self(number.to_string())),
            _ => Err(de::Error::custom("neither text nor a number")),
        }
    }
}

impl Index<EcmwfKey> {
    /// Every field is there once, of two controls or members nobody knows the right one.
    pub fn find(&self, key: &EcmwfKey) -> Result<ByteRange, IndexError> {
        self.only(key, |_, _| false)
    }

    /// Whether the ensemble has a control of its own.
    pub fn has_control(&self) -> bool {
        self.records.iter().any(|(key, _)| key.kind == CONTROL)
    }

    /// Reads a whole `.index`. Without the size of the file only impossible places in it
    /// are refused.
    pub fn ecmwf(bytes: &[u8], file_bytes: Option<u64>) -> Result<Self, IndexError> {
        let file_bytes = file_bytes.unwrap_or(u64::MAX);
        let mut records = Vec::new();
        for (line, text) in lines(bytes)? {
            let record = ecmwf_record(text, file_bytes)
                .map_err(|reason| IndexError::Line { line, reason })?;
            records.push(record);
        }
        Ok(Self { records })
    }
}

fn ecmwf_record(text: &str, file_bytes: u64) -> Result<(EcmwfKey, ByteRange), String> {
    let line: EcmwfLine = serde_json::from_str(text).map_err(|error| error.to_string())?;
    // 0000, 600 and 1200 are hours with minutes.
    let hour = line.time.0.strip_suffix("00").unwrap_or(&line.time.0);
    let run = start(&line.date.0, &format!("{hour:0>2}")).ok_or("the run is not a time")?;
    let key = EcmwfKey {
        run,
        step_h: decimal(&line.step.0).ok_or("the step is not in hours")?,
        class: line.class,
        stream: line.stream,
        kind: line.kind,
        parameter: line.param,
        level_type: line.levtype,
        level: whole(line.levelist).ok_or("the level is not a number")?,
        member: whole(line.number).ok_or("the member is not a number")?,
    };
    let range = ByteRange::new(line.offset, line.length, file_bytes)?;
    Ok((key, range))
}

/// The outer option is empty when there is a text that is not a number.
fn whole<T: FromStr>(text: Option<Text>) -> Option<Option<T>> {
    match text {
        Some(text) => decimal(&text.0).map(Some),
        None => Some(None),
    }
}
