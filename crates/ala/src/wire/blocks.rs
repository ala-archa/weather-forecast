use serde::Serialize;

use super::{Manifest, ObjectEntry, ObjectId};
use crate::domain::{Seq, Sha256Digest};

/// Objects are transferred in blocks of this size, only the last one may be shorter.
pub const BLOCK_BYTES: u32 = 262_144;

impl ObjectEntry {
    pub fn blocks(&self) -> u32 {
        self.bytes.div_ceil(BLOCK_BYTES)
    }
}

/// What a node still needs to have a release, nothing when it is whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Missing {
    pub seq: Seq,
    pub manifest_sha256: Sha256Digest,
    pub missing: Vec<MissingBlocks>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MissingBlocks {
    pub id: ObjectId,
    pub blocks: Vec<u32>,
}

impl Missing {
    /// Nothing has been received yet.
    pub fn everything(manifest: &Manifest) -> Self {
        let blocks = |entry: &ObjectEntry| MissingBlocks {
            id: entry.id,
            blocks: (0..entry.blocks()).collect(),
        };
        Self {
            seq: manifest.release().seq,
            manifest_sha256: manifest.sha256(),
            missing: manifest.objects().iter().map(blocks).collect(),
        }
    }

    pub fn nothing(seq: Seq, manifest_sha256: Sha256Digest) -> Self {
        Self {
            seq,
            manifest_sha256,
            missing: Vec::new(),
        }
    }
}
