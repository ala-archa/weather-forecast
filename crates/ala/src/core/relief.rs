//! Wind near the real ground out of a calculation of the flow around the mountains.
//!
//! The calculation is made beforehand for a few directions of the wind. It knows only air
//! without layers of warmth and a wind that is strong enough, and it is for one wind over
//! the whole area.

use thiserror::Error;

use crate::domain::Sha256Digest;
use crate::geo::{CELLS, Cell, Grid, PIXEL_M, SIDE};

const MAGIC: &[u8] = b"ALAFLOW1";
const VERSION: u32 = 1;
const HEADER: usize = 256;
/// Parts of the header that hold nothing yet.
const SPARE: [(usize, usize); 2] = [(92, 96), (160, HEADER)];
const TRIAL: u32 = 1;
const MIN_DIRECTIONS: usize = 4;
const MAX_DIRECTIONS: usize = 72;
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

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ReliefError {
    #[error("it is not a library of the wind of version {VERSION}")]
    Format,
    #[error("its grid is not that of the project")]
    Grid,
    #[error("it has {actual} bytes instead of {expected}")]
    Size { expected: usize, actual: usize },
    #[error("its contents do not match their digest")]
    Digest,
    #[error("its directions do not go evenly around the circle")]
    Directions,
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
    /// Where the first wind comes from, in degrees.
    first_deg: f64,
    step_deg: f64,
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
        let sizes = [whole(header, 8), whole(header, 12)];
        if !header.starts_with(MAGIC) || sizes != [VERSION, HEADER as u32] {
            return Err(ReliefError::Format);
        }
        let place = [24, 32, 40].map(|at| double(header, at));
        let expected = [grid.west(), grid.north(), PIXEL_M].map(f64::from);
        if [whole(header, 16), whole(header, 20)] != [SIDE, SIDE] || place != expected {
            return Err(ReliefError::Grid);
        }
        let count = whole(header, 48) as usize;
        if !(MIN_DIRECTIONS..=MAX_DIRECTIONS).contains(&count) {
            return Err(ReliefError::Directions);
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
        let mut spare = SPARE.iter().flat_map(|&(from, to)| &header[from..to]);
        ensure(spare.all(|&byte| byte == 0), "spare part")?;
        let plain_m = double(header, 56);
        ensure((0.0..=9000.0).contains(&plain_m), "height of the plain")?;
        let roughness = double(header, 64);
        ensure((1e-5..=5.0).contains(&roughness), "roughness")?;

        let (degrees, rest) = body.split_at(4 * count);
        let (states, rest) = rest.split_at(4 * count);
        let (first_deg, step_deg) = circle(degrees, count)?;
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
            first_deg,
            step_deg,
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
            ([0.0, 0.0], self.first_deg)
        };
        let count = self.directions.len();
        // Rounding may bring a tiny negative angle to the whole circle.
        let place = (from_deg - self.first_deg).rem_euclid(360.0) / self.step_deg;
        let (before, share) = (place as usize % count, place.fract());
        let sides = [(before, 1.0 - share), ((before + 1) % count, share)];
        Flow {
            speed: speed / self.growth,
            towards,
            sides,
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

/// The first direction and the step to the next one.
fn circle(degrees: &[u8], count: usize) -> Result<(f64, f64), ReliefError> {
    let first = f64::from(short(degrees, 0));
    let step = 360.0 / count as f64;
    let is_even = |number| {
        let expected = first + number as f64 * step;
        (f64::from(short(degrees, number)) - expected).abs() < ROUNDING_DEG
    };
    if (0.0..step).contains(&first) && (0..count).all(is_even) {
        Ok((first, step))
    } else {
        Err(ReliefError::Directions)
    }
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
