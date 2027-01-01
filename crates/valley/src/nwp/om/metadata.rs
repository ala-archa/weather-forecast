//! The end of a file: what it holds and where.

use std::ops::Range;

use super::{OmError, Parts, Reader, number};

/// Of the metadata of an array or of a child.
const MAX_BYTES: u64 = 65_536;
const MAX_CHILDREN: u64 = 64;
const MAX_DIMS: u64 = 8;

const MAGIC: [u8; 3] = *b"OM\x03";
const TRAILER_BYTES: u64 = 24;

/// Types of elements.
pub const FLOAT: u8 = 20;
const I64_ARRAY: u8 = 18;
const I64: u8 = 7;
const STRING: u8 = 11;

/// Kinds of compression.
pub const SCALED_I16: u8 = 0;
const INTEGER: u8 = 2;
const NONE: u8 = 4;

/// Where the metadata of the root lies.
pub fn root_range(parts: &Parts) -> Result<Range<u64>, OmError> {
    let start = content_end(parts)?;
    let trailer = parts.get(&(start..parts.total)).map_err(|_| {
        // All the metadata is near, so one request is enough for it.
        OmError::Absent(parts.total.saturating_sub(super::TAIL_BYTES)..parts.total)
    })?;
    // Nobody asks for the start of a file only to see this.
    let wrong_start = parts
        .get(&(0..MAGIC.len() as u64))
        .is_ok_and(|start| start != MAGIC);
    let mut trailer = Reader {
        left: trailer,
        what: "the trailer",
    };
    if wrong_start || trailer.take(MAGIC.len())? != MAGIC || trailer.byte()? != 0 {
        return Err(OmError::Version);
    }
    trailer.take(4)?;
    let (offset, size) = (trailer.number(8)?, trailer.number(8)?);
    metadata_range(parts, offset, size)
}

/// Start of the trailer, everything else ends before it.
fn content_end(parts: &Parts) -> Result<u64, OmError> {
    parts
        .total
        .checked_sub(TRAILER_BYTES)
        .filter(|end| *end >= MAGIC.len() as u64)
        .ok_or(OmError::Version)
}

/// A place between the first bytes of the file and the trailer.
pub fn place(
    parts: &Parts,
    offset: u64,
    size: u64,
    what: &'static str,
) -> Result<Range<u64>, OmError> {
    let last = content_end(parts)?;
    let end = offset.checked_add(size).filter(|end| *end <= last);
    match end {
        Some(end) if offset >= MAGIC.len() as u64 && size > 0 => Ok(offset..end),
        _ => Err(OmError::Damaged(what)),
    }
}

fn metadata_range(parts: &Parts, offset: u64, size: u64) -> Result<Range<u64>, OmError> {
    let range = place(parts, offset, size, "the place of the metadata")?;
    if size > MAX_BYTES {
        return Err(OmError::TooLarge("the metadata"));
    }
    Ok(range)
}

/// Metadata of an array. Sizes and places in it are only what the file says, except those of
/// the dimensions and of the chunk.
#[derive(Debug)]
pub struct RawArray {
    pub table_bytes: u64,
    pub table_offset: u64,
    pub scale: f32,
    pub offset: f32,
    /// Not checked against the file yet.
    pub children: Vec<Range<u64>>,
    /// The slowest one is the first.
    pub dims: Vec<u64>,
    pub chunk: Vec<u64>,
    name: Vec<u8>,
}

