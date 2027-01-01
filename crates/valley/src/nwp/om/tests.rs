//! `tests/` has parts of real files with the values that the library of the provider reads
//! from them, and small whole files for what the real ones do not have.

use std::collections::BTreeMap;
use std::fs;

use serde::Deserialize;

use super::sequence::prefix;
use super::*;

const DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src/nwp/om/tests/");
const GRID_POINTS: u64 = 6_599_680;
const TRAILER: usize = 24;

#[derive(Deserialize)]
struct Index {
    files: Vec<Case>,
}

#[derive(Deserialize)]
struct Case {
    name: String,
    total: u64,
    parts: Vec<Piece>,
    expected: String,
}

#[derive(Deserialize)]
struct Piece {
    file: String,
    offset: u64,
    length: usize,
}

#[derive(Deserialize)]
struct Expected {
    dims: [u64; 3],
    unit: Option<String>,
    forecast_reference_time: Option<i64>,
    time: Option<Vec<i64>>,
    values: BTreeMap<u64, Vec<Option<f32>>>,
}

/// A file of which only some parts are known.
#[derive(Clone)]
pub struct Remote {
    pub total: u64,
    pub parts: Vec<(u64, Vec<u8>)>,
}

impl Remote {
    fn whole(bytes: Vec<u8>) -> Self {
        Self {
            total: bytes.len() as u64,
            parts: vec![(0, bytes)],
        }
    }

    /// Bytes that nobody has kept are zeros, a request over them shows itself by its size.
    pub fn answer(&self, range: &Range<u64>) -> Vec<u8> {
        assert!(range.start < range.end && range.end <= self.total);
        let mut body = vec![0; (range.end - range.start) as usize];
        for (offset, bytes) in &self.parts {
            let start = range.start.max(*offset);
            let end = range.end.min(offset + bytes.len() as u64);
            if start < end {
                body[(start - range.start) as usize..(end - range.start) as usize]
                    .copy_from_slice(&bytes[(start - offset) as usize..(end - offset) as usize]);
            }
        }
        body
    }
}

/// What is read from a file and what it has cost.
#[derive(Debug)]
struct Taken {
    times: Option<Times>,
    values: Vec<Vec<Option<f32>>>,
    /// Besides the end of the file.
    requests: Vec<Range<u64>>,
    turns: u32,
}

/// Repeats a step until all bytes for it have come.
fn ask<T>(
    remote: &Remote,
    parts: &mut Parts,
    step: impl Fn(&Parts) -> Result<T, OmError>,
) -> Result<T, OmError> {
    for _ in 0..200 {
        match step(parts) {
            Err(OmError::Absent(range)) => {
                let body = remote.answer(&range);
                assert!(body.len() <= 1 << 16, "{range:?}");
                parts.add(range.start, body)?;
            }
            other => return other,
        }
    }
    panic!("the reader asks without end");
}

fn take(
    remote: &Remote,
    grid: u64,
    labels: Option<(i64, &str)>,
    points: &[u64],
) -> Result<Taken, OmError> {
    let mut parts = Parts::new(remote.total);
    let array = ask(remote, &mut parts, |parts| Array::read(parts, grid))?;
    let times = match labels {
        Some((run, unit)) => {
            let run = UtcSecond::from_unix(run).unwrap();
            let times = ask(remote, &mut parts, |parts| array.times(parts, run, unit))?;
            Some(times)
        }
        None => None,
    };
    let (mut requests, mut turns) = (Vec::new(), 0);
    loop {
        let missing = array.missing(&parts, points)?;
        if missing.is_empty() {
            break;
        }
        turns += 1;
        for range in missing {
            parts.add(range.start, remote.answer(&range))?;
            requests.push(range);
        }
        assert!(turns <= 2, "the reader asks without end");
    }
    let values = points.iter().map(|point| array.values(&parts, *point));
    Ok(Taken {
        times,
        values: values.collect::<Result<_, _>>()?,
        requests,
        turns,
    })
}

