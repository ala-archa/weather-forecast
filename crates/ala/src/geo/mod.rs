//! Grid of the product and its place on the ground.
//!
//! Preparation of rasters belongs to the `valley` crate, it needs GDAL.

mod grid;
mod projection;
mod terrain;

pub use self::grid::{CELLS, Cell, Grid, PIXEL_M, SIDE};
pub use self::projection::{EPSG, LonLat, ProjectionError, Utm43};
pub use self::terrain::{
    HORIZON_M, Heights, RADII_M, RAYS, Reach, Shape, Terrain, TerrainError, View,
};
