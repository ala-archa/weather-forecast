use super::Utm43;

/// Rows and columns of the grid in format v1.
pub const SIDE: u32 = 235;
/// All cells of the grid.
pub const CELLS: usize = SIDE as usize * SIDE as usize;
/// Side of a cell in metres.
pub const PIXEL_M: u32 = 30;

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

/// Place of the grid. Its size and projection are fixed by format v1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Grid {
    west: u32,
    north: u32,
}

impl Grid {
    /// Takes the western and the northern edge in metres.
    pub fn new(west: u32, north: u32) -> Self {
        Self { west, north }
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

    pub fn center(self, cell: Cell) -> Utm43 {
        let offset = |number: u32| (f64::from(number) + 0.5) * f64::from(PIXEL_M);
        Utm43 {
            east: f64::from(self.west) + offset(cell.col),
            north: f64::from(self.north) - offset(cell.row),
        }
    }

    /// The cell that holds the point. The eastern and the southern edge are outside,
    /// a point is never moved to the nearest cell.
    pub fn locate(self, point: Utm43) -> Option<Cell> {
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
