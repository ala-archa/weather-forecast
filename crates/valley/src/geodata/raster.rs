//! Rasters of the terrain and the geoid.

use std::fmt;
use std::ops;
use std::path::{Path, PathBuf};

use gdal::raster::GdalDataType;
use gdal::spatial_ref::SpatialRef;
use gdal::{Dataset, DatasetOptions, GdalOpenFlags};

use ala::geo::{Grid, LonLat, PIXEL_M, ProjectionError, SIDE};

use super::{GeoError, place, wrong};

/// Files are small cuts of the original ones.
const MAX_CELLS: usize = 1 << 28;
/// Metres or degrees, both are far below a cell.
const EDGE_TOLERANCE: f64 = 1e-6;

/// A file with one band of Float32 and north at the top, its values are not read yet.
pub struct RasterFile {
    path: PathBuf,
    file: Dataset,
    pub west: f64,
    pub north: f64,
    /// Size of a cell, both are positive.
    pub step: (f64, f64),
    pub cols: usize,
    pub rows: usize,
    pub no_data: Option<f64>,
}

impl RasterFile {
    pub fn open(path: &Path) -> Result<Self, GeoError> {
        let failed = GeoError::gdal(path);
        let options = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_RASTER | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
            allowed_drivers: Some(&["GTiff"]),
            ..DatasetOptions::default()
        };
        let file = Dataset::open_ex(path, options).map_err(&failed)?;
        let (west, north, step) = corner(&file, path)?;
        let (cols, rows) = file.raster_size();
        if file.raster_count() != 1 || cols.saturating_mul(rows) > MAX_CELLS {
            return Err(wrong(path, "it is not one band of a reasonable size"));
        }
        let band = file.rasterband(1).map_err(&failed)?;
        if band.band_type() != GdalDataType::Float32 {
            return Err(wrong(path, "its values are not Float32"));
        }
        // Stored numbers must be the values themselves.
        if band.scale().is_some_and(|scale| scale != 1.0)
            || band.offset().is_some_and(|offset| offset != 0.0)
        {
            return Err(wrong(path, "its values are scaled"));
        }
        Ok(Self {
            path: path.to_owned(),
            west,
            north,
            step,
            cols,
            rows,
            no_data: band.no_data_value(),
            file,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn system(&self) -> Result<SpatialRef, GeoError> {
        self.file.spatial_ref().map_err(GeoError::gdal(&self.path))
    }

    /// Reads a part of the file, its place stays exact.
    pub fn read(
        &self,
        rows: ops::Range<usize>,
        cols: ops::Range<usize>,
    ) -> Result<Raster, GeoError> {
        let failed = GeoError::gdal(&self.path);
        let size = (cols.len(), rows.len());
        let corner = isize::try_from(cols.start).and_then(|col| {
            let row = isize::try_from(rows.start)?;
            Ok((col, row))
        });
        let corner = corner.map_err(|error| wrong(&self.path, error.to_string()))?;
        let band = self.file.rasterband(1).map_err(&failed)?;
        let values = band.read_as::<f32>(corner, size, size, None);
        let (_, values) = values.map_err(&failed)?.into_shape_and_vec();
        Ok(Raster {
            west: self.west + cols.start as f64 * self.step.0,
            north: self.north - rows.start as f64 * self.step.1,
            step: self.step,
            cols: cols.len(),
            rows: rows.len(),
            no_data: self.no_data,
            values,
        })
    }
}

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
    /// Reads a file that has to be in the given system and to hold Float32.
    pub fn read(path: &Path, epsg: u32) -> Result<Self, GeoError> {
        let file = RasterFile::open(path)?;
        check_system(&file.system()?, path, epsg)?;
        file.read(0..file.rows, 0..file.cols)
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

    /// Whether a cell within the meridians and the parallels around some points has a value.
    pub fn has_near(&self, points: &[LonLat], value: f32) -> bool {
        let span = |places: &mut dyn Iterator<Item = f64>, count: usize| {
            let first = (f64::INFINITY, f64::NEG_INFINITY);
            let (low, high) = places.fold(first, |(low, high), one| (low.min(one), high.max(one)));
            // A conversion never leaves the numbers, even without a single point.
            (low.floor() as usize).min(count)..(high.floor() as usize).saturating_add(1).min(count)
        };
        let cols = span(
            &mut points.iter().map(|one| (one.lon - self.west) / self.step.0),
            self.cols,
        );
        let rows = span(
            &mut points
                .iter()
                .map(|one| (self.north - one.lat) / self.step.1),
            self.rows,
        );
        rows.flat_map(|row| cols.clone().map(move |col| row * self.cols + col))
            .any(|index| self.values.get(index) == Some(&value))
    }

    /// Mean height of every cell with its surroundings, by the shares of the original cells
    /// in it. A mean that needs an unknown height is absent.
    pub fn means(&self, grid: Grid, halo: u32) -> Result<Vec<Option<f32>>, ProjectionError> {
        let place = |row, col| LonLat::try_from(place(grid, halo, row, col));
        let side = SIDE + 2 * halo;
        let mut means = Vec::new();
        for (row, col) in (0..side).flat_map(|row| (0..side).map(move |col| (row, col))) {
            let (row, col) = (f64::from(row), f64::from(col));
            // Meridians turn from the lines of the grid by some degrees at most, so a cell
            // is nearly a rectangle between its middles of the sides.
            let (west, east) = (place(row + 0.5, col)?.lon, place(row + 0.5, col + 1.0)?.lon);
            let (north, south) = (place(row, col + 0.5)?.lat, place(row + 1.0, col + 0.5)?.lat);
            let cols = (west - self.west) / self.step.0..(east - self.west) / self.step.0;
            let rows = (self.north - north) / self.step.1..(self.north - south) / self.step.1;
            means.push(self.mean(rows, cols));
        }
        Ok(means)
    }

    /// Mean over a rectangle, counted in own cells from the north-western corner.
    fn mean(&self, rows: ops::Range<f64>, cols: ops::Range<f64>) -> Option<f32> {
        // The comparison also refuses NaN.
        if !(rows.start >= 0.0 && cols.start >= 0.0) {
            return None;
        }
        let whole = |one: &ops::Range<f64>| one.start.floor() as usize..one.end.ceil() as usize;
        let share = |one: &ops::Range<f64>, index: usize| {
            one.end.min(index as f64 + 1.0) - one.start.max(index as f64)
        };
        let (mut sum, mut area) = (0.0, 0.0);
        for row in whole(&rows) {
            for col in whole(&cols) {
                let part = share(&rows, row) * share(&cols, col);
                sum += part * f64::from(self.value(row, col)?);
                area += part;
            }
        }
        Some((sum / area) as f32)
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

    pub fn value(&self, row: usize, col: usize) -> Option<f32> {
        let index = (col < self.cols).then_some(row * self.cols + col)?;
        let value = self.values.get(index).copied()?;
        (value.is_finite() && !self.is_no_data(value)).then_some(value)
    }
}

pub(super) fn check_system(system: &SpatialRef, path: &Path, epsg: u32) -> Result<(), GeoError> {
    let found = (system.auth_name(), system.auth_code().ok());
    if found != (Some("EPSG".to_owned()), i32::try_from(epsg).ok()) {
        return Err(wrong(path, format!("its system is not EPSG:{epsg}")));
    }
    Ok(())
}

/// Western and northern edge of a raster and the size of its cells.
pub(super) fn corner(file: &Dataset, path: &Path) -> Result<(f64, f64, (f64, f64)), GeoError> {
    let [west, step_x, turn_x, north, turn_y, step_y] =
        file.geo_transform().map_err(GeoError::gdal(path))?;
    let is_north_up = step_x > 0.0 && step_y < 0.0 && turn_x == 0.0 && turn_y == 0.0;
    if !is_north_up {
        return Err(wrong(path, "north is not at the top"));
    }
    Ok((west, north, (step_x, -step_y)))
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

    #[test]
    fn mean_over_a_part_of_cells() {
        let mut raster = Raster {
            west: 70.0,
            north: 43.0,
            step: (1.0, 1.0),
            cols: 3,
            rows: 2,
            no_data: Some(-1.0),
            values: vec![1.0, 2.0, -1.0, 5.0, 10.0, 7.0],
        };
        assert_eq!(raster.mean(0.0..1.0, 0.0..1.0), Some(1.0));
        assert_eq!(raster.mean(0.0..1.0, 0.75..1.25), Some(1.5));
        assert_eq!(raster.mean(0.5..2.0, 0.25..0.75), Some(11.0 / 3.0));
        // The hole and everything outside of the raster are not known.
        assert_eq!(raster.mean(0.5..1.5, 1.5..2.5), None);
        assert_eq!(raster.mean(1.0..2.0, 2.0..3.1), None);
        assert_eq!(raster.mean(1.5..2.5, 0.0..1.0), None);
        assert_eq!(raster.mean(-0.1..1.0, 0.0..1.0), None);
        raster.no_data = None;
        assert_eq!(raster.mean(0.0..1.0, 1.0..3.0), Some(0.5));
    }
}
