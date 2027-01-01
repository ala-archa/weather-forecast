//! Files `.om` of Open-Meteo: one variable of a run on the whole grid, cut into chunks that
//! hold all times of a few neighbouring points.
//!
//! Nothing here asks the network. A reader gets the parts of a file that have come and says
//! which bytes it needs next. The file is not trusted: a number in it is checked before it is
//! used as a size, and whatever is not known to be right is an error.

mod metadata;
mod sequence;
mod table;

#[cfg(test)]
pub(super) mod tests;

use std::ops::Range;

use thiserror::Error;

use ala::domain::UtcSecond;

use self::metadata::{FLOAT, RawArray, SCALED_I16, root_range};
use self::sequence::{Steps, Width, sequence};
use self::table::Table;

/// The end of a file that is worth asking for first, it has all the metadata.
pub const TAIL_BYTES: u64 = 4096;
/// A file has one or a few hundred times. They are limited apart from the chunks, because
/// a point may go through many of these.
const MAX_STEPS: u64 = 10_000;
/// A chunk of one byte may say that it has any number of values.
const MAX_CHUNK_VALUES: u64 = 65_536;
/// Of 16-bit numbers, it is not scaled.
const MISSING: i16 = i16::MAX;
/// Parts that are closer are cheaper to take with one request.
const JOINED_GAP_BYTES: u64 = 4096;

