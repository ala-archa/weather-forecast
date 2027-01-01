//! Releases rearranged in memory for reading one cell over all hours.
//!
//! The files are ordered by hour, so one series needs all of them. Here a compressed
//! block holds one row of the grid with every hour, and a series needs one block.

use std::collections::VecDeque;
use std::sync::Arc;

use ala::domain::Sha256Digest;
use ala::geo::{Cell, SIDE};
use ala::wire::{CellHour, Hour, HourField, PlaneField, Static};

const VALUE_BYTES: usize = 2;
const COLS: usize = SIDE as usize;
const ROW_BYTES: usize = COLS * VALUE_BYTES;
/// Rows collected during one reading of the files. Bounds the memory for a rebuild.
const BAND_ROWS: usize = 59;
/// Higher levels are slower and save almost nothing.
const LEVEL: i32 = 1;

/// All values of one release.
#[derive(Debug)]
pub struct Series {
    /// Digest of the manifest, a number alone could be used again on the stand.
    pub release: Sha256Digest,
    pub terrain: Static,
    hours: usize,
    /// Ordered by field, by column and by hour.
    rows: Vec<Box<[u8]>>,
}

impl Series {
    /// Reads every hour several times, one band of rows after another.
    ///
    /// Absent when the memory cannot be compressed, which never happens in practice.
    pub fn build<E>(
        release: Sha256Digest,
        terrain: Static,
        hours: u32,
        mut read: impl FnMut(u32) -> Result<Hour, E>,
    ) -> Result<Option<Self>, E> {
        let count = hours as usize;
        let block = HourField::ALL.len() * COLS * count * VALUE_BYTES;
        let mut rows = Vec::with_capacity(COLS);
        let mut band = vec![0; BAND_ROWS * block];
        for first in (0..SIDE as usize).step_by(BAND_ROWS) {
            let last = (first + BAND_ROWS).min(SIDE as usize);
            for offset in 0..hours {
                let hour = read(offset)?;
                for &field in HourField::ALL {
                    let plane = &hour.plane(field)[first * ROW_BYTES..last * ROW_BYTES];
                    for (row, values) in plane.as_chunks::<ROW_BYTES>().0.iter().enumerate() {
                        let mut at = row * block + place(count, field, 0, offset as usize);
                        for value in values.as_chunks::<VALUE_BYTES>().0 {
                            band[at..at + VALUE_BYTES].copy_from_slice(value);
                            at += count * VALUE_BYTES;
                        }
                    }
                }
            }
            for block in band.chunks_exact(block).take(last - first) {
                let Ok(packed) = zstd::bulk::compress(block, LEVEL) else {
                    return Ok(None);
                };
                // It has room for the worst case, many times more than it holds.
                rows.push(packed.into_boxed_slice());
            }
        }
        Ok(Some(Self {
            release,
            terrain,
            hours: count,
            rows,
        }))
    }

    /// Values of a cell for every hour of the release.
    pub fn cell(&self, cell: Cell) -> Option<Vec<CellHour>> {
        let size = HourField::ALL.len() * COLS * self.hours * VALUE_BYTES;
        let block = zstd::bulk::decompress(self.rows.get(cell.row() as usize)?, size).ok()?;
        (0..self.hours)
            .map(|hour| {
                CellHour::decode(|field| {
                    let at = place(self.hours, field, cell.col() as usize, hour);
                    Some(i16::from_le_bytes([*block.get(at)?, *block.get(at + 1)?]))
                })
            })
            .collect()
    }

    fn bytes(&self) -> usize {
        self.terrain.as_bytes().len() + self.rows.iter().map(|row| row.len()).sum::<usize>()
    }
}

/// Position of a value in the block of its row.
fn place(hours: usize, field: HourField, col: usize, hour: usize) -> usize {
    ((field.index() * COLS + col) * hours + hour) * VALUE_BYTES
}

/// The latest series within a limit of memory.
#[derive(Debug)]
pub struct Shelf<T> {
    limit: usize,
    /// The newest first, with their sizes.
    kept: VecDeque<(usize, T)>,
}

impl<T> Shelf<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            kept: VecDeque::new(),
        }
    }

    pub fn iter(&self) -> impl Iterator<Item = &T> {
        self.kept.iter().map(|(_, item)| item)
    }

    /// Removes the oldest ones to make room, `false` when there can be none.
    pub fn put(&mut self, size: usize, item: T) -> bool {
        if size > self.limit {
            return false;
        }
        self.kept.push_front((size, item));
        while self.kept.iter().map(|(size, _)| size).sum::<usize>() > self.limit {
            self.kept.pop_back();
        }
        true
    }
}

