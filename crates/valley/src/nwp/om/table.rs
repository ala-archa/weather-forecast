//! Where the chunks of an array lie.

use std::ops::Range;

use super::metadata::{RawArray, place};
use super::sequence::{Steps, Width, prefix};
use super::{OmError, Parts};

/// Entries that are packed together.
const GROUP: u64 = 64;
/// Real ones have less than 100 bytes, and 64 whole entries need about 500.
const MAX_GROUP_BYTES: u64 = 4096;
/// Real ones have less than 1 kB.
const MAX_CHUNK_BYTES: u64 = 65_536;
/// The first bytes of a file are not data.
const DATA_START: u64 = 3;

/// An entry is the start of a chunk and the end of the one before, so there is one entry more
/// than chunks.
#[derive(Debug)]
pub struct Table {
    start: u64,
    group_bytes: u64,
    entries: u64,
}

impl Table {
    pub fn new(parts: &Parts, raw: &RawArray, chunks: u64) -> Result<Self, OmError> {
        let place = place(parts, raw.table_offset, raw.table_bytes, "the chunk table")?;
        let entries = chunks
            .checked_add(1)
            .ok_or(OmError::TooLarge("the number of chunks"))?;
        let groups = entries.div_ceil(GROUP);
        if !raw.table_bytes.is_multiple_of(groups) {
            return Err(OmError::Damaged("the chunk table"));
        }
        let group_bytes = raw.table_bytes / groups;
        if group_bytes > MAX_GROUP_BYTES {
            return Err(OmError::TooLarge("the chunk table"));
        }
        Ok(Self {
            start: place.start,
            group_bytes,
            entries,
        })
    }

    /// Places of the groups with both entries of a chunk, mostly it is one.
    pub fn groups(&self, chunk: u64) -> Result<impl Iterator<Item = Range<u64>>, OmError> {
        if chunk >= self.entries - 1 {
            return Err(OmError::Damaged("the number of a chunk"));
        }
        Ok((chunk / GROUP..=(chunk + 1) / GROUP).map(|group| self.place(group)))
    }

    /// Place of a chunk. It is empty when the chunk has no values.
    pub fn chunk(&self, parts: &Parts, chunk: u64) -> Result<Range<u64>, OmError> {
        let mut entries = Vec::new();
        for (group, place) in (chunk / GROUP..).zip(self.groups(chunk)?) {
            let count = GROUP.min(self.entries - group * GROUP) as usize;
            let bytes = parts.get(&place)?;
            entries.extend(prefix(
                bytes,
                count,
                Width::W64,
                Steps::Forward,
                "the chunk table",
            )?);
        }
        let in_data = |entry: &u64| (DATA_START..=self.start).contains(entry);
        if !entries.is_sorted() || !entries.iter().all(in_data) {
            return Err(OmError::Damaged("the chunk table"));
        }
        let first = (chunk % GROUP) as usize;
        let &[start, end] = entries
            .get(first..first + 2)
            .and_then(|pair| pair.first_chunk())
            .ok_or(OmError::Damaged("the chunk table"))?;
        if end - start > MAX_CHUNK_BYTES {
            return Err(OmError::TooLarge("a chunk"));
        }
        Ok(start..end)
    }

    /// The groups all have the same size, the whole table lies in the file.
    fn place(&self, group: u64) -> Range<u64> {
        let start = self.start + group * self.group_bytes;
        start..start + self.group_bytes
    }
}
