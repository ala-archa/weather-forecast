use std::marker::PhantomData;

use thiserror::Error;

use super::{HourField, PlaneField, StaticField};
use crate::geo::{CELLS, Cell};

/// Stored in place of a value that does not exist.
pub const MISSING: i16 = i16::MIN;

const VALUE_BYTES: usize = 2;
const PLANE_BYTES: usize = CELLS * VALUE_BYTES;

pub type Static = Planes<StaticField>;
pub type Hour = Planes<HourField>;

/// A value that the field cannot hold.
#[derive(Debug, Clone, Copy, PartialEq, Error)]
#[error("{field} at [{}, {}] cannot be {value}", cell.row(), cell.col())]
pub struct ValueError {
    pub field: &'static str,
    pub cell: Cell,
    pub value: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum PlaneError {
    #[error("object has {actual} bytes instead of {expected}")]
    Length { expected: usize, actual: usize },
    #[error("{field} has a forbidden number {stored} in cell {index}")]
    Forbidden {
        field: &'static str,
        /// Position in the plane, see [`Cell::from_index`].
        index: usize,
        stored: i16,
    },
}

/// Uncompressed object of a release.
///
/// Holds the bytes of the format itself: little-endian numbers ordered by field, by row
/// from north to south, by column from west to east.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Planes<F> {
    bytes: Vec<u8>,
    fields: PhantomData<F>,
}

impl<F: PlaneField> Planes<F> {
    /// Exact size of the object.
    pub const BYTES: usize = F::ALL.len() * PLANE_BYTES;

    /// Every value is missing until it is set.
    pub fn missing() -> Self {
        Self {
            bytes: MISSING.to_le_bytes().repeat(Self::BYTES / VALUE_BYTES),
            fields: PhantomData,
        }
    }

    /// Takes an object from outside after checking each of its numbers.
    pub fn decode(bytes: Vec<u8>) -> Result<Self, PlaneError> {
        if bytes.len() != Self::BYTES {
            return Err(PlaneError::Length {
                expected: Self::BYTES,
                actual: bytes.len(),
            });
        }
        let planes = Self {
            bytes,
            fields: PhantomData,
        };
        for &field in F::ALL {
            let spec = field.spec();
            let (numbers, _) = planes.plane(field).as_chunks::<VALUE_BYTES>();
            for (index, bytes) in numbers.iter().enumerate() {
                let stored = i16::from_le_bytes(*bytes);
                if stored != MISSING && !spec.allowed.contains(stored) {
                    return Err(PlaneError::Forbidden {
                        field: spec.id,
                        index,
                        stored,
                    });
                }
            }
        }
        Ok(planes)
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Bytes of one field for the whole grid.
    pub fn plane(&self, field: F) -> &[u8] {
        let start = field.index() * PLANE_BYTES;
        &self.bytes[start..start + PLANE_BYTES]
    }

    /// Value in the unit of the field.
    pub fn get(&self, field: F, cell: Cell) -> Option<f64> {
        // Division gives the number closest to the decimal fraction.
        self.stored(field, cell)
            .map(|stored| f64::from(stored) / f64::from(field.spec().scale))
    }

    pub(super) fn stored(&self, field: F, cell: Cell) -> Option<i16> {
        let at = offset(field, cell);
        let stored = i16::from_le_bytes([self.bytes[at], self.bytes[at + 1]]);
        (stored != MISSING).then_some(stored)
    }

    /// Stores a value in the unit of the field, percents are 0 to 100.
    ///
    /// The bounds apply to the rounded number. A value that cannot be stored becomes
    /// missing, the error is for the log.
    pub fn set(&mut self, field: F, cell: Cell, value: Option<f64>) -> Result<(), ValueError> {
        let stored = value.map(|value| quantize(field, value).ok_or(value));
        let at = offset(field, cell);
        let number = stored.and_then(Result::ok).unwrap_or(MISSING);
        self.bytes[at..at + VALUE_BYTES].copy_from_slice(&number.to_le_bytes());
        match stored {
            Some(Err(value)) => Err(ValueError {
                field: field.spec().id,
                cell,
                value,
            }),
            _ => Ok(()),
        }
    }
}

fn offset<F: PlaneField>(field: F, cell: Cell) -> usize {
    field.index() * PLANE_BYTES + cell.index() * VALUE_BYTES
}

fn quantize<F: PlaneField>(field: F, value: f64) -> Option<i16> {
    let spec = field.spec();
    if spec.allowed.is_code() && value.fract() != 0.0 {
        return None;
    }
    // Halves are rounded away from zero.
    let rounded = (value * f64::from(spec.scale)).round();
    // Also refuses NaN and the number of the missing value, so the conversion is exact.
    let max = f64::from(i16::MAX);
    if !(-max..=max).contains(&rounded) {
        return None;
    }
    let stored = rounded as i16;
    spec.allowed.contains(stored).then_some(stored)
}
