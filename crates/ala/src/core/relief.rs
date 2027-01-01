//! Wind near the real ground out of a calculation of the flow around the mountains.
//!
//! The calculation is made beforehand for a few directions of the wind. It knows only air
//! without layers of warmth and a wind that is strong enough, and it is for one wind over
//! the whole area.

use std::ops::RangeInclusive;

use thiserror::Error;

use crate::domain::Sha256Digest;
use crate::geo::{CELLS, Cell, Grid, PIXEL_M, SIDE, Zone};

const MAGIC: &[u8] = b"ALAFLOW1";
/// The directions have one step all around the circle.
const EVEN: u32 = 1;
/// The steps differ, there are more directions where the flow changes faster.
const UNEVEN: u32 = 2;
const HEADER: usize = 256;
/// EPSG code of the zone. The first libraries have zero there.
const EPSG_AT: usize = 92;
/// The end of the header holds nothing yet.
const SPARE: usize = 160;
const TRIAL: u32 = 1;
/// Numbers of directions, of both versions.
const EVEN_COUNTS: RangeInclusive<usize> = 4..=72;
const UNEVEN_COUNTS: RangeInclusive<usize> = 8..=24;
/// Of two neighbours with different steps.
const WIDEST_GAP_DEG: f64 = 45.0;
/// States of a direction: without an answer, settled and swaying a little.
const ABSENT: u32 = 0;
const SWAYS: u32 = 2;
/// Marks of a cell. The last one is a changed ground.
const UNKNOWN: u8 = 1;
const FLOWS_BACK: u8 = 2;
const ALL_MARKS: u8 = 7;
/// Bytes of one direction alone and of one cell in it: three numbers and the marks.
const DIRECTION_BYTES: usize = 8;
const CELL_BYTES: usize = 13;
/// Above the ground, both of the values and of the speed that they are parts of.
const HEIGHT_M: f64 = 10.0;
/// No wind near the ground is so many times stronger than the one over a plain.
const MOST: f32 = 10.0;
/// In degrees, the directions are kept as short numbers.
const ROUNDING_DEG: f64 = 0.01;
/// Deviations that a gust is above the mean wind.
const GUST_DEVIATIONS: f64 = 3.0;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum ReliefError {
    #[error("it is not a library of the wind")]
    Format,
    #[error("it is a library of version {0}, only {EVEN} and {UNEVEN} can be read")]
    Version(u32),
    #[error("its grid is not that of the project")]
    Grid,
    #[error("it has {actual} bytes instead of {expected}")]
    Size { expected: usize, actual: usize },
    #[error("its contents do not match their digest")]
    Digest,
    #[error("version {version} cannot have {count} directions")]
    Count { version: u32, count: usize },
    #[error("its directions do not go evenly around the circle")]
    Uneven,
    #[error("direction {0} is not a number from 0 up to 360 above the one before it")]
    Order(usize),
    #[error(
        "it has nothing between {from} and {to} degrees, at most {WIDEST_GAP_DEG} may be left out"
    )]
    Gap { from: f64, to: f64 },
    #[error("its {0} is not a possible value")]
    Value(&'static str),
}

/// Where the calculation meets the wind of the models.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// Height over the plain of the calculation at which the wind of the models is taken.
    pub height_m: f64,
    /// Up to this speed there the shape of the ground is left out, in m/s.
    pub from_ms: f64,
    /// From this speed on the wind is that of the calculation alone.
    pub full_ms: f64,
}

/// The flow in all cells for every direction.
#[derive(Debug, Clone)]
pub struct Relief {
    anchor: Anchor,
    plain_m: f64,
    /// Speed at the anchor over the one at 10 m, both over the plain.
    growth: f64,
    is_trial: bool,
    /// Where the winds come from, in degrees from 0 up to 360 and in their order.
    degrees: Vec<f64>,
    /// Empty for a direction without an answer.
    directions: Vec<Vec<Option<Parts>>>,
}

/// Parts of the speed at 10 m over the plain: along the wind and to the left of it. The
/// energy of the whirls is a part of its square.
#[derive(Debug, Clone, Copy)]
struct Parts {
    along: f32,
    left: f32,
    energy: f32,
    /// Behind a ridge, where the calculation is the least sure.
    flows_back: bool,
}