#[derive(Debug, Error, PartialEq)]
pub enum OmError {
    /// Not a fault of the file, the reading goes on when they have come.
    #[error("bytes {0:?} of the file are needed")]
    Absent(Range<u64>),
    #[error("it is not an OM file of version 3")]
    Version,
    #[error("{0} is not supported")]
    Unsupported(&'static str),
    #[error("{0} is damaged")]
    Damaged(&'static str),
    #[error("{0} is too large")]
    TooLarge(&'static str),
    /// The file is good, but not the one that was asked for.
    #[error("the file has another {0}")]
    Other(&'static str),
    #[error("the file has no point {0}")]
    Point(u64),
}

/// What has come of a file so far.
pub struct Parts {
    total: u64,
    parts: Vec<(u64, Vec<u8>)>,
}

impl Parts {
    /// `total` is the size of the whole file.
    pub fn new(total: u64) -> Self {
        Self {
            total,
            parts: Vec::new(),
        }
    }

    pub fn add(&mut self, offset: u64, bytes: Vec<u8>) -> Result<(), OmError> {
        let end = offset.checked_add(bytes.len() as u64);
        if end.is_none_or(|end| end > self.total) {
            return Err(OmError::Damaged("the place of a part"));
        }
        self.parts.push((offset, bytes));
        Ok(())
    }

    fn get(&self, range: &Range<u64>) -> Result<&[u8], OmError> {
        let cut = |(offset, bytes): &(u64, Vec<u8>)| -> Option<Range<usize>> {
            let place = |at: u64| usize::try_from(at.checked_sub(*offset)?).ok();
            Some(place(range.start)?..place(range.end)?).filter(|cut| cut.end <= bytes.len())
        };
        self.parts
            .iter()
            .find_map(|part| part.1.get(cut(part)?))
            .ok_or_else(|| OmError::Absent(range.clone()))
    }
}

/// The values of a file: where they lie and how they are written.
#[derive(Debug)]
pub struct Array {
    points: u64,
    steps: u64,
    /// Of a chunk, those at the ends may have less.
    chunk_points: u64,
    chunk_steps: u64,
    table: Table,
    scale: f32,
    offset: f32,
    children: Vec<Range<u64>>,
}

impl Array {
    /// A file with another number of points has another grid.
    pub fn read(parts: &Parts, points: u64) -> Result<Self, OmError> {
        let root = root_range(parts)?;
        let raw = RawArray::read(parts.get(&root)?, (FLOAT, SCALED_I16))?;
        let (&[1, all, steps], &[1, chunk_points, chunk_steps]) = (&raw.dims[..], &raw.chunk[..])
        else {
            return Err(OmError::Unsupported("the shape of the array"));
        };
        if all != points {
            return Err(OmError::Other("grid"));
        }
        if steps > MAX_STEPS {
            return Err(OmError::TooLarge("the number of times"));
        }
        if !chunk_points
            .checked_mul(chunk_steps)
            .is_some_and(|values| values <= MAX_CHUNK_VALUES)
        {
            return Err(OmError::TooLarge("a chunk"));
        }
        let chunks = points
            .div_ceil(chunk_points)
            .checked_mul(steps.div_ceil(chunk_steps))
            .ok_or(OmError::TooLarge("the number of chunks"))?;
        let (scale, offset) = (raw.scale, raw.offset);
        let finite = |number: i16| physical(number, scale, offset).is_finite();
        if !(scale.is_finite() && scale > 0.0 && finite(i16::MIN) && finite(MISSING - 1)) {
            return Err(OmError::Damaged("the scale"));
        }
        let end = root.end;
        if raw
            .children
            .iter()
            .any(|child| child.start < end && root.start < child.end)
        {
            return Err(OmError::Damaged("the place of a child"));
        }
        Ok(Self {
            points,
            steps,
            chunk_points,
            chunk_steps,
            table: Table::new(parts, &raw, chunks)?,
            scale,
            offset,
            children: raw.children,
        })
    }

    /// The writer has rounded the values so much at most.
    pub fn packing_error(&self) -> f64 {
        0.5 / f64::from(self.scale)
    }

    /// Times of the steps. The file has to belong to this run and to have this unit.
    pub fn times(&self, parts: &Parts, run: UtcSecond, unit: &str) -> Result<Times, OmError> {
        let labels = metadata::labels(parts, &self.children)?;
        if labels.unit != unit.as_bytes() {
            return Err(OmError::Other("unit"));
        }
        if labels.run != run.unix() {
            return Err(OmError::Other("run"));
        }
        let raw = labels.time;
        if raw.dims != [self.steps] || raw.chunk != raw.dims {
            return Err(OmError::Damaged("the shape of the time"));
        }
        let bytes = parts.get(&Table::new(parts, &raw, 1)?.chunk(parts, 0)?)?;
        let numbers = sequence(
            bytes,
            self.steps as usize,
            Width::W64,
            Steps::Zigzag,
            "the time",
        )?;
        let times = numbers
            .into_iter()
            .map(|number| UtcSecond::from_unix(number as i64))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| OmError::Damaged("the time"))?;
        if !times.is_sorted_by(|one, next| one < next) {
            return Err(OmError::Damaged("the time"));
        }
        Ok(Times(times))
    }

    /// What has to be asked for before the values of the points can be read, in the order of
    /// the file. Where the chunks lie is known only after the first answer, so it takes two
    /// turns, and nothing is left after them.
    pub fn missing(&self, parts: &Parts, points: &[u64]) -> Result<Vec<Range<u64>>, OmError> {
        let mut wanted = Vec::new();
        for point in points {
            for chunk in self.chunks(*point)? {
                let before = wanted.len();
                for group in self.table.groups(chunk)? {
                    if parts.get(&group).is_err() {
                        wanted.push(group);
                    }
                }
                if wanted.len() == before {
                    let range = self.table.chunk(parts, chunk)?;
                    if !range.is_empty() && parts.get(&range).is_err() {
                        wanted.push(range);
                    }
                }
            }
        }
        wanted.sort_by_key(|range| (range.start, range.end));
        let mut joined: Vec<Range<u64>> = Vec::new();
        for range in wanted {
            match joined.last_mut() {
                Some(last) if range.start.saturating_sub(last.end) <= JOINED_GAP_BYTES => {
                    last.end = last.end.max(range.end);
                }
                _ => joined.push(range),
            }
        }
        Ok(joined)
    }

    /// Values of a point at all times. Nothing stands where the file has no value.
    pub fn values(&self, parts: &Parts, point: u64) -> Result<Vec<Option<f32>>, OmError> {
        let mut values = Vec::new();
        let first = point - point % self.chunk_points;
        let rows = self.chunk_points.min(self.points.saturating_sub(first)) as usize;
        for (number, chunk) in self.chunks(point)?.enumerate() {
            let before = number as u64 * self.chunk_steps;
            let steps = self.chunk_steps.min(self.steps.saturating_sub(before)) as usize;
            let range = self.table.chunk(parts, chunk)?;
            if range.is_empty() {
                values.resize(values.len() + steps, None);
                continue;
            }
            let differences = sequence(
                parts.get(&range)?,
                rows * steps,
                Width::W16,
                Steps::Zigzag,
                "a chunk",
            )?;
            // Every row has the differences from the row before.
            let mut row = vec![0_u16; steps];
            for next in differences
                .chunks_exact(steps)
                .take((point - first) as usize + 1)
            {
                for (value, difference) in row.iter_mut().zip(next) {
                    *value = value.wrapping_add(*difference as u16);
                }
            }
            values.extend(row.into_iter().map(|number| {
                let number = number as i16;
                (number != MISSING).then(|| physical(number, self.scale, self.offset))
            }));
        }
        Ok(values)
    }

    /// Numbers of the chunks with a point in the order of time.
    fn chunks(&self, point: u64) -> Result<Range<u64>, OmError> {
        if point >= self.points {
            return Err(OmError::Point(point));
        }
        let along_time = self.steps.div_ceil(self.chunk_steps);
        let first = point / self.chunk_points * along_time;
        Ok(first..first + along_time)
    }
}

/// In single precision and by division, as the provider does it.
fn physical(number: i16, scale: f32, offset: f32) -> f32 {
    f32::from(number) / scale - offset
}

/// Times of the steps in increasing order. They are not always an hour apart, and a file may
/// begin after the start of its run, so the number of a step says nothing about its time.
#[derive(Debug, PartialEq)]
pub struct Times(Vec<UtcSecond>);

impl Times {
    pub fn all(&self) -> &[UtcSecond] {
        &self.0
    }

    /// Number of the step with this time.
    pub fn step(&self, time: UtcSecond) -> Option<usize> {
        self.0.binary_search(&time).ok()
    }
}

/// Takes bytes from the front, never more than there are.
struct Reader<'a> {
    left: &'a [u8],
    /// What the bytes are, for the error.
    what: &'static str,
}

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Result<&'a [u8], OmError> {
        let (taken, left) = self.left.split_at_checked(count).ok_or(self.damaged())?;
        self.left = left;
        Ok(taken)
    }

    /// Little endian, of 8 bytes at most.
    fn number(&mut self, bytes: usize) -> Result<u64, OmError> {
        Ok(number(self.take(bytes)?))
    }

    fn byte(&mut self) -> Result<u8, OmError> {
        let (byte, left) = self.left.split_first().ok_or(self.damaged())?;
        self.left = left;
        Ok(*byte)
    }

    fn end(self) -> Result<(), OmError> {
        if self.left.is_empty() {
            Ok(())
        } else {
            Err(self.damaged())
        }
    }

    fn damaged(&self) -> OmError {
        OmError::Damaged(self.what)
    }
}

/// Little endian.
fn number(bytes: &[u8]) -> u64 {
    let join = |all, byte: &u8| all << 8 | u64::from(*byte);
    bytes.iter().rev().fold(0, join)
}
