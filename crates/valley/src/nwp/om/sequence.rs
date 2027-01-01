//! Sequences of numbers: the first one and then the steps from each to the next, in blocks
//! that are packed with as few bits as their numbers need.

use super::{OmError, Reader};

const BLOCK: usize = 128;
/// Numbers of a whole block of 16 bits are dealt to so many lanes in turn.
const LANES: usize = 8;
/// As the first byte of the high parts it says that they are not packed.
const NOT_PACKED: u8 = 255;

/// Bits of a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Width {
    W16 = 16,
    W64 = 64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Steps {
    /// The number is the step.
    Forward,
    /// Odd numbers are steps back.
    Zigzag,
}

/// Exactly as many numbers as the bytes hold.
pub fn sequence(
    bytes: &[u8],
    count: usize,
    width: Width,
    steps: Steps,
    what: &'static str,
) -> Result<Vec<u64>, OmError> {
    let mut input = Reader { left: bytes, what };
    let numbers = read(&mut input, count, width, steps)?;
    input.end()?;
    Ok(numbers)
}

/// The same, but other bytes may follow.
pub fn prefix(
    bytes: &[u8],
    count: usize,
    width: Width,
    steps: Steps,
    what: &'static str,
) -> Result<Vec<u64>, OmError> {
    read(&mut Reader { left: bytes, what }, count, width, steps)
}

/// The caller limits the count, a byte may stand for 128 numbers.
fn read(input: &mut Reader, count: usize, width: Width, steps: Steps) -> Result<Vec<u64>, OmError> {
    let mut value = first(input, width)?;
    let mut values = Vec::with_capacity(count);
    values.push(value);
    while values.len() < count {
        for number in block(input, BLOCK.min(count - values.len()), width as u32)? {
            let step = match steps {
                Steps::Forward => number,
                Steps::Zigzag => number >> 1 ^ (number & 1).wrapping_neg(),
            };
            value = value.wrapping_add(step) & low_bits(width as u32);
            values.push(value);
        }
    }
    Ok(values)
}

/// The leading ones of the first byte tell the length. The order of the other bytes changes
/// from length to length.
fn first(input: &mut Reader, width: Width) -> Result<u64, OmError> {
    let head = input.byte()?;
    let high = |bits: u32| u64::from(head) & low_bits(bits);
    let value = match (head.leading_ones(), width) {
        (0, _) => high(7),
        (1, _) => high(6) << 8 | input.number(1)?,
        (2, _) => high(5) << 16 | input.number(2)?,
        (3, Width::W64) => {
            let big_endian = |all, byte: &u8| all << 8 | u64::from(*byte);
            input.take(3)?.iter().fold(high(4), big_endian)
        }
        (4, Width::W64) => high(3) << 32 | input.number(4)?,
        _ => return Err(OmError::Unsupported("the length of the first number")),
    };
    if value > low_bits(width as u32) {
        return Err(input.damaged());
    }
    Ok(value)
}

/// Up to 128 numbers below 2^width.
fn block(input: &mut Reader, count: usize, width: u32) -> Result<Vec<u64>, OmError> {
    let head = input.byte()?;
    let (kind, mut bits) = (head >> 6, u32::from(head & 63));
    let has_exceptions = matches!(kind, 1 | 2);
    // There is no other way to write 64.
    if width == 64 && bits == 63 && !has_exceptions {
        bits = 64;
    }
    if bits > width || has_exceptions && bits == width {
        return Err(input.damaged());
    }
    match kind {
        0 => base(input, count, bits, width),
        1 => with_positions(input, count, bits, width),
        2 => with_bitmap(input, count, bits, width),
        _ => {
            let number = input.number(bits.div_ceil(8) as usize)? & low_bits(bits);
            Ok(vec![number; count])
        }
    }
}

/// The exceptions are marked in a bitmap, their high parts stand before the low parts of all.
fn with_bitmap(
    input: &mut Reader,
    count: usize,
    bits: u32,
    width: u32,
) -> Result<Vec<u64>, OmError> {
    let high_bits = u32::from(input.byte()?);
    if !(1..=width - bits).contains(&high_bits) {
        return Err(input.damaged());
    }
    let bitmap = input.take(count.div_ceil(8))?;
    let marked: Vec<usize> = (0..bitmap.len() * 8)
        .filter(|number| {
            bitmap
                .get(number / 8)
                .is_some_and(|byte| byte >> (number % 8) & 1 == 1)
        })
        .collect();
    if marked.last().is_some_and(|last| *last >= count) {
        return Err(input.damaged());
    }
    let high = unpack(input, marked.len(), high_bits)?;
    let mut numbers = base(input, count, bits, width)?;
    for (position, high) in marked.into_iter().zip(high) {
        if let Some(number) = numbers.get_mut(position) {
            *number |= high << bits;
        }
    }
    Ok(numbers)
}