/// Wind of one model brought to the plain, between two directions of the calculation.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Flow {
    /// At 10 m over the plain, in m/s.
    speed: f64,
    /// A vector of length 1 towards the east and the north.
    towards: [f64; 2],
    /// Directions with their weights.
    sides: [(usize, f64); 2],
}

/// Wind of a cell at 10 m.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct CellWind {
    /// In m/s, towards the east and towards the north.
    pub wind: [f64; 2],
    /// Gust in m/s that the whirls give by themselves.
    pub gust: f64,
    /// In at least one of the directions that the wind is made of.
    pub flows_back: bool,
}

impl Relief {
    /// Reads the whole file and checks everything in it.
    pub fn read(bytes: &[u8], grid: Grid, anchor: Anchor) -> Result<Self, ReliefError> {
        let (header, body) = bytes.split_at_checked(HEADER).ok_or(ReliefError::Format)?;
        if !header.starts_with(MAGIC) {
            return Err(ReliefError::Format);
        }
        let version = whole(header, 8);
        let counts = match version {
            EVEN => EVEN_COUNTS,
            UNEVEN => UNEVEN_COUNTS,
            other => return Err(ReliefError::Version(other)),
        };
        if whole(header, 12) != HEADER as u32 {
            return Err(ReliefError::Format);
        }
        let place = [24, 32, 40].map(|at| double(header, at));
        let expected = [grid.west(), grid.north(), PIXEL_M].map(f64::from);
        let zone = match whole(header, EPSG_AT) {
            0 => Some(Zone::DEFAULT),
            code => Zone::from_epsg(code),
        };
        let sides = [whole(header, 16), whole(header, 20)];
        if sides != [SIDE, SIDE] || place != expected || zone != Some(grid.zone()) {
            return Err(ReliefError::Grid);
        }
        let count = whole(header, 48) as usize;
        if !counts.contains(&count) {
            return Err(ReliefError::Count { version, count });
        }
        let expected = HEADER + count * (DIRECTION_BYTES + CELL_BYTES * CELLS);
        if bytes.len() != expected {
            return Err(ReliefError::Size {
                expected,
                actual: bytes.len(),
            });
        }
        let told = header[128..160].iter();
        let told: String = told.map(|byte| format!("{byte:02x}")).collect();
        if told != Sha256Digest::of(body).to_string() {
            return Err(ReliefError::Digest);
        }

        let marks = whole(header, 52);
        ensure(marks & !TRIAL == 0, "mark")?;
        let mut spare = header[SPARE..].iter();
        ensure(spare.all(|&byte| byte == 0), "spare part")?;
        let plain_m = double(header, 56);
        ensure((0.0..=9000.0).contains(&plain_m), "height of the plain")?;
        let roughness = double(header, 64);
        ensure((1e-5..=5.0).contains(&roughness), "roughness")?;

        let (degrees, rest) = body.split_at(4 * count);
        let (states, rest) = rest.split_at(4 * count);
        let degrees: Vec<_> = (0..count).map(|number| short(degrees, number)).collect();
        let degrees = if version == EVEN {
            even(&degrees)?
        } else {
            uneven(&degrees)?
        };
        let (numbers, marks) = rest.split_at(3 * 4 * count * CELLS);
        let cells = |number: usize| {
            let state = whole(states, 4 * number);
            ensure(state <= SWAYS, "state of a direction")?;
            let cells = number * CELLS..(number + 1) * CELLS;
            let parts = cells.map(|at| {
                let of_plane = |plane: usize| short(numbers, plane * count * CELLS + at);
                parts(marks[at], [0, 1, 2].map(of_plane))
            });
            let parts = parts.collect::<Result<Vec<_>, _>>()?;
            if state != ABSENT {
                return Ok(parts);
            }
            ensure(parts.iter().all(Option::is_none), "state of a direction")?;
            Ok(Vec::new())
        };
        let directions = (0..count).map(cells).collect::<Result<_, ReliefError>>()?;
        let profile = |height: f64| ((height + roughness) / roughness).ln();
        Ok(Self {
            anchor,
            plain_m,
            growth: profile(anchor.height_m) / profile(HEIGHT_M),
            is_trial: whole(header, 52) & TRIAL != 0,
            degrees,
            directions,
        })
    }

