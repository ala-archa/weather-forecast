//! Shape of the ground in the cells of the product.
//!
//! All bearings are in degrees from the true north, clockwise.

use std::ops::RangeInclusive;

use thiserror::Error;

use super::{Cell, Grid, LonLat, PIXEL_M, ProjectionError, SIDE, Utm};

/// Distances in metres at which the surroundings are described.
pub const RADII_M: [u32; 4] = [90, 300, 1000, 3000];
/// How far the horizon is looked for.
pub const HORIZON_M: u32 = 5000;
/// Directions in which rays are sent, the first one goes to the true north.
pub const RAYS: usize = 36;
const RAY_STEP: f64 = 360.0 / RAYS as f64;
const PIXEL: f64 = PIXEL_M as f64;
/// Tangent of a slope that has no direction yet, rounding of heights is far below it.
const FLAT: f64 = 1e-3;
#[derive(Debug, Error)]
pub enum TerrainError {
    #[error("{found} heights instead of {expected}")]
    Size { expected: usize, found: usize },
}

/// Heights of the grid and of its surroundings on all sides.
#[derive(Debug, Clone)]
pub struct Heights {
    grid: Grid,
    halo: usize,
    side: usize,
    values: Vec<Option<f32>>,
}

impl Heights {
    /// Takes rows from north to south, a height that is not known is absent.
    pub fn new(grid: Grid, halo: u32, values: Vec<Option<f32>>) -> Result<Self, TerrainError> {
        let halo = halo as usize;
        let side = SIDE as usize + 2 * halo;
        let expected = side * side;
        if values.len() != expected {
            let found = values.len();
            return Err(TerrainError::Size { expected, found });
        }
        // What is not a number is not known either.
        let values = values.into_iter();
        Ok(Self {
            grid,
            halo,
            side,
            values: values
                .map(|one| one.filter(|one| one.is_finite()))
                .collect(),
        })
    }

    /// Every cell with the surroundings, rows from north to south.
    pub fn values(&self) -> &[Option<f32>] {
        &self.values
    }

    /// Slope in degrees in the same places as the heights.
    pub fn slopes(&self) -> Vec<Option<f32>> {
        let places = (0..self.side).flat_map(|row| (0..self.side).map(move |col| (row, col)));
        places
            .map(|(row, col)| gradient(self, row, col).map(slope))
            .collect()
    }

    pub fn at(&self, cell: Cell) -> Option<f32> {
        let (row, col) = self.place(cell);
        self.value(row, col).map(|height| height as f32)
    }

    fn place(&self, cell: Cell) -> (usize, usize) {
        (
            cell.row() as usize + self.halo,
            cell.col() as usize + self.halo,
        )
    }

    fn value(&self, row: usize, col: usize) -> Option<f64> {
        let index = (col < self.side).then_some(row * self.side + col)?;
        self.values.get(index).copied()?.map(f64::from)
    }

    /// Height between the centres of cells, a hole is met when it takes part.
    fn between(&self, row: f64, col: f64) -> Option<f64> {
        if row < 0.0 || col < 0.0 {
            return None;
        }
        let (top, left) = (row.floor(), col.floor());
        let (down, right) = (row - top, col - left);
        let (top, left) = (top as usize, left as usize);
        // Equal heights give exactly the same height.
        let along = |row| mix(right, self.value(row, left), || self.value(row, left + 1));
        mix(down, along(top), || along(top + 1))
    }
}

/// Value on the way from one to the other, which is not asked for at the very start.
fn mix(share: f64, one: Option<f64>, other: impl FnOnce() -> Option<f64>) -> Option<f64> {
    let one = one?;
    if share == 0.0 {
        return Some(one);
    }
    Some(one + share * (other()? - one))
}

/// Shape of the ground in one cell. Absent values need heights that are not known.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shape {
    pub slope_deg: Option<f32>,
    /// Bearing down the slope, absent on flat ground as well.
    pub aspect_deg: Option<f32>,
    /// Second derivative with the opposite sign in 1/m: a ridge is positive, a hollow negative.
    pub curvature: Option<f32>,
    /// Height above the mean of all cells within each of [`RADII_M`].
    pub above_m: [Option<f32>; RADII_M.len()],
}

/// The highest known ground in one direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reach {
    /// Angle above the level of the cell in degrees, negative when all the ground is lower.
    pub angle_deg: f32,
    /// False when a part of the ground is not known, it could be higher there.
    pub is_complete: bool,
}

/// Ground with all that is needed to describe any of its cells.
#[derive(Debug)]
pub struct Terrain {
    heights: Heights,
    sums: Sums,
}