fn cases() -> Vec<(Case, Remote, Expected)> {
    let read = |name: &str| fs::read(format!("{DIR}{name}")).unwrap();
    let index: Index = serde_json::from_slice(&read("index.json")).unwrap();
    let all = index.files.into_iter().map(|case| {
        let parts = case.parts.iter().map(|piece| {
            let bytes = read(&piece.file);
            assert_eq!(bytes.len(), piece.length, "{}", piece.file);
            (piece.offset, bytes)
        });
        let remote = Remote {
            total: case.total,
            parts: parts.collect(),
        };
        let expected = serde_json::from_slice(&read(&case.expected)).unwrap();
        (case, remote, expected)
    });
    all.collect()
}

fn case(name: &str) -> (Remote, Expected) {
    let found = cases().into_iter().find(|(case, ..)| case.name == name);
    let (_, remote, expected) = found.unwrap();
    (remote, expected)
}

impl Expected {
    fn points(&self) -> Vec<u64> {
        self.values.keys().copied().collect()
    }

    fn take(&self, remote: &Remote) -> Result<Taken, OmError> {
        let labels = self.forecast_reference_time.zip(self.unit.as_deref());
        take(remote, self.dims[1], labels, &self.points())
    }
}

/// For the tests of the loader: a real file by its run and its variable, and times.
pub fn sample(name: &str) -> Remote {
    let mut file = case(name).0;
    // The samples were taken without it.
    file.parts.push((0, b"OM\x03".to_vec()));
    file
}

pub fn times(all: Vec<UtcSecond>) -> Times {
    Times(all)
}

fn bits(values: &[Option<f32>]) -> Vec<Option<u32>> {
    values.iter().map(|one| one.map(f32::to_bits)).collect()
}

#[test]
fn all_samples_are_read_bit_for_bit() {
    let cases = cases();
    assert_eq!(cases.len(), 22);
    for (case, remote, expected) in cases {
        let name = case.name;
        let taken = expected
            .take(&remote)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        for ((point, right), values) in expected.values.iter().zip(&taken.values) {
            assert_eq!(values.len() as u64, expected.dims[2], "{name}");
            // Of the nine points only the used hours are kept.
            assert_eq!(bits(&values[..right.len()]), bits(right), "{name}, {point}");
        }
        assert!(taken.turns <= 2, "{name}");
        let times = taken.times.map(|times| {
            let seconds = times.all().iter().map(|time| time.unix());
            seconds.collect::<Vec<_>>()
        });
        assert_eq!(times, expected.time, "{name}");
        let is_real = name.starts_with("202");
        assert_eq!(times.is_some(), is_real, "{name}");
        // Nothing but the kept parts may be needed.
        for range in taken.requests.iter().filter(|_| is_real) {
            let mut at = range.start;
            while let Some((offset, bytes)) = remote.parts.iter().find(|(offset, bytes)| {
                at < range.end && (*offset..offset + bytes.len() as u64).contains(&at)
            }) {
                at = offset + bytes.len() as u64;
            }
            assert!(at >= range.end, "{name}: {range:?}");
        }
    }
}

#[test]
fn near_requests_are_joined() {
    let (remote, expected) = case("2027010100/temperature_2m");
    let taken = expected.take(&remote).unwrap();
    // One for the table and four for the chunks of nine points.
    assert_eq!((taken.turns, taken.requests.len()), (2, 5));
    let (remote, expected) = case("2026123106/temperature_2m");
    let taken = expected.take(&remote).unwrap();
    // Two of the five chunks are neighbours.
    assert_eq!((taken.turns, taken.requests.len()), (2, 5));
}

#[test]
fn time_of_a_step_comes_from_the_file() {
    for (name, steps) in [
        (
            "2027010100/wind_gusts_10m",
            [None, Some(0), Some(89), None, Some(90), Some(143)],
        ),
        (
            "2027010100/temperature_2m",
            [Some(0), Some(1), Some(90), None, Some(91), Some(144)],
        ),
        (
            "2026123106/wind_gusts_10m",
            [None, Some(0), Some(89), None, Some(90), None],
        ),
    ] {
        let (remote, expected) = case(name);
        let times = expected.take(&remote).unwrap().times.unwrap();
        let run = UtcSecond::from_unix(expected.forecast_reference_time.unwrap()).unwrap();
        let found = [0, 1, 90, 91, 93, 360]
            .map(|lead_h| times.step(run.checked_add(lead_h * 3600).unwrap()));
        assert_eq!(found, steps, "{name}");
    }
}

