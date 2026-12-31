//! Rasters of the terrain and the geoid.

use std::fmt;
use std::path::Path;

use gdal::raster::GdalDataType;
use gdal::{Dataset, DatasetOptions, GdalOpenFlags};

use ala::geo::{EPSG, Grid, LonLat, PIXEL_M, SIDE};

use super::{GeoError, wrong};

/// Files are small cuts of the original ones.
const MAX_CELLS: usize = 1 << 28;
/// Metres or degrees, both are far below a cell.
const EDGE_TOLERANCE: f64 = 1e-6;

/// One band with north at the top.
#[derive(Debug)]
pub struct Raster {
    west: f64,
    north: f64,
    /// Size of a cell, both are positive.
    step: (f64, f64),
    cols: usize,
    rows: usize,
    no_data: Option<f64>,
    values: Vec<f32>,
}

impl Raster {
    /// Reads a file that has to be in the given system and of the given type.
    pub fn read(path: &Path, epsg: u32, kind: GdalDataType) -> Result<Self, GeoError> {
        let failed = GeoError::gdal(path);
        let options = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_RASTER | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
            allowed_drivers: Some(&["GTiff"]),
            ..DatasetOptions::default()
        };
        let file = Dataset::open_ex(path, options).map_err(&failed)?;
        let reference = file.spatial_ref().map_err(&failed)?;
        let found = (reference.auth_name(), reference.auth_code().ok());
        if found != (Some("EPSG".to_owned()), i32::try_from(epsg).ok()) {
            return Err(wrong(path, format!("its system is not EPSG:{epsg}")));
        }
        let [west, step_x, turn_x, north, turn_y, step_y] =
            file.geo_transform().map_err(&failed)?;
        let is_north_up = step_x > 0.0 && step_y < 0.0 && turn_x == 0.0 && turn_y == 0.0;
        if !is_north_up {
            return Err(wrong(path, "north is not at the top"));
        }
        let (cols, rows) = file.raster_size();
        if file.raster_count() != 1 || cols.saturating_mul(rows) > MAX_CELLS {
            return Err(wrong(path, "it is not one band of a reasonable size"));
        }
        let band = file.rasterband(1).map_err(&failed)?;
        if band.band_type() != kind {
            return Err(wrong(path, format!("its values are not {kind}")));
        }
        // Stored numbers must be the values themselves.
        if band.scale().is_some_and(|scale| scale != 1.0)
            || band.offset().is_some_and(|offset| offset != 0.0)
        {
            return Err(wrong(path, "its values are scaled"));
        }
        let values = band.read_band_as::<f32>().map_err(&failed)?;
        Ok(Self {
            west,
            north,
            step: (step_x, -step_y),
            cols,
            rows,
            no_data: band.no_data_value(),
            values: values.data().to_vec(),
        })
    }

    pub fn values(&self) -> &[f32] {
        &self.values
    }

    pub fn is_no_data(&self, value: f32) -> bool {
        self.no_data == Some(f64::from(value))
    }

    pub fn no_data(&self) -> Option<f64> {
        self.no_data
    }

    /// Whether the cells are exactly those of the product.
    pub fn is_on(&self, grid: Grid) -> bool {
        let pixel = f64::from(PIXEL_M);
        let is_same = |one: f64, other: f64| (one - other).abs() <= EDGE_TOLERANCE;
        (self.cols, self.rows) == (SIDE as usize, SIDE as usize)
            && is_same(self.west, grid.west().into())
            && is_same(self.north, grid.north().into())
            && is_same(self.step.0, pixel)
            && is_same(self.step.1, pixel)
    }

    /// Whether a rectangle in degrees touches the raster.
    pub fn touches(&self, west: f64, east: f64, south: f64, north: f64) -> bool {
        let own_east = self.west + self.step.0 * self.cols as f64;
        let own_south = self.north - self.step.1 * self.rows as f64;
        west <= own_east && east >= self.west && south <= self.north && north >= own_south
    }

    /// Value between the centres of the four nearest cells, only for a raster in degrees.
    /// Absent outside of them or when one of them has no value.
    pub fn between(&self, point: LonLat) -> Option<f64> {
        let x = (point.lon - self.west) / self.step.0 - 0.5;
        let y = (self.north - point.lat) / self.step.1 - 0.5;
        let last = |count: usize| count.checked_sub(1).map(|last| last as f64);
        let (last_x, last_y) = (last(self.cols)?, last(self.rows)?);
        // The range check also refuses NaN, so the conversions are exact.
        if !(0.0..=last_x).contains(&x) || !(0.0..=last_y).contains(&y) {
            return None;
        }
        let (col, row) = (x.floor() as usize, y.floor() as usize);
        let (right, down) = (x - x.floor(), y - y.floor());
        let mut sum = 0.0;
        for (row, share_y) in [(row, 1.0 - down), (row + 1, down)] {
            for (col, share_x) in [(col, 1.0 - right), (col + 1, right)] {
                if share_x * share_y > 0.0 {
                    sum += share_x * share_y * f64::from(self.value(row, col)?);
                }
            }
        }
        Some(sum)
    }

    fn value(&self, row: usize, col: usize) -> Option<f32> {
        let index = (col < self.cols).then_some(row * self.cols + col)?;
        let value = self.values.get(index).copied()?;
        (value.is_finite() && !self.is_no_data(value)).then_some(value)
    }
}

/// Lowest and highest value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Range(pub f32, pub f32);

impl Range {
    pub fn of(values: impl Iterator<Item = f32>) -> Option<Self> {
        values.fold(None, |range, value| {
            let Self(low, high) = range.unwrap_or(Self(value, value));
            Some(Self(low.min(value), high.max(value)))
        })
    }
}

impl fmt::Display for Range {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:.2} to {:.2}", self.0, self.1)
    }
}

/// System of the prepared rasters.
pub const PRODUCT_EPSG: u32 = EPSG;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_between_cells() {
        let raster = Raster {
            west: 70.0,
            north: 43.0,
            step: (1.0, 1.0),
            cols: 3,
            rows: 2,
            no_data: Some(-1.0),
            values: vec![1.0, 2.0, -1.0, 5.0, 10.0, 7.0],
        };
        let between = |lon, lat| raster.between(LonLat { lon, lat });
        assert_eq!(between(70.5, 42.5), Some(1.0));
        assert_eq!(between(71.0, 42.5), Some(1.5));
        assert_eq!(between(70.5, 42.0), Some(3.0));
        assert_eq!(between(70.75, 42.25), Some(2.5));
        // The last centres are still inside, a hole only matters when it is used.
        assert_eq!(between(72.5, 41.5), Some(7.0));
        assert_eq!(between(72.5, 41.6), None);
        assert_eq!(between(72.6, 41.5), None);
        assert_eq!(between(70.4, 42.5), None);
        assert_eq!(between(70.5, 41.4), None);
        assert_eq!(between(f64::NAN, 42.0), None);
    }
}
