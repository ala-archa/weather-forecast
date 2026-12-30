//! Grid of the product and its place on the ground.
//!
//! Preparation of rasters belongs to the `valley` crate, it needs GDAL.

mod grid;
mod projection;

pub use self::grid::{CELLS, Cell, Grid, PIXEL_M, SIDE};
pub use self::projection::{EPSG, LonLat, ProjectionError, Utm43};
