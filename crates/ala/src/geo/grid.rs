use super::{LonLat, ProjectionError, Utm, Zone};

/// Rows and columns of the grid in format v1.
pub const SIDE: u32 = 235;
/// All cells of the grid.
pub const CELLS: usize = SIDE as usize * SIDE as usize;
/// Side of a cell in metres.
pub const PIXEL_M: u32 = 30;
const SIDE_M: f64 = (SIDE * PIXEL_M) as f64;

/// Address inside of the grid, counted from its north-western corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Cell {
    row: u32,
    col: u32,
}

impl Cell {
    pub fn new(row: u32, col: u32) -> Option<Self> {
        (row < SIDE && col < SIDE).then_some(Self { row, col })
    }

    pub fn from_index(index: usize) -> Option<Self> {
        let index = u32::try_from(index).ok()?;
        Self::new(index / SIDE, index % SIDE)
    }

    /// Position in every array of cells: from north to south, then from west to east.
    pub fn index(self) -> usize {
        self.row as usize * SIDE as usize + self.col as usize
    }

    pub fn row(self) -> u32 {
        self.row
    }

    pub fn col(self) -> u32 {
        self.col
    }
}

/// Piece of the Earth between two meridians and two parallels, in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

/// Place of the grid. Its size is fixed by format v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Grid {
    zone: Zone,
    west: u32,
    north: u32,
}

impl Grid {
    /// Takes the western and the northern edge in metres of the zone.
    pub fn new(zone: Zone, west: u32, north: u32) -> Self {
        Self { zone, west, north }
    }

    pub fn zone(self) -> Zone {
        self.zone
    }

    pub fn west(self) -> u32 {
        self.west
    }

    pub fn north(self) -> u32 {
        self.north
    }

    /// Every cell in the order of storage.
    pub fn cells() -> impl Iterator<Item = Cell> {
        (0..SIDE).flat_map(|row| (0..SIDE).map(move |col| Cell { row, col }))
    }

    /// A point some metres to the east and to the south of the north-western corner.
    pub fn point(self, east: f64, south: f64) -> Utm {
        Utm {
            zone: self.zone,
            east: f64::from(self.west) + east,
            north: f64::from(self.north) - south,
        }
    }

    pub fn center(self, cell: Cell) -> Utm {
        let offset = |number: u32| (f64::from(number) + 0.5) * f64::from(PIXEL_M);
        self.point(offset(cell.col), offset(cell.row))
    }

    pub fn middle(self) -> Utm {
        self.point(SIDE_M / 2.0, SIDE_M / 2.0)
    }

    pub fn corners(self) -> [Utm; 4] {
        [(0.0, 0.0), (SIDE_M, 0.0), (0.0, SIDE_M), (SIDE_M, SIDE_M)]
            .map(|(east, south)| self.point(east, south))
    }

    /// Meridians and parallels through the outermost corners. A side of the grid is not a
    /// parallel, but between its corners they are less than ten metres apart.
    pub fn bounds(self) -> Result<Bounds, ProjectionError> {
        let none = Bounds {
            west: f64::INFINITY,
            south: f64::INFINITY,
            east: f64::NEG_INFINITY,
            north: f64::NEG_INFINITY,
        };
        self.corners().into_iter().try_fold(none, |all, corner| {
            let LonLat { lon, lat } = corner.try_into()?;
            Ok(Bounds {
                west: all.west.min(lon),
                south: all.south.min(lat),
                east: all.east.max(lon),
                north: all.north.max(lat),
            })
        })
    }

    /// The cell that holds the point. The eastern and the southern edge are outside,
    /// a point is never moved to the nearest cell. Metres of another zone mean another place.
    pub fn locate(self, point: Utm) -> Option<Cell> {
        if point.zone != self.zone {
            return None;
        }
        Cell::new(
            steps(f64::from(self.north) - point.north)?,
            steps(point.east - f64::from(self.west))?,
        )
    }
}

/// Whole cells in a distance from the edge, unless it is outside of the grid.
fn steps(distance: f64) -> Option<u32> {
    let steps = (distance / f64::from(PIXEL_M)).floor();
    // The range check also refuses NaN, so the conversion is exact.
    (0.0..f64::from(SIDE))
        .contains(&steps)
        .then_some(steps as u32)
}
