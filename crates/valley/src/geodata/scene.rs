//! Classification maps of Sentinel-2, read from the needed parts of their files.
//!
//! GDAL never goes to the network: it would pass by the budget and the checks of the
//! answers. It gets a file in memory that has the full size and zeros in place of the
//! parts that were not loaded. Such a part cannot be unpacked, so it never becomes data.

use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use gdal::raster::GdalDataType;
use gdal::vsi::create_mem_file_from_ref;
use gdal::{Dataset, DatasetOptions, GdalOpenFlags, Metadata};

use ala::geo::{Frame, Grid, SEEN_PIXEL_M, Zone};

use super::raster::{check_system, corner};
use super::{GeoError, configure, wrong};

/// Files in the memory of GDAL have one directory for all threads.
static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

pub struct SceneFile {
    /// Where it comes from, for the messages.
    uri: PathBuf,
    bytes: Vec<u8>,
}

impl SceneFile {
    /// Takes the beginning of the file with its description and the size of all of it.
    pub fn new(uri: &str, head: &[u8], size: usize) -> Self {
        let mut bytes = vec![0; size];
        for (place, byte) in bytes.iter_mut().zip(head) {
            *place = *byte;
        }
        let uri = uri.into();
        Self { uri, bytes }
    }

    /// Bytes of the file, first and last, that hold the pixels of the grid.
    pub fn parts(&mut self, grid: Grid) -> Result<Vec<RangeInclusive<u64>>, GeoError> {
        let size = self.bytes.len() as u64;
        self.with(|path, file| {
            let (col, row, cut) = frame(file, path, grid.zone())?.cut(grid);
            if cut.is_empty() {
                return Ok(Vec::new());
            }
            let band = file.rasterband(1).map_err(GeoError::gdal(path))?;
            let (width, height) = band.block_size();
            let blocks = |first: u32, count: u32, side: usize| {
                let (first, count) = (first as usize, count as usize);
                first / side..=(first + count - 1) / side
            };
            if width == 0 || height == 0 {
                return Err(wrong(path, "it has no blocks"));
            }
            let mut parts = Vec::new();
            for y in blocks(row, cut.rows, height) {
                for x in blocks(col, cut.cols, width) {
                    let number = |name: &str| -> Option<u64> {
                        let item = band.metadata_item(&format!("BLOCK_{name}_{x}_{y}"), "TIFF")?;
                        item.parse().ok()
                    };
                    // A block without a place has no pixels, GDAL gives "no data" for it.
                    let Some(first) = number("OFFSET") else {
                        continue;
                    };
                    let last = number("SIZE")
                        .and_then(|bytes| first.checked_add(bytes)?.checked_sub(1))
                        .filter(|last| (first..size).contains(last))
                        .ok_or_else(|| wrong(path, "a block is outside of the file"))?;
                    parts.push(first..=last);
                }
            }
            Ok(parts)
        })
    }

    /// Fills in a loaded part.
    pub fn put(&mut self, first: u64, part: &[u8]) {
        let first = usize::try_from(first).unwrap_or(usize::MAX);
        for (place, byte) in self.bytes.iter_mut().skip(first).zip(part) {
            *place = *byte;
        }
    }

    /// The pixels that touch the grid, their codes are not changed.
    pub fn cut(&mut self, grid: Grid) -> Result<(Frame, Vec<u8>), GeoError> {
        self.with(|path, file| {
            let (col, row, cut) = frame(file, path, grid.zone())?.cut(grid);
            if cut.is_empty() {
                return Ok((cut, Vec::new()));
            }
            let failed = GeoError::gdal(path);
            let band = file.rasterband(1).map_err(&failed)?;
            let size = (cut.cols as usize, cut.rows as usize);
            let codes = band
                .read_as::<u8>((col as isize, row as isize), size, size, None)
                .map_err(&failed)?;
            Ok((cut, codes.data().to_vec()))
        })
    }

    fn with<T>(
        &mut self,
        work: impl FnOnce(&Path, &Dataset) -> Result<T, GeoError>,
    ) -> Result<T, GeoError> {
        let failed = GeoError::gdal(&self.uri);
        configure().map_err(&failed)?;
        let number = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
        let name = format!("/vsimem/scene-{number}.tif");
        let _memory = create_mem_file_from_ref(&name, &mut self.bytes).map_err(&failed)?;
        let options = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_RASTER | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
            allowed_drivers: Some(&["GTiff"]),
            ..DatasetOptions::default()
        };
        let file = Dataset::open_ex(&name, options).map_err(&failed)?;
        work(&self.uri, &file)
    }
}

/// Checks that the raster is a classification map in the projection of the grid.
fn frame(file: &Dataset, path: &Path, zone: Zone) -> Result<Frame, GeoError> {
    let system = file.spatial_ref().map_err(GeoError::gdal(path))?;
    check_system(&system, path, zone.epsg())?;
    let (west, north, step) = corner(file, path)?;
    let pixel = f64::from(SEEN_PIXEL_M);
    if step != (pixel, pixel) {
        return Err(wrong(path, format!("its pixels are not of {pixel} m")));
    }
    let metres = |edge: f64| {
        let is_exact = edge.fract() == 0.0 && (0.0..=1e7).contains(&edge);
        is_exact.then_some(edge as u32)
    };
    let (cols, rows) = file.raster_size();
    let edges = (metres(west), metres(north));
    let size = (u32::try_from(cols), u32::try_from(rows));
    let ((Some(west), Some(north)), (Ok(cols), Ok(rows))) = (edges, size) else {
        return Err(wrong(path, "its edges are not in whole metres"));
    };
    let band = file.rasterband(1).map_err(GeoError::gdal(path))?;
    if file.raster_count() != 1 || band.band_type() != GdalDataType::UInt8 {
        return Err(wrong(path, "it is not one band of bytes"));
    }
    Ok(Frame {
        west,
        north,
        cols,
        rows,
    })
}