impl Terrain {
    pub fn new(heights: Heights) -> Self {
        let sums = Sums::of(&heights);
        Self { heights, sums }
    }

    pub fn heights(&self) -> &Heights {
        &self.heights
    }

    pub fn shape(&self, cell: Cell) -> Result<Shape, ProjectionError> {
        let north = north_on_grid(self.heights.grid.center(cell))?;
        Ok(shape(&self.heights, &self.sums, cell, north))
    }

    /// Places of [`Heights::values`] on the way from a cell, between two distances from it.
    /// Absent when the way leaves the known surroundings or the bearing is not a number.
    pub fn way(
        &self,
        cell: Cell,
        bearing_deg: f64,
        metres: RangeInclusive<u32>,
    ) -> Result<Option<Vec<usize>>, ProjectionError> {
        let north = north_on_grid(self.heights.grid.center(cell))?;
        let (east, north) = (north + bearing_deg).to_radians().sin_cos();
        let (row, col) = self.heights.place(cell);
        let side = self.heights.side as f64;
        let index = |cells: u32| {
            let distance = f64::from(cells);
            let row = (row as f64 - north * distance).round();
            let col = (col as f64 + east * distance).round();
            let is_inside = |place: f64| (0.0..side).contains(&place);
            (is_inside(row) && is_inside(col))
                .then(|| row as usize * self.heights.side + col as usize)
        };
        let steps = metres.start().div_ceil(PIXEL_M)..=metres.end() / PIXEL_M;
        Ok(steps.map(index).collect())
    }

    /// Looks around from a cell, absent when its own height is not known.
    pub fn view(&self, cell: Cell) -> Result<Option<View>, ProjectionError> {
        let north = north_on_grid(self.heights.grid.center(cell))?;
        let rays = (0..RAYS).map(|ray| look(&self.heights, cell, north + ray as f64 * RAY_STEP));
        Ok(rays.collect::<Option<_>>().map(|rays| View { rays }))
    }
}

const REACHES: usize = RADII_M.len() + 1;

/// The highest ground around one cell.
#[derive(Debug, Clone, PartialEq)]
pub struct View {
    /// For every ray: each of the radii, then the horizon.
    rays: Vec<[Reach; REACHES]>,
}

impl View {
    /// The highest ground within one of [`RADII_M`]: shelter from the wind that blows
    /// from this bearing.
    pub fn shelter(&self, bearing_deg: f64, radius: usize) -> Option<Reach> {
        (radius < RADII_M.len()).then(|| self.towards(bearing_deg, radius))?
    }

    /// The highest ground within [`HORIZON_M`], higher mountains further away are not seen.
    pub fn horizon(&self, bearing_deg: f64) -> Option<Reach> {
        self.towards(bearing_deg, RADII_M.len())
    }

    /// Between two nearest rays, absent for a bearing that is not a number.
    fn towards(&self, bearing_deg: f64, reach: usize) -> Option<Reach> {
        let place = bearing_deg.rem_euclid(360.0) / RAY_STEP;
        if !place.is_finite() {
            return None;
        }
        let share = (place - place.floor()) as f32;
        let ray = place.floor() as usize % RAYS;
        let get = |ray: usize| self.rays.get(ray)?.get(reach).copied();
        let (one, other) = (get(ray)?, get((ray + 1) % RAYS)?);
        Some(Reach {
            angle_deg: one.angle_deg + share * (other.angle_deg - one.angle_deg),
            is_complete: one.is_complete && (share == 0.0 || other.is_complete),
        })
    }
}

/// Bearing of the true north from the lines of the grid.
fn north_on_grid(point: Utm) -> Result<f64, ProjectionError> {
    let place = LonLat::try_from(point)?;
    let above = LonLat {
        lat: place.lat + 1e-3,
        ..place
    };
    let above = above.in_zone(point.zone)?;
    Ok((above.east - point.east)
        .atan2(above.north - point.north)
        .to_degrees())
}

fn shape(heights: &Heights, sums: &Sums, cell: Cell, north: f64) -> Shape {
    let (row, col) = heights.place(cell);
    let gradient = gradient(heights, row, col);
    let aspect = gradient
        .filter(|(east, north)| east.hypot(*north) >= FLAT)
        .map(|(east, up_north)| {
            let bearing = (-east).atan2(-up_north).to_degrees() - north;
            // Rounding may give the full circle.
            let bearing = bearing.rem_euclid(360.0) as f32;
            if bearing >= 360.0 { 0.0 } else { bearing }
        });
    let height = heights.value(row, col);
    Shape {
        slope_deg: gradient.map(slope),
        aspect_deg: aspect,
        curvature: curvature(heights, row, col).map(|one| one as f32),
        above_m: RADII_M.map(|radius| {
            let mean = sums.mean(row, col, f64::from(radius) / PIXEL)?;
            height.map(|height| (height - mean) as f32)
        }),
    }
}

