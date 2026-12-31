use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{Quality, UtcInstant, is_name, serde_as_text};

/// Samples in one page of the journal.
pub const PAGE_SAMPLES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} must be 1 to 80 characters from a-z, A-Z, 0-9, '_', '.', '-'")]
pub struct NameError(String);

/// Any name in the observation contract: a journal, a source, a series or a unit.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Name(String);

impl FromStr for Name {
    type Err = NameError;

    fn from_str(text: &str) -> Result<Self, NameError> {
        if is_name(text, 80, b"_.-") {
            Ok(Self(text.to_owned()))
        } else {
            Err(NameError(text.to_owned()))
        }
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

serde_as_text!(Name);

/// One event of the journal. It never changes after it has got its number.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sample {
    pub id: u64,
    pub source: Name,
    pub key: Name,
    pub unit: Name,
    pub observed_at: UtcInstant,
    pub received_at: UtcInstant,
    /// An absent field is an error and not a missing value.
    #[serde(deserialize_with = "Option::deserialize")]
    pub value: Option<f64>,
    pub qc: Quality,
}

/// Camera frame that waits in the journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Frame {
    pub id: String,
    pub observed_at: UtcInstant,
    pub bytes: u64,
}

/// Consecutive events of the journal in the order of their numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// Changes when the journal is lost and numbers start again.
    pub epoch: Name,
    /// The first number that is still kept, or the next one of an empty journal.
    pub oldest: u64,
    pub next_after: u64,
    pub samples: Vec<Sample>,
    pub frames: Vec<Frame>,
}

/// Confirms that all events up to a number are kept in the valley.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ack {
    pub epoch: Name,
    pub through: u64,
}
