use std::fmt;
use std::str::FromStr;

use thiserror::Error;

use super::text::{is_name, serde_as_text};
use super::{Sha256Digest, UtcSecond};

const SOURCE_MAX_LEN: usize = 80;
const KEY_MAX_LEN: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} is not a valid source or record name")]
pub struct RecordNameError(String);

/// Provider and product of a record.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SourceId(String);

impl FromStr for SourceId {
    type Err = RecordNameError;

    fn from_str(text: &str) -> Result<Self, RecordNameError> {
        if is_name(text, SOURCE_MAX_LEN, b"_.-") {
            Ok(Self(text.to_owned()))
        } else {
            Err(RecordNameError(text.to_owned()))
        }
    }
}

impl fmt::Display for SourceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the record describes within its source, without the revision.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RecordKey(String);

impl FromStr for RecordKey {
    type Err = RecordNameError;

    fn from_str(text: &str) -> Result<Self, RecordNameError> {
        if is_name(text, KEY_MAX_LEN, b"_.-:/=+,") {
            Ok(Self(text.to_owned()))
        } else {
            Err(RecordNameError(text.to_owned()))
        }
    }
}

impl fmt::Display for RecordKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

serde_as_text!(SourceId, RecordKey);

/// Where a record comes from. Set by the adapter, never read from its data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
    /// Prepared for the test stand.
    Demo,
    /// Received from a real source.
    Live,
}

impl fmt::Display for Origin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Demo => "demo",
            Self::Live => "live",
        })
    }
}

/// Description of received data, the bytes themselves are stored separately.
///
/// There is deliberately no arrival time: only the ledger may assign it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub origin: Origin,
    pub source: SourceId,
    pub key: RecordKey,
    /// End of the measurement, absent for model runs.
    pub observed_at: Option<UtcSecond>,
    pub sha256: Sha256Digest,
    pub bytes: u64,
}

impl Record {
    pub fn describe(
        origin: Origin,
        source: SourceId,
        key: RecordKey,
        observed_at: Option<UtcSecond>,
        content: &[u8],
    ) -> Self {
        Self {
            origin,
            source,
            key,
            observed_at,
            sha256: Sha256Digest::of(content),
            bytes: content.len() as u64,
        }
    }
}