/// Height some cells down and to the right.
fn neighbour(heights: &Heights, row: usize, col: usize, down: isize, right: isize) -> Option<f64> {
    heights.value(
        row.checked_add_signed(down)?,
        col.checked_add_signed(right)?,
    )
}

/// Angle in degrees from the way up the slope to the east and to the north.
fn slope((east, north): (f64, f64)) -> f32 {
    east.hypot(north).atan().to_degrees() as f32
}

/// Horn's formula over eight neighbours.
fn gradient(heights: &Heights, row: usize, col: usize) -> Option<(f64, f64)> {
    let at = |down, right| neighbour(heights, row, col, down, right);
    let side = |one: (isize, isize), middle: (isize, isize), other: (isize, isize)| {
        Some(at(one.0, one.1)? + 2.0 * at(middle.0, middle.1)? + at(other.0, other.1)?)
    };
    let east = side((-1, 1), (0, 1), (1, 1))? - side((-1, -1), (0, -1), (1, -1))?;
    let north = side((-1, -1), (-1, 0), (-1, 1))? - side((1, -1), (1, 0), (1, 1))?;
    Some((east / (8.0 * PIXEL), north / (8.0 * PIXEL)))
}

fn curvature(heights: &Heights, row: usize, col: usize) -> Option<f64> {
    let at = |down, right| neighbour(heights, row, col, down, right);
    let around = at(-1, 0)? + at(1, 0)? + at(0, -1)? + at(0, 1)?;
    Some((4.0 * at(0, 0)? - around) / (PIXEL * PIXEL))
}

/// Follows a ray over the grid and notes the highest angle at every distance.
fn look(heights: &Heights, cell: Cell, bearing: f64) -> Option<[Reach; REACHES]> {
    let (row, col) = heights.place(cell);
    let own = heights.value(row, col)?;
    let (east, north) = bearing.to_radians().sin_cos();
    // Before anything is seen the ground may be anywhere below.
    let mut highest = f64::NEG_INFINITY;
    let mut is_complete = true;
    let mut step = 0;
    let limits = RADII_M.into_iter().chain([HORIZON_M]);
    let mut reaches = [Reach {
        angle_deg: -90.0,
        is_complete: false,
    }; REACHES];
    for (limit, reach) in limits.zip(&mut reaches) {
        while (step + 1) * PIXEL_M <= limit {
            step += 1;
            let distance = f64::from(step);
            match heights.between(row as f64 - north * distance, col as f64 + east * distance) {
                Some(height) => highest = highest.max((height - own) / (distance * PIXEL)),
                None => is_complete = false,
            }
        }
        *reach = Reach {
            angle_deg: highest.atan().to_degrees() as f32,
            is_complete,
        };
    }
    Some(reaches)
}

/// Running sums along the rows, so a mean over a circle takes one step for every row.
#[derive(Debug)]
struct Sums {
    side: usize,
    /// Sum and count of known heights to the west of each place.
    west: Vec<(f64, u32)>,
}

impl Sums {
    fn of(heights: &Heights) -> Self {
        let mut west = Vec::with_capacity((heights.side + 1) * heights.side);
        for row in heights.values.chunks(heights.side) {
            let (mut sum, mut count) = (0.0, 0);
            west.push((sum, count));
            for value in row {
                sum += value.map_or(0.0, f64::from);
                count += u32::from(value.is_some());
                west.push((sum, count));
            }
        }
        Self {
            side: heights.side,
            west,
        }
    }

    /// Mean of all cells with centres within the radius, absent when one is not known.
    fn mean(&self, row: usize, col: usize, radius: f64) -> Option<f64> {
        let rows = radius.floor() as usize;
        let (mut sum, mut known, mut all) = (0.0, 0, 0);
        for line in row.checked_sub(rows)?..=row + rows {
            let across = row.abs_diff(line) as f64;
            let reach = (radius * radius - across * across).sqrt().floor() as usize;
            let (from, to) = (col.checked_sub(reach)?, col + reach + 1);
            if to > self.side {
                return None;
            }
            let line = line * (self.side + 1);
            let (start, end) = (self.west.get(line + from)?, self.west.get(line + to)?);
            sum += end.0 - start.0;
            known += end.1 - start.1;
            all += (to - from) as u32;
        }
        (known == all).then(|| sum / f64::from(all))
    }
}

#[cfg(test)]
mod tests;