#[test]
fn another_file_is_not_taken() {
    let (remote, _) = case("2027010100/temperature_2m");
    let run = 1_798_761_600;
    let taken = |grid, run, unit| take(&remote, grid, Some((run, unit)), &[915_830]).unwrap_err();
    assert_eq!(taken(GRID_POINTS - 1, run, "°C"), OmError::Other("grid"));
    assert_eq!(
        taken(GRID_POINTS, run + 21_600, "°C"),
        OmError::Other("run")
    );
    assert_eq!(taken(GRID_POINTS, run, "K"), OmError::Other("unit"));
    let outside = take(&remote, GRID_POINTS, None, &[GRID_POINTS]).unwrap_err();
    assert_eq!(outside, OmError::Point(GRID_POINTS));
    let (remote, _) = case("synthetic/offset");
    let without = take(&remote, 9, Some((run, "°C")), &[0]).unwrap_err();
    assert_eq!(without, OmError::Unsupported("a file without a unit"));
}

const W16: Width = Width::W16;
const W64: Width = Width::W64;

/// Steps as they are.
fn plain(bytes: &[u8], count: usize, width: Width) -> Result<Vec<u64>, OmError> {
    sequence(bytes, count, width, Steps::Forward, "a test")
}

#[test]
fn first_number_has_all_its_lengths() {
    for (bytes, width, value) in [
        (&[0x7F][..], W16, 0x7F),
        (&[0x83, 0xE8], W16, 1000),
        (&[0xBF, 0x01], W16, 0x3F01),
        (&[0xC0, 0x72, 0xFF], W16, 0xFF72),
        (&[0xDF, 0x01, 0x02], W64, 0x1F_0201),
        (&[0xE1, 0x02, 0x03, 0x04], W64, 0x102_0304),
        (&[0xF0, 0x92, 0x47, 0x28, 0x14], W64, 338_184_082),
        (&[0xF7, 0x01, 0x02, 0x03, 0x04], W64, 0x7_0403_0201),
    ] {
        assert_eq!(plain(bytes, 1, width), Ok(vec![value]), "{bytes:x?}");
        for length in 0..bytes.len() {
            assert!(plain(&bytes[..length], 1, width).is_err(), "{bytes:x?}");
        }
        let longer = [bytes, &[0]].concat();
        assert!(plain(&longer, 1, width).is_err(), "{bytes:x?}");
        // In a group of the table there may be more.
        assert!(prefix(&longer, 1, width, Steps::Forward, "a test").is_ok());
    }
    // 65536, and the lengths that are not for the width or not known at all.
    for bytes in [&[0xC1, 0, 0][..], &[0xE0, 0, 0, 1], &[0xF0, 1, 0, 0, 0]] {
        assert!(plain(bytes, 1, W16).is_err(), "{bytes:x?}");
    }
    for head in 0xF8..=0xFF {
        let bytes = [&[head][..], &[0; 8]].concat();
        for length in 1..=9 {
            assert!(plain(&bytes[..length], 1, W64).is_err(), "{head:x}");
        }
    }
}