impl RawArray {
    /// Only an array with this type of elements and this compression.
    pub fn read(bytes: &[u8], expected: (u8, u8)) -> Result<Self, OmError> {
        let (head, mut left) = Head::read(bytes)?;
        if (head.element, head.compression) != expected {
            return Err(OmError::Unsupported("the type of the array"));
        }
        let (table_bytes, table_offset) = (left.number(8)?, left.number(8)?);
        let dims = left.number(8)?;
        if dims > MAX_DIMS {
            return Err(OmError::Unsupported("the shape of the array"));
        }
        let scale = f32::from_bits(left.number(4)? as u32);
        let offset = f32::from_bits(left.number(4)? as u32);
        let children = children(&mut left, head.children)?;
        let (dims, chunk) = (numbers(&mut left, dims)?, numbers(&mut left, dims)?);
        let name = left.take(head.name_bytes)?.to_vec();
        left.end()?;
        if !dims
            .iter()
            .zip(&chunk)
            .all(|(dim, chunk)| (1..=*dim).contains(chunk))
        {
            return Err(OmError::Damaged("the shape of the array"));
        }
        Ok(Self {
            table_bytes,
            table_offset,
            scale,
            offset,
            children,
            dims,
            chunk,
            name,
        })
    }
}

/// The same first bytes of everything that has metadata.
struct Head {
    element: u8,
    compression: u8,
    name_bytes: usize,
    children: u64,
}

impl Head {
    fn read(bytes: &[u8]) -> Result<(Self, Reader<'_>), OmError> {
        let mut left = Reader {
            left: bytes,
            what: "the metadata",
        };
        let head = Self {
            element: left.byte()?,
            compression: left.byte()?,
            name_bytes: left.number(2)? as usize,
            children: left.number(4)?,
        };
        if head.children > MAX_CHILDREN {
            return Err(OmError::TooLarge("the number of children"));
        }
        Ok((head, left))
    }
}

fn numbers(left: &mut Reader, count: u64) -> Result<Vec<u64>, OmError> {
    (0..count).map(|_| left.number(8)).collect()
}

/// All sizes stand before all offsets.
fn children(left: &mut Reader, count: u64) -> Result<Vec<Range<u64>>, OmError> {
    let (sizes, offsets) = (numbers(left, count)?, numbers(left, count)?);
    offsets
        .into_iter()
        .zip(sizes)
        .map(|(offset, size)| Some(offset..offset.checked_add(size)?))
        .collect::<Option<_>>()
        .ok_or(OmError::Damaged("the place of a child"))
}

/// What the children say about the values of the root.
pub struct Labels {
    pub unit: Vec<u8>,
    /// Start of the run in seconds.
    pub run: i64,
    pub time: RawArray,
}

/// Children of the children are not looked at, so they cannot lead in a circle.
pub fn labels(parts: &Parts, children: &[Range<u64>]) -> Result<Labels, OmError> {
    let (mut unit, mut run, mut time) = (None, None, None);
    for child in children {
        let size = child.end.saturating_sub(child.start);
        let bytes = parts.get(&metadata_range(parts, child.start, size)?)?;
        let (head, mut left) = Head::read(bytes)?;
        let is_twice = match (head.element, head.compression) {
            (I64_ARRAY, INTEGER) => {
                let array = RawArray::read(bytes, (I64_ARRAY, INTEGER))?;
                array.name == b"time" && time.replace(array).is_some()
            }
            (element @ (I64 | STRING), NONE) => {
                self::children(&mut left, head.children)?;
                let size = if element == I64 { 8 } else { left.number(8)? };
                let size = usize::try_from(size).map_err(|_| left.damaged())?;
                let value = left.take(size)?;
                let name = left.take(head.name_bytes)?;
                left.end()?;
                match (element, name) {
                    (STRING, b"unit") => unit.replace(value.to_vec()).is_some(),
                    (I64, b"forecast_reference_time") => {
                        run.replace(number(value) as i64).is_some()
                    }
                    _ => false,
                }
            }
            _ => false,
        };
        if is_twice {
            return Err(OmError::Damaged("the list of children"));
        }
    }
    Ok(Labels {
        unit: unit.ok_or(OmError::Unsupported("a file without a unit"))?,
        run: run.ok_or(OmError::Unsupported("a file without the start of its run"))?,
        time: time.ok_or(OmError::Unsupported("a file without times"))?,
    })
}