/// The low parts of all numbers stand first, then the high parts of the exceptions and last
/// their positions.
fn with_positions(
    input: &mut Reader,
    count: usize,
    bits: u32,
    width: u32,
) -> Result<Vec<u64>, OmError> {
    let exceptions = usize::from(input.byte()?);
    if !(1..=count).contains(&exceptions) {
        return Err(input.damaged());
    }
    let mut numbers = base(input, count, bits, width)?;
    let high = high_parts(input, exceptions, width)?;
    let mut is_taken = [false; BLOCK];
    for (position, high) in input.take(exceptions)?.iter().zip(high) {
        let position = usize::from(*position);
        let (Some(number), Some(is_taken), true) = (
            numbers.get_mut(position),
            is_taken.get_mut(position),
            high <= low_bits(width - bits),
        ) else {
            return Err(input.damaged());
        };
        if std::mem::replace(is_taken, true) {
            return Err(input.damaged());
        }
        *number |= high << bits;
    }
    Ok(numbers)
}

/// The first byte of a number tells its length, small ones have no other.
fn high_parts(input: &mut Reader, count: usize, width: u32) -> Result<Vec<u64>, OmError> {
    if input.left.first() == Some(&NOT_PACKED) {
        input.byte()?;
        return (0..count)
            .map(|_| input.number(width as usize / 8))
            .collect();
    }
    (0..count)
        .map(|_| {
            let head = input.byte()?;
            let over = |start: u8| u64::from(head - start);
            Ok(match head {
                0..=176 => u64::from(head),
                177..=240 => over(177) * 256 + input.number(1)? + 177,
                241..=248 if width == 64 || head == 241 => {
                    over(241) * 65_536 + input.number(2)? + 16_561
                }
                249..=254 if width == 64 => input.number(usize::from(head - 246))?,
                _ => return Err(input.damaged()),
            })
        })
        .collect()
}

/// Numbers of `bits` bits, or the low parts of larger ones.
fn base(input: &mut Reader, count: usize, bits: u32, width: u32) -> Result<Vec<u64>, OmError> {
    if (count, width) != (BLOCK, 16) {
        return unpack(input, count, bits);
    }
    let bytes = input.take(BLOCK * bits as usize / 8)?;
    let mut numbers = vec![0; BLOCK];
    for lane in 0..LANES {
        // Every lane is packed by itself, and its 16-bit words lie between those of the others.
        let words = bytes.as_chunks::<2>().0.iter().skip(lane).step_by(LANES);
        let own: Vec<u8> = words.flatten().copied().collect();
        let mut own = Reader {
            left: &own,
            what: input.what,
        };
        let unpacked = unpack(&mut own, BLOCK / LANES, bits)?;
        let places = numbers.iter_mut().skip(lane).step_by(LANES);
        for (place, number) in places.zip(unpacked) {
            *place = number;
        }
    }
    Ok(numbers)
}

/// Numbers of `bits` bits one after another, the lowest bit is the first.
fn unpack(input: &mut Reader, count: usize, bits: u32) -> Result<Vec<u64>, OmError> {
    let bits = bits as usize;
    let bytes = input.take((count * bits).div_ceil(8))?;
    let unpacked = (0..count).map(|place| {
        let start = place * bits;
        // A number of 64 bits may touch 9 bytes.
        let touched = bytes.get(start / 8..(start + bits).div_ceil(8));
        let join = |all: u128, byte: &u8| all << 8 | u128::from(*byte);
        let word = touched.unwrap_or_default().iter().rev().fold(0, join);
        (word >> (start % 8)) as u64 & low_bits(bits as u32)
    });
    Ok(unpacked.collect())
}

/// The lowest bits set, up to all 64.
fn low_bits(bits: u32) -> u64 {
    u64::MAX.checked_shr(64 - bits).unwrap_or(0)
}