#[test]
fn blocks_are_unpacked() {
    let high = 1_u64 << 63;
    for (name, bytes, width, steps) in [
        ("zeros", &[0x00][..], W16, vec![0; 5]),
        (
            "3 bits",
            &[0x03, 0b1000_1010, 0b0111_0001],
            W16,
            vec![2, 1, 6, 0, 7],
        ),
        // The bits above the third one have no meaning.
        ("constant", &[0xC3, 0xFD], W16, vec![5; 3]),
        ("constant zero", &[0xC0], W64, vec![0; 3]),
        (
            "constant of 9 bits",
            &[0xC9, 0x34, 0xFF],
            W16,
            vec![0x134; 2],
        ),
        (
            "constant of 64 bits",
            &[0xFF, 1, 0, 0, 0, 0, 0, 0, 0x80],
            W64,
            vec![high + 1],
        ),
        (
            "64 bits",
            &[0x3F, 1, 0, 0, 0, 0, 0, 0, 0x80],
            W64,
            vec![high + 1],
        ),
        // 62 bits twice, the second number touches 9 bytes.
        (
            "62 bits",
            &[0x3E, 1, 0, 0, 0, 0, 0, 0, 0x40, 1, 0, 0, 0, 0, 0, 0, 0x08],
            W64,
            vec![1, 5 + (1 << 61)],
        ),
        // Exceptions 1 and 8, their high parts of 4 bits are 5 and 10.
        (
            "bitmap",
            &[0x81, 4, 0x02, 0x01, 0xA5, 0x02, 0x01],
            W16,
            vec![0, 11, 0, 0, 0, 0, 0, 0, 21],
        ),
        (
            "positions",
            &[0x41, 2, 0b101, 7, 176, 2, 0],
            W16,
            vec![353, 0, 15],
        ),
        (
            "two bytes",
            &[0x40, 2, 177, 0, 240, 255, 0, 1],
            W16,
            vec![177, 16_560],
        ),
        (
            "three bytes",
            &[0x40, 2, 241, 0, 0, 241, 0x4E, 0xBF, 0, 1],
            W16,
            vec![16_561, 65_535],
        ),
        (
            "three bytes, more",
            &[0x40, 1, 248, 1, 0, 0],
            W64,
            vec![7 * 65_536 + 1 + 16_561],
        ),
        (
            "four bytes",
            &[0x40, 1, 249, 1, 2, 3, 0],
            W64,
            vec![0x03_0201],
        ),
        (
            "nine bytes",
            &[0x40, 1, 254, 1, 0, 0, 0, 0, 0, 0, 0x80, 0],
            W64,
            vec![high + 1],
        ),
        (
            "the mark",
            &[0x42, 2, 0b1001, 255, 1, 0, 2, 1, 0, 1],
            W16,
            vec![5, 1034],
        ),
        (
            "the long mark",
            &[0x40, 1, 255, 1, 0, 0, 0, 0, 0, 0, 0x80, 0],
            W64,
            vec![high + 1],
        ),
    ] {
        let whole = [&[0][..], bytes].concat();
        let mask = if width == W16 { 0xFFFF } else { u64::MAX };
        let mut sums = vec![0_u64];
        for step in steps {
            sums.push(sums[sums.len() - 1].wrapping_add(step) & mask);
        }
        assert_eq!(plain(&whole, sums.len(), width), Ok(sums.clone()), "{name}");
        for length in 0..whole.len() {
            assert!(
                plain(&whole[..length], sums.len(), width).is_err(),
                "{name}, {length}"
            );
        }
        let longer = [&whole[..], &[0]].concat();
        assert!(plain(&longer, sums.len(), width).is_err(), "{name}");
    }
}

