use serde::{Deserialize, Serialize};

use super::{Mode, Quality, RecordKey, Sha256Digest, SourceId, UtcHour, UtcInstant};

pub const SNAPSHOT_SCHEMA: u32 = 3;

/// Exact inputs of one calculation.
///
/// Holds nothing that depends on when it was built: the same events always give
/// the same bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema: u32,
    pub cutoff: UtcHour,
    pub context: SnapshotContext,
    /// Ordered by source and key, one revision of each.
    pub inputs: Vec<Input>,
    /// Records available at the cutoff but not used. Later arrivals are not listed,
    /// otherwise rebuilding an old snapshot would change it.
    pub excluded: Vec<Excluded>,
}

/// Versions and settings that the calculation depends on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SnapshotContext {
    pub mode: Mode,
    pub algorithm: String,
    pub terrain: String,
    pub ice: String,
    pub calibration: Option<String>,
    pub project_sha256: Sha256Digest,
    /// Only the digest is kept, the file names private addresses.
    pub node_sha256: Sha256Digest,
    /// Present only on the test stand.
    pub lab_sha256: Option<Sha256Digest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub source: SourceId,
    pub key: RecordKey,
    pub revision: u32,
    pub version: Option<u64>,
    pub observed_at: Option<UtcInstant>,
    pub received_at: UtcInstant,
    pub ready_at: UtcInstant,
    pub sha256: Sha256Digest,
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Excluded {
    pub source: SourceId,
    pub key: RecordKey,
    pub revision: u32,
    pub reason: Exclusion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Exclusion {
    ObservedAfterCutoff,
    Superseded,
    /// The latest revision is not good. An earlier one is not used in its place.
    #[serde(untagged)]
    Quality(Quality),
}
