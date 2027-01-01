use std::fmt;

use serde::{Deserialize, Serialize};

use super::{Manifest, ObjectEntry, ObjectId};
use crate::domain::{Seq, Sha256Digest};

/// Objects are transferred in blocks of this size, only the last one may be shorter.
pub const BLOCK_BYTES: u32 = 262_144;

/// Place of a block in a release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BlockId {
    pub object: ObjectId,
    /// Counted from zero.
    pub block: u32,
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.object, self.block)
    }
}

impl ObjectEntry {
    /// All blocks of the object in their order.
    pub fn blocks(&self) -> impl Iterator<Item = BlockId> + use<> {
        let object = self.id;
        (0..self.bytes.div_ceil(BLOCK_BYTES)).map(move |block| BlockId { object, block })
    }

    /// Exact size of a block, absent when the object has no such block.
    pub fn block_bytes(&self, block: u32) -> Option<u32> {
        let left = self.bytes.checked_sub(block.checked_mul(BLOCK_BYTES)?)?;
        (left > 0).then_some(left.min(BLOCK_BYTES))
    }
}

/// What a node still needs to have a release, nothing when it is whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Missing {
    pub seq: Seq,
    pub manifest_sha256: Sha256Digest,
    pub missing: Vec<MissingBlocks>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingBlocks {
    pub id: ObjectId,
    pub blocks: Vec<u32>,
}

impl Missing {
    /// Everything except the blocks that have been received.
    pub fn except(manifest: &Manifest, received: impl Fn(BlockId) -> bool) -> Self {
        let of_object = |entry: &ObjectEntry| {
            let blocks: Vec<_> = entry
                .blocks()
                .filter(|block| !received(*block))
                .map(|block| block.block)
                .collect();
            let id = entry.id;
            (!blocks.is_empty()).then_some(MissingBlocks { id, blocks })
        };
        Self {
            seq: manifest.release().seq,
            manifest_sha256: manifest.sha256(),
            missing: manifest.objects().iter().filter_map(of_object).collect(),
        }
    }

    /// Number of missing blocks.
    pub fn count(&self) -> usize {
        self.missing.iter().map(|object| object.blocks.len()).sum()
    }

    pub fn nothing(seq: Seq, manifest_sha256: Sha256Digest) -> Self {
        Self {
            seq,
            manifest_sha256,
            missing: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::OBJECT_MAX_BYTES;

    #[test]
    fn blocks_cover_the_object_exactly() {
        for (bytes, last) in [
            (1, 1),
            (BLOCK_BYTES - 1, BLOCK_BYTES - 1),
            (BLOCK_BYTES, BLOCK_BYTES),
            (BLOCK_BYTES + 1, 1),
            (4 * BLOCK_BYTES, BLOCK_BYTES),
            (OBJECT_MAX_BYTES, OBJECT_MAX_BYTES - 8 * BLOCK_BYTES),
        ] {
            let entry = ObjectEntry {
                id: ObjectId::Static,
                bytes,
                raw_bytes: 0,
                sha256: Sha256Digest::of(b""),
            };
            let sizes: Vec<_> = entry
                .blocks()
                .map(|id| entry.block_bytes(id.block).unwrap_or(0))
                .collect();
            assert_eq!(sizes.iter().sum::<u32>(), bytes);
            assert_eq!(sizes.last(), Some(&last));
            assert!(
                sizes[..sizes.len() - 1]
                    .iter()
                    .all(|size| *size == BLOCK_BYTES)
            );
            assert!(sizes.len() <= 9);
            assert_eq!(entry.block_bytes(sizes.len() as u32), None);
            assert_eq!(entry.block_bytes(u32::MAX), None);
        }
    }
}