#[test]
fn damaged_blocks_are_errors() {
    for (name, bytes, count, width) in [
        ("17 bits", &[0x11, 0, 0, 0][..], 1, W16),
        ("constant of 17 bits", &[0xD1, 0, 0, 0], 1, W16),
        ("no room for the high part", &[0x90, 1, 0, 0, 0], 1, W16),
        ("the same with positions", &[0x50, 1, 0, 0, 1, 0], 1, W16),
        ("high part of no bits", &[0x81, 0, 1, 0], 1, W16),
        (
            "high part of too many bits",
            &[0x81, 16, 1, 0, 0, 0],
            1,
            W16,
        ),
        (
            "a bit after the last number",
            &[0x81, 1, 0b100, 1, 0],
            2,
            W16,
        ),
        ("no exceptions", &[0x40, 0], 1, W16),
        (
            "more exceptions than numbers",
            &[0x40, 2, 1, 1, 0, 0],
            1,
            W16,
        ),
        ("position after the last number", &[0x40, 1, 1, 2], 2, W16),
        ("the same position twice", &[0x40, 2, 1, 1, 1, 1], 2, W16),
        (
            "the number has 17 bits",
            &[0x41, 1, 0, 241, 0x4E, 0xBF, 0],
            1,
            W16,
        ),
        (
            "high part over 16 bits",
            &[0x40, 1, 241, 0x4F, 0xBF, 0],
            1,
            W16,
        ),
        (
            "high part only for 64 bits",
            &[0x40, 1, 249, 1, 0, 0, 0],
            1,
            W16,
        ),
        (
            "the mark is not the first",
            &[0x40, 2, 1, 255, 0, 0, 0, 1],
            2,
            W16,
        ),
        (
            "the number has 65 bits",
            &[0x7F, 1, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0],
            1,
            W64,
        ),
    ] {
        let whole = [&[0][..], bytes].concat();
        let read = plain(&whole, count + 1, width);
        assert_eq!(read, Err(OmError::Damaged("a test")), "{name}");
    }
}

#[test]
fn whole_block_of_16_bits_has_eight_lanes() {
    // Number i is i + 1 in 9 bits. The bits are put one by one, as the format tells it.
    let mut packed = vec![0_u8; 9 * 16];
    for number in 0..128 {
        let (lane, row) = (number % 8, number / 8);
        for bit in (0..9).filter(|bit| (number + 1) >> bit & 1 == 1) {
            let at = row * 9 + bit;
            let word = at / 16 * 8 + lane;
            packed[word * 2 + at % 16 / 8] |= 1 << (at % 8);
        }
    }
    let whole = [&[0, 9][..], &packed].concat();
    let sums: Vec<u64> = (0..=128).map(|number| number * (number + 1) / 2).collect();
    assert_eq!(plain(&whole, 129, W16), Ok(sums.clone()));
    // With the width 64 there are no lanes, and the same bytes mean other numbers.
    assert_ne!(plain(&whole, 129, W64), Ok(sums));
}

#[test]
fn steps_go_back_and_over_the_end() {
    let zigzag =
        |bytes: &[u8], count, width| sequence(bytes, count, width, Steps::Zigzag, "a test");
    assert_eq!(zigzag(&[0, 0xC1, 1], 3, W16), Ok(vec![0, 65_535, 65_534]));
    assert_eq!(zigzag(&[0, 0xC1, 1], 2, W64), Ok(vec![0, u64::MAX]));
    assert_eq!(
        zigzag(&[0xC0, 0xFF, 0xFF, 0xC2, 2], 2, W16),
        Ok(vec![65_535, 0])
    );
    // Over the border of a block too.
    let sums: Vec<u64> = (0..200).collect();
    assert_eq!(zigzag(&[0, 0xC2, 2, 0xC2, 2], 200, W16), Ok(sums));
}

/// A small file with one variable, every chunk is as it is given.
struct Small {
    points: u64,
    steps: u64,
    chunk: [u64; 2],
    chunks: Vec<Vec<u8>>,
}

impl Small {
    /// Entries of the table are written with all their bits.
    fn bytes(&self) -> Vec<u8> {
        let mut bytes = b"OM\x03".to_vec();
        let mut entries = vec![3_u64];
        for chunk in &self.chunks {
            bytes.extend(chunk);
            entries.push(bytes.len() as u64);
        }
        let table = bytes.len() as u64;
        // The first number has 5 bytes, a group of 64 then needs 5 + 1 + 63 * 8.
        let groups: Vec<&[u64]> = entries.chunks(64).collect();
        for group in &groups {
            let start = bytes.len();
            bytes.push(0xF0);
            bytes.extend((group[0] as u32).to_le_bytes());
            bytes.push(0x3F);
            for pair in group.windows(2) {
                bytes.extend(pair[1].wrapping_sub(pair[0]).to_le_bytes());
            }
            bytes.resize(start + 510, 0xAA);
        }
        let root = bytes.len() as u64;
        bytes.extend([20, 0, 0, 0, 0, 0, 0, 0]);
        for number in [groups.len() as u64 * 510, table, 3] {
            bytes.extend(number.to_le_bytes());
        }
        bytes.extend(10_f32.to_le_bytes());
        bytes.extend(0_f32.to_le_bytes());
        for number in [1, self.points, self.steps, 1, self.chunk[0], self.chunk[1]] {
            bytes.extend(number.to_le_bytes());
        }
        let size = bytes.len() as u64 - root;
        bytes.extend(b"OM\x03\0\0\0\0\0");
        bytes.extend(root.to_le_bytes());
        bytes.extend(size.to_le_bytes());
        bytes
    }

