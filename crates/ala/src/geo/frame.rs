use serde::{Deserialize, Serialize};

use super::{Grid, PIXEL_M, SIDE};

/// Side of a satellite pixel in metres.
pub const SEEN_PIXEL_M: u32 = 20;

/// Place of a satellite raster in the projection of the grid. North is at the top.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Frame {
    /// Western and northern edge in metres.
    pub west: u32,
    pub north: u32,
    pub cols: u32,
    pub rows: u32,
}

/// Pixels of one line of a frame that touch a cell, with the metres of the cell in each.
pub(crate) fn overlaps(start: i64, count: u32) -> impl Iterator<Item = (u32, u32)> + Clone {
    let pixel = i64::from(SEEN_PIXEL_M);
    let end = start + i64::from(PIXEL_M);
    (start.div_euclid(pixel)..=(end - 1).div_euclid(pixel)).filter_map(move |index| {
        let metres = end.min((index + 1) * pixel) - start.max(index * pixel);
        let index = u32::try_from(index).ok().filter(|index| *index < count)?;
        Some((index, u32::try_from(metres).ok()?))
    })
}

impl Frame {
    pub fn len(self) -> usize {
        self.cols as usize * self.rows as usize
    }

    pub fn is_empty(self) -> bool {
        self.len() == 0
    }

    /// The pixels that touch the grid: the first column, the first row and their frame.
    /// The frame is empty when the grid lies elsewhere.
    pub fn cut(self, grid: Grid) -> (u32, u32, Self) {
        let side = i64::from(SIDE * PIXEL_M);
        let left = i64::from(grid.west()) - i64::from(self.west);
        let top = i64::from(self.north) - i64::from(grid.north());
        let (col, cols) = span(left, left + side, self.cols);
        let (row, rows) = span(top, top + side, self.rows);
        if cols == 0 || rows == 0 {
            return (0, 0, Self::default());
        }
        let frame = Self {
            west: self.west + col * SEEN_PIXEL_M,
            north: self.north - row * SEEN_PIXEL_M,
            cols,
            rows,
        };
        (col, row, frame)
    }
}

/// First pixel and number of the pixels between two distances from the edge.
fn span(start: i64, end: i64, count: u32) -> (u32, u32) {
    let pixel = i64::from(SEEN_PIXEL_M);
    let inside = |index: i64| index.clamp(0, i64::from(count)) as u32;
    let first = inside(start.div_euclid(pixel));
    let after = inside((end + pixel - 1).div_euclid(pixel));
    (first, after - first)
}