/// What is known about the releases asked for so far.
#[derive(Debug)]
pub struct Cache {
    ready: Shelf<Arc<Series>>,
    building: bool,
    /// Releases that cannot be prepared, they are still answered from the files.
    refused: VecDeque<Sha256Digest>,
}

/// More than the number of releases a node keeps.
const MAX_REFUSED: usize = 16;

impl Cache {
    pub fn new(limit: usize) -> Self {
        Self {
            ready: Shelf::new(limit),
            building: false,
            refused: VecDeque::new(),
        }
    }

    pub fn get(&self, release: Sha256Digest) -> Option<Arc<Series>> {
        self.ready
            .iter()
            .find(|series| series.release == release)
            .cloned()
    }

    /// Whether a series of this release is still to be expected.
    pub fn is_expected(&self, release: Sha256Digest) -> bool {
        self.get(release).is_none() && !self.refused.contains(&release)
    }

    /// Whether the caller has to prepare this release now. Only one is prepared at a
    /// time, and the end has to be reported.
    pub fn begin(&mut self, release: Sha256Digest) -> bool {
        let wanted = !self.building && self.is_expected(release);
        self.building |= wanted;
        wanted
    }

    /// Ends what [`Self::begin`] allowed, `false` when nothing is kept.
    pub fn end(&mut self, release: Sha256Digest, series: Option<Series>) -> bool {
        self.building = false;
        let kept = series.is_some_and(|series| {
            let size = series.bytes();
            self.ready.put(size, Arc::new(series))
        });
        if !kept {
            self.refused.push_front(release);
            self.refused.truncate(MAX_REFUSED);
        }
        kept
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::convert::Infallible;

    use ala::geo::Grid;

    use super::*;

    /// Different numbers in every place, some of them missing.
    fn sample(offset: u32) -> Hour {
        let mut hour = Hour::missing();
        for cell in Grid::cells() {
            for &field in HourField::ALL {
                let place = cell.index() * 31 + offset as usize * 17 + field.index() * 7;
                if !place.is_multiple_of(5) {
                    let code = (place % 4) as f64;
                    hour.set(field, cell, Some(code)).unwrap();
                }
            }
            let height = (cell.index() % 30_000) as f64 + f64::from(offset);
            hour.set(HourField::Freezing, cell, Some(height)).unwrap();
        }
        hour
    }

    #[test]
    fn cells_are_the_same_as_in_the_hours() {
        let hours: Vec<_> = (0..73).map(sample).collect();
        let read = |offset: u32| Ok::<_, Infallible>(hours[offset as usize].clone());
        let digest = Sha256Digest::of(b"test");
        let series = Series::build(digest, Static::missing(), 73, read);
        let series = series.unwrap().unwrap();
        // The first and the last rows of the bands, and all corners.
        for row in [0, 1, 58, 59, 117, 118, 176, 177, 233, 234] {
            for col in [0, 1, 59, 233, 234] {
                let cell = Cell::new(row, col).unwrap();
                let expected: Vec<_> = hours.iter().map(|hour| hour.cell(cell)).collect();
                assert_eq!(series.cell(cell).unwrap(), expected, "{row} {col}");
            }
        }
    }

    #[test]
    fn failed_reading_leaves_nothing() {
        let read = |offset| (offset < 5).then(Hour::missing).ok_or(offset);
        let series = Series::build(Sha256Digest::of(b""), Static::missing(), 72, read);
        assert_eq!(series.unwrap_err(), 5);
    }

    #[test]
    fn shelf_keeps_the_newest_within_its_limit() {
        let mut shelf = Shelf::new(10);
        let mut put = |size, item| {
            let kept = shelf.put(size, item);
            (kept, shelf.iter().copied().collect::<Vec<_>>())
        };
        assert_eq!(put(5, 1), (true, vec![1]));
        assert_eq!(put(5, 2), (true, vec![2, 1]));
        assert_eq!(put(11, 3), (false, vec![2, 1]));
        assert_eq!(put(6, 4), (true, vec![4]));
        assert_eq!(put(10, 5), (true, vec![5]));
    }

    #[test]
    fn one_release_is_prepared_at_a_time_and_not_again_after_a_failure() {
        let [first, second] = [b"1", b"2"].map(|name| Sha256Digest::of(name));
        let mut cache = Cache::new(0);
        assert!(cache.begin(first));
        assert!(!cache.begin(first) && !cache.begin(second));
        assert!(cache.is_expected(first));
        assert!(!cache.end(first, None));
        assert!(!cache.is_expected(first));
        assert!(!cache.begin(first));
        assert!(cache.begin(second));
    }
}