    /// 130 points with two values each.
    fn many() -> Self {
        let chunks = (0..130).map(|point| match point {
            // 32767 is a gap, and -32768 an ordinary number.
            5 => vec![0xC0, 0xFF, 0x7F, 0xC1, 1],
            6 => vec![0xC0, 0x00, 0x80, 0x00],
            63 => vec![],
            _ => vec![0x80, point, 0x00],
        });
        Self {
            points: 130,
            steps: 2,
            chunk: [1, 2],
            chunks: chunks.collect(),
        }
    }
}

#[test]
fn gaps_stay_gaps_in_a_table_of_several_groups() {
    let remote = Remote::whole(Small::many().bytes());
    let points: Vec<u64> = (0..130).collect();
    let taken = take(&remote, 130, None, &points).unwrap();
    for (point, values) in points.iter().zip(&taken.values) {
        let right = match point {
            5 => [None, Some(3276.6)],
            6 => [Some(-3276.8); 2],
            63 => [None; 2],
            _ => [Some(*point as f32 / 10.0); 2],
        };
        assert_eq!(values, &right, "{point}");
    }
}

/// Offsets inside of the metadata of a root without children.
#[test]
fn damaged_metadata_is_an_error() {
    let good = Small::many().bytes();
    let trailer = good.len() - TRAILER;
    let root = trailer - 88;
    let table = root - 3 * 510;
    let huge = u64::MAX.to_le_bytes();
    use OmError::{Damaged, TooLarge, Unsupported, Version};
    let types = || Unsupported("the type of the array");
    let shape = || Unsupported("the shape of the array");
    let wrong = || Damaged("the chunk table");
    let scale = || Damaged("the scale");
    for (name, at, bytes, error) in [
        ("start", 2, &[2][..], Version),
        ("magic", trailer, b"o", Version),
        ("version 2", trailer + 2, &[2], Version),
        ("version 4", trailer + 2, &[4], Version),
        ("reserved byte", trailer + 3, &[1], Version),
        (
            "root outside",
            trailer + 8,
            &huge,
            Damaged("the place of the metadata"),
        ),
        (
            "root on the start",
            trailer + 8,
            &[2, 0],
            Damaged("the place of the metadata"),
        ),
        (
            "no root",
            trailer + 16,
            &[0],
            Damaged("the place of the metadata"),
        ),
        (
            "long root",
            trailer + 16,
            &[89],
            Damaged("the place of the metadata"),
        ),
        ("short root", trailer + 16, &[87], Damaged("the metadata")),
        ("group", root, &[0], types()),
        ("doubles", root, &[21], types()),
        ("other compression", root + 1, &[3], types()),
        ("a name", root + 2, &[1], Damaged("the metadata")),
        ("a child", root + 4, &[1], Damaged("the metadata")),
        (
            "many children",
            root + 4,
            &[255; 4],
            TooLarge("the number of children"),
        ),
        ("no table", root + 8, &[0; 8], wrong()),
        ("uneven table", root + 8, &[0xF9], wrong()),
        ("long table", root + 8, &huge, wrong()),
        ("table outside", root + 16, &huge, wrong()),
        ("many dimensions", root + 24, &huge, shape()),
        ("two dimensions", root + 24, &[2], Damaged("the metadata")),
        ("scale 0", root + 32, &[0; 4], scale()),
        (
            "negative scale",
            root + 32,
            &(-1_f32).to_le_bytes(),
            scale(),
        ),
        (
            "endless scale",
            root + 32,
            &f32::INFINITY.to_le_bytes(),
            scale(),
        ),
        ("tiny scale", root + 32, &[1, 0, 0, 0], scale()),
        ("no offset", root + 36, &f32::NAN.to_le_bytes(), scale()),
        ("two layers", root + 40, &[2], shape()),
        ("other points", root + 48, &[131], OmError::Other("grid")),
        (
            "no steps",
            root + 56,
            &[0],
            Damaged("the shape of the array"),
        ),
        (
            "many steps",
            root + 56,
            &huge,
            TooLarge("the number of times"),
        ),
        (
            "empty chunk",
            root + 72,
            &[0],
            Damaged("the shape of the array"),
        ),
        (
            "chunk over the end",
            root + 80,
            &[3],
            Damaged("the shape of the array"),
        ),
        // Entry 1 before entry 0, entries before the data and after the start of the table.
        ("step back", table + 6, &huge, wrong()),
        ("before the data", table + 1, &[2], wrong()),
        ("into the table", table + 6, &[0, 9], wrong()),
        ("group before group", table + 511, &[0, 0], wrong()),
    ] {
        let mut broken = good.clone();
        broken[at..at + bytes.len()].copy_from_slice(bytes);
        let points: Vec<u64> = (0..130).collect();
        let read = take(&Remote::whole(broken), 130, None, &points);
        assert_eq!(read.err(), Some(error), "{name}");
    }
}