    /// Made only to try the programs, its numbers are of no use.
    pub fn is_trial(&self) -> bool {
        self.is_trial
    }

    /// Where the wind of the models is taken, in metres above sea level.
    pub(super) fn height_m(&self) -> f64 {
        self.plain_m + self.anchor.height_m
    }

    /// Weight of the calculation at this speed of the models, from 0 to 1. It grows
    /// evenly, so that the wind does not jump between two hours.
    pub(super) fn share(&self, speed_ms: f64) -> f64 {
        let Anchor {
            from_ms, full_ms, ..
        } = self.anchor;
        ((speed_ms - from_ms) / (full_ms - from_ms)).clamp(0.0, 1.0)
    }

    /// Takes the wind of a model at the anchor.
    pub(super) fn flow(&self, [u, v]: [f64; 2]) -> Flow {
        let speed = u.hypot(v);
        let (towards, from_deg) = if speed > 0.0 {
            ([u / speed, v / speed], (-u).atan2(-v).to_degrees())
        } else {
            ([0.0, 0.0], self.degrees[0])
        };
        Flow {
            speed: speed / self.growth,
            towards,
            sides: sides(&self.degrees, from_deg),
        }
    }

    /// Wind of a cell, unless the calculation does not know it there. Both directions next
    /// to the wind are needed: farther ones say nothing about the flow between them.
    pub(super) fn wind(&self, flow: &Flow, cell: Cell) -> Option<CellWind> {
        // Between two directions the flow turns together with the wind of the models, so
        // its parts are joined and not the vectors.
        let [mut along, mut left, mut energy] = [0.0; 3];
        let mut flows_back = false;
        for (side, weight) in flow.sides {
            if weight == 0.0 {
                continue;
            }
            // A direction without an answer has no cells at all.
            let parts = (*self.directions.get(side)?.get(cell.index())?)?;
            along += weight * f64::from(parts.along);
            left += weight * f64::from(parts.left);
            energy += weight * f64::from(parts.energy);
            flows_back |= parts.flows_back;
        }
        let [east, north] = flow.towards;
        let wind = [along * east - left * north, along * north + left * east];
        // The energy is that of the whirls in all three directions.
        let deviation = (2.0 * energy / 3.0).sqrt();
        Some(CellWind {
            wind: wind.map(|part| part * flow.speed),
            gust: (along.hypot(left) + GUST_DEVIATIONS * deviation) * flow.speed,
            flows_back,
        })
    }
}

fn ensure(ok: bool, what: &'static str) -> Result<(), ReliefError> {
    ok.then_some(()).ok_or(ReliefError::Value(what))
}

/// Directions of the first version without the rounding of the file.
fn even(degrees: &[f32]) -> Result<Vec<f64>, ReliefError> {
    let first = degrees.first().map_or(f64::NAN, |&one| one.into());
    let step = 360.0 / degrees.len() as f64;
    let exact: Vec<_> = (0..degrees.len())
        .map(|number| first + number as f64 * step)
        .collect();
    let mut pairs = degrees.iter().zip(&exact);
    let is_even = pairs.all(|(&one, exact)| (f64::from(one) - exact).abs() < ROUNDING_DEG);
    if (0.0..step).contains(&first) && is_even {
        Ok(exact)
    } else {
        Err(ReliefError::Uneven)
    }
}

/// Directions of the second version. The circle is closed, so the gap after the last one
/// counts too.
fn uneven(degrees: &[f32]) -> Result<Vec<f64>, ReliefError> {
    let degrees: Vec<f64> = degrees.iter().map(|&one| one.into()).collect();
    let mut before = None;
    for (number, &one) in degrees.iter().enumerate() {
        // None of these holds for what is not a number.
        if !(0.0..360.0).contains(&one) || before.is_some_and(|before| one <= before) {
            return Err(ReliefError::Order(number));
        }
        before = Some(one);
    }
    let next = degrees.iter().cycle().skip(1);
    for (&from, &to) in degrees.iter().zip(next) {
        let whole_circle = if to <= from { 360.0 } else { 0.0 };
        if to + whole_circle - from > WIDEST_GAP_DEG {
            return Err(ReliefError::Gap { from, to });
        }
    }
    Ok(degrees)
}

