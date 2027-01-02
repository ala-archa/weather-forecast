//! Grid of the product and its place on the ground.
//!
//! Preparation of rasters belongs to the `valley` crate, it needs GDAL.

mod frame;
mod grid;
mod mesh;
mod projection;
mod sun;
mod terrain;

pub(crate) use self::frame::overlaps;
pub use self::frame::{Frame, SEEN_PIXEL_M};
pub use self::grid::{Bounds, CELLS, Cell, Grid, PIXEL_M, SIDE};
pub use self::mesh::{Fit, Layout, Mesh, Stencil};
pub use self::projection::{LonLat, ProjectionError, Utm, Zone, ZoneError};
pub use self::sun::Sun;
pub use self::terrain::{
    HORIZON_M, Heights, RADII_M, RAYS, Reach, Shape, Terrain, TerrainError, View,
};