#[test]
fn sizes_from_the_file_are_limited() {
    let small = |points, chunk, chunks| Small {
        points,
        steps: 2,
        chunk,
        chunks,
    };
    let read = |small: Small| take(&Remote::whole(small.bytes()), small.points, None, &[0]);
    let too_large = Some(OmError::TooLarge("a chunk"));
    // 32768 points with two values are the most, they fit in 513 bytes.
    let zeros = |values: usize| vec![0; 1 + (values - 1).div_ceil(128)];
    let most = read(small(32_768, [32_768, 2], vec![zeros(65_536)])).unwrap();
    assert_eq!(most.values, [[Some(0.0); 2]]);
    assert_eq!(
        read(small(32_769, [32_769, 2], vec![zeros(65_538)])).err(),
        too_large
    );
    // A chunk is not asked for when it is too long.
    assert_eq!(
        read(small(1, [1, 2], vec![vec![0; 65_537]])).err(),
        too_large
    );
    let long = read(small(1, [1, 2], vec![vec![0; 65_536]])).unwrap_err();
    assert_eq!(long, OmError::Damaged("a chunk"));
}

#[test]
fn damaged_children_are_errors() {
    let (remote, expected) = case("2027010100/temperature_2m");
    let (start, tail) = remote.parts[0].clone();
    let number = |at: usize| u64::from_le_bytes(tail[at..at + 8].try_into().unwrap());
    let root = (number(tail.len() - 16) - start) as usize;
    let place = |child: usize| root + 40 + 8 * (6 + child);
    let find = |name: &[u8]| {
        let is_it = |child: &usize| {
            let at = (number(place(*child)) - start) as usize;
            let end = at + number(root + 40 + 8 * child) as usize;
            usize::from(tail[at + 2]) == name.len() && tail[..end].ends_with(name)
        };
        (0..6).find(is_it).unwrap()
    };
    let (unit, time) = (find(b"unit"), find(b"time"));
    let time_at = (number(place(time)) - start) as usize;
    let unit_place = number(place(unit)).to_le_bytes();
    let unit_size = number(root + 40 + 8 * unit).to_le_bytes();
    let root_place = (start + root as u64).to_le_bytes();
    let damaged = |what| OmError::Damaged(what);
    for (name, changes, error) in [
        (
            "root",
            vec![(place(unit), root_place)],
            damaged("the place of a child"),
        ),
        (
            "end",
            vec![(place(unit), [255; 8])],
            damaged("the place of a child"),
        ),
        (
            "outside",
            vec![(place(unit), (1_u64 << 50).to_le_bytes())],
            damaged("the place of the metadata"),
        ),
        (
            "twice",
            vec![(place(time), unit_place), (root + 40 + 8 * time, unit_size)],
            damaged("the list of children"),
        ),
        (
            "times",
            vec![(time_at + 40, 144_u64.to_le_bytes())],
            damaged("the shape of the array"),
        ),
        (
            "times and chunk",
            vec![
                (time_at + 40, 144_u64.to_le_bytes()),
                (time_at + 48, 144_u64.to_le_bytes()),
            ],
            damaged("the shape of the time"),
        ),
    ] {
        let mut broken = remote.clone();
        for (at, bytes) in changes {
            broken.parts[0].1[at..at + 8].copy_from_slice(&bytes);
        }
        assert_eq!(expected.take(&broken).err(), Some(error), "{name}");
    }
}