/// Both neighbours of a direction with their weights. One that is met exactly has all of it.
fn sides(degrees: &[f64], from_deg: f64) -> [(usize, f64); 2] {
    let from_deg = match from_deg.rem_euclid(360.0) {
        // Rounding brings a tiny negative angle to the whole circle.
        360.0.. => 0.0,
        other => other,
    };
    let last = degrees.len() - 1;
    let after = degrees.partition_point(|&one| one <= from_deg);
    let (left, left_deg) = match after.checked_sub(1) {
        Some(left) => (left, degrees[left]),
        None => (last, degrees[last] - 360.0),
    };
    let (right, right_deg) = if after > last {
        (0, degrees[0] + 360.0)
    } else {
        (after, degrees[after])
    };
    let share = (from_deg - left_deg) / (right_deg - left_deg);
    [(left, 1.0 - share), (right, share)]
}

fn parts(marks: u8, [along, left, energy]: [f32; 3]) -> Result<Option<Parts>, ReliefError> {
    ensure(marks & !ALL_MARKS == 0, "mark of a cell")?;
    if marks & UNKNOWN != 0 {
        return Ok(None);
    }
    // None of these holds for what is not a number.
    ensure(along.abs() <= MOST && left.abs() <= MOST, "wind")?;
    ensure((0.0..=MOST).contains(&energy), "energy of the whirls")?;
    Ok(Some(Parts {
        along,
        left,
        energy,
        flows_back: marks & FLOWS_BACK != 0,
    }))
}

fn part<const N: usize>(bytes: &[u8], at: usize) -> [u8; N] {
    let mut part = [0; N];
    part.copy_from_slice(&bytes[at..at + N]);
    part
}

fn whole(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(part(bytes, at))
}

fn double(bytes: &[u8], at: usize) -> f64 {
    f64::from_le_bytes(part(bytes, at))
}

/// One of the short numbers that go one after another.
fn short(bytes: &[u8], number: usize) -> f32 {
    f32::from_le_bytes(part(bytes, 4 * number))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ELEVEN: [f64; 11] = [
        0.0, 45.0, 90.0, 135.0, 180.0, 202.5, 225.0, 247.5, 270.0, 292.5, 315.0,
    ];

    /// The cases of tools/flow/LIBRARY-2.md. Without a neighbour it has no weight.
    #[test]
    fn neighbours_are_those_of_the_description() {
        for (from_deg, left, right, share) in [
            (213.75, 202.5, Some(225.0), 0.5),
            (337.5, 315.0, Some(0.0), 0.5),
            (359.0, 315.0, Some(0.0), 0.9778),
            (22.5, 0.0, Some(45.0), 0.5),
            (247.5, 247.5, None, 0.0),
        ] {
            let [(before, rest), (after, found)] = sides(&ELEVEN, from_deg);
            assert_eq!(ELEVEN[before], left, "{from_deg}");
            assert!((found - share).abs() < 5e-5, "{from_deg}: {found}");
            assert_eq!(rest, 1.0 - found);
            match right {
                Some(right) => assert_eq!(ELEVEN[after], right, "{from_deg}"),
                None => assert_eq!(found, 0.0, "{from_deg}"),
            }
        }
    }

    #[test]
    fn whole_circle_is_the_north() {
        for from_deg in [0.0, 360.0, -360.0, -1e-20] {
            assert_eq!(sides(&ELEVEN, from_deg)[0], (0, 1.0), "{from_deg}");
        }
        // Every direction of the table is met exactly, whichever way it is told.
        for (number, one) in ELEVEN.into_iter().enumerate() {
            assert_eq!(sides(&ELEVEN, one)[0], (number, 1.0));
            assert_eq!(sides(&ELEVEN, one - 360.0)[0], (number, 1.0));
        }
        // Before the first direction goes the last one.
        let turned = [15.0, 105.0, 195.0, 285.0];
        assert_eq!(
            sides(&turned, 0.0),
            [(3, 1.0 - 75.0 / 90.0), (0, 75.0 / 90.0)]
        );
    }
}