#[test]
fn cut_files_and_chunks_are_errors() {
    for (case, remote, expected) in cases() {
        let name = case.name;
        if name.starts_with("synthetic") {
            let whole = &remote.parts[0].1;
            for length in 0..whole.len() {
                let cut = Remote::whole(whole[..length].to_vec());
                assert!(expected.take(&cut).is_err(), "{name}, {length}");
            }
            continue;
        }
        let steps = expected.dims[2] as usize;
        for (piece, (_, bytes)) in case.parts.iter().zip(&remote.parts) {
            let Some((_, chunk)) = piece.file.split_once(".chunk") else {
                continue;
            };
            let chunk: usize = chunk.trim_end_matches(".bin").parse().unwrap();
            let rows = if expected.dims[2] < 120 { 9 } else { 7 };
            let count = rows.min(GRID_POINTS as usize - chunk * rows) * steps;
            let read = |bytes: &[u8]| sequence(bytes, count, W16, Steps::Zigzag, "a chunk");
            assert!(read(bytes).is_ok(), "{}", piece.file);
            for length in 0..bytes.len() {
                assert!(read(&bytes[..length]).is_err(), "{}, {length}", piece.file);
            }
            assert!(read(&[bytes, &[0][..]].concat()).is_err(), "{}", piece.file);
        }
    }
}

#[test]
fn random_damage_never_stops_the_reader() {
    let mut seed = 20_270_101_u64;
    let mut random = |below: usize| {
        // xorshift64*
        seed ^= seed >> 12;
        seed ^= seed << 25;
        seed ^= seed >> 27;
        (seed.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as usize % below
    };
    let (mut errors, mut turns) = (0, 0);
    for (case, remote, expected) in cases() {
        for _ in 0..400 {
            let mut broken = remote.clone();
            for _ in 0..=random(4) {
                let part = random(broken.parts.len());
                let bytes = &mut broken.parts[part].1;
                // The metadata is at the end, and most of the other bytes are data.
                let last = bytes.len().min([64, 1200, usize::MAX][random(3)]);
                let at = bytes.len() - 1 - random(last);
                bytes[at] = match random(3) {
                    0 => [0, 1, 0x3F, 0x40, 0x7F, 0x80, 0xC0, 0xFF][random(8)],
                    1 => bytes[at] ^ 1 << random(8),
                    _ => random(256) as u8,
                };
            }
            turns += 1;
            match expected.take(&broken) {
                Ok(taken) => {
                    let steps = expected.dims[2] as usize;
                    let whole = taken.values.iter().all(|values| values.len() == steps);
                    assert!(whole, "{}", case.name);
                }
                Err(_) => errors += 1,
            }
        }
    }
    // Many changes only give other numbers, there is no checksum in the format.
    assert!(errors > turns / 4, "{errors} of {turns}");
    for length in 0..600 {
        let bytes: Vec<u8> = (0..length).map(|_| random(256) as u8).collect();
        for width in [W16, W64] {
            let _ = prefix(&bytes, 1015, width, Steps::Zigzag, "a test");
        }
        let _ = take(&Remote::whole(bytes), 7, None, &[0]);
    }
}
