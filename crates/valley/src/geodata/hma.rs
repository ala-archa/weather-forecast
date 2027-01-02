//! Heights of HMA 8 m above EGM2008, with the original surface where they are not known.

use std::error::Error;
use std::fs;
use std::path::Path;

use gdal::DriverManager;
use gdal::Metadata;
use gdal::raster::{Buffer, GdalType, RasterCreationOptions};
use gdal::spatial_ref::{CoordTransform, SpatialRef};
use serde::Serialize;
use serde_json::json;

use ala::config::{Loaded, ValleySettings};
use ala::geo::{Cell, Grid, LonLat, PIXEL_M, SIDE};

use super::compare::Comparison;
use super::ice::Ice;
use super::raster::RasterFile;
use super::{
    GEOID, GeoError, Geodata, HEIGHTS, NO_HEIGHT, SURFACE, check_digest, check_values, digest,
    originals, place, wrong,
};

/// Name, size and SHA-256 of the tiles, from `geo/sources.json`.
const TILES: [(&str, u64, &str); 2] = [
    (
        "HMA_DEM8m_MOS_20170716_tile-105.tif",
        160_382_483,
        "3c08cc3225e84d62fd9e7a2ebbb1f8bbeaf314b5eebfceb0a5f07ce6b7bc8e54",
    ),
    (
        "HMA_DEM8m_MOS_20170716_tile-106.tif",
        304_610_903,
        "7468900220095e82f7d42364fc355f3152ce8876e911d44a59094341655b9721",
    ),
];
/// Albers projection of the product, it has no EPSG code.
const SYSTEM: &str = "+proj=aea +lat_0=36 +lon_0=85 +lat_1=25 +lat_2=47 +x_0=0 +y_0=0 +datum=WGS84 +units=m +no_defs";
const STEP_M: f64 = 8.0;
/// Metres, or parts of a step.
const TOLERANCE: f64 = 1e-6;
/// Points along one side of a cell. There are 100 in it, so their count is a percentage.
const PARTS: u32 = 10;
const CREDITS: [&str; 2] = [
    "Shean, D. (2017). High Mountain Asia 8-meter DEM Mosaics Derived from Optical Imagery, \
     Version 1. NASA NSIDC DAAC. Tiles 105 and 106, accessed 2026-12-31. \
     doi:10.5067/KXOVQ9L172S2. Subset, averaged and transformed to EGM2008.",
    "produced using Copernicus WorldDEM-30 © DLR e.V. 2010-2014 and © Airbus Defence and Space \
     GmbH 2014-2018 provided under COPERNICUS by the European Union and ESA; all rights reserved.",
];

/// Where the height of a cell comes from. The numbers are those of the written layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Hma = 1,
    /// The whole cell is replaced.
    Glo30 = 2,
}

/// Details within one cell. The lowest and the highest place are told from the mean height
/// of HMA itself: its shift is about the same all over a cell, so it is not in them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spread {
    pub min: f32,
    pub max: f32,
    pub deviation: f32,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ground {
    /// Mean height above EGM2008 and its source, absent when no source knows it.
    pub height: Option<(f32, Source)>,
    /// Only for HMA, the other surface is too coarse to tell it.
    pub spread: Option<Spread>,
    /// Share of the cell that HMA knows, also when the cell is replaced.
    pub valid_pct: u8,
}

impl Ground {
    /// Takes the known heights of the points above the ellipsoid, the height of the geoid
    /// above it and the replacement, which is above the geoid already.
    fn choose(
        points: &[f32],
        undulation: f64,
        replacement: Option<f32>,
        min_valid_pct: u8,
    ) -> Self {
        let valid_pct = points.len() as u8;
        if points.is_empty() || valid_pct < min_valid_pct {
            return Self {
                height: replacement.map(|height| (height, Source::Glo30)),
                spread: None,
                valid_pct,
            };
        }
        let count = points.len() as f64;
        let heights = || points.iter().copied().map(f64::from);
        let mean = heights().sum::<f64>() / count;
        let variance = heights().map(|one| (one - mean).powi(2)).sum::<f64>() / count;
        // The only place where the geoid is subtracted.
        let above_geoid = |height: f64| (height - undulation) as f32;
        let from_mean = |height: f64| (height - mean) as f32;
        Self {
            height: Some((above_geoid(mean), Source::Hma)),
            spread: Some(Spread {
                min: from_mean(heights().fold(f64::INFINITY, f64::min)),
                max: from_mean(heights().fold(f64::NEG_INFINITY, f64::max)),
                deviation: variance.sqrt() as f32,
            }),
            valid_pct,
        }
    }
}

/// What the tiles know about one cell of the product.
#[derive(Debug, Clone, Default)]
struct Points {
    /// Known heights above the ellipsoid.
    heights: Vec<f32>,
    /// Number of the tile with the last point.
    tile: usize,
}

/// One value of the mosaic.
#[derive(Debug, Clone, Copy)]
struct Place {
    height: Option<f32>,
    tile: usize,
}

/// Both tiles together, as much of them as is needed.
struct Mosaic {
    west: f64,
    north: f64,
    cols: usize,
    places: Vec<Place>,
}

impl Mosaic {
    /// Reads everything within the bounds: west, south, east and north.
    fn read(
        tiles: &[RasterFile; 2],
        [west, south, east, north]: [f64; 4],
    ) -> Result<Self, GeoError> {
        // Columns and rows are counted from the corner of the first tile.
        let origin = (tiles[0].west, tiles[0].north);
        let steps = |distance: f64| (distance / STEP_M).floor() as i64;
        let (first_col, first_row) = (steps(west - origin.0), steps(origin.1 - north));
        let cols = steps(east - origin.0) + 1 - first_col;
        let rows = steps(origin.1 - south) + 1 - first_row;
        let too_large = || wrong(tiles[0].path(), "the area is too large");
        let size = |count: i64| {
            usize::try_from(count)
                .ok()
                .filter(|count| *count <= 1 << 14)
        };
        let (cols, rows) = (
            size(cols).ok_or_else(too_large)?,
            size(rows).ok_or_else(too_large)?,
        );
        let mut places = vec![None; cols * rows];
        for (number, tile) in tiles.iter().enumerate() {
            let offset = |distance: f64| {
                let steps = distance / STEP_M;
                let is_whole = (steps - steps.round()).abs() <= TOLERANCE;
                is_whole.then_some(steps.round() as i64)
            };
            let corner = offset(tile.west - origin.0).zip(offset(origin.1 - tile.north));
            let Some((col, row)) = corner else {
                return Err(wrong(
                    tile.path(),
                    "its cells do not continue the other tile",
                ));
            };
            // Place of the window in the tile.
            let (left, top) = (first_col - col, first_row - row);
            let own = |start: i64, count: usize, limit: usize| {
                let clamp = |one: i64| one.clamp(0, limit as i64) as usize;
                clamp(start)..clamp(start + count as i64)
            };
            let own_cols = own(left, cols, tile.cols);
            let own_rows = own(top, rows, tile.rows);
            if own_cols.is_empty() || own_rows.is_empty() {
                continue;
            }
            let part = tile.read(own_rows.clone(), own_cols.clone())?;
            check_values(tile.path(), &part, HEIGHTS)?;
            for (row, own_row) in own_rows.enumerate() {
                for (col, own_col) in own_cols.clone().enumerate() {
                    let index = (own_row as i64 - top) * cols as i64 + own_col as i64 - left;
                    let place = Place {
                        height: part.value(row, col),
                        tile: number,
                    };
                    let known = places.get_mut(index as usize);
                    if known.is_some_and(|known| known.replace(place).is_some()) {
                        return Err(wrong(tile.path(), "it overlaps the other tile"));
                    }
                }
            }
        }
        // Ground outside of the tiles is not the same as a hole in them.
        let places: Option<Vec<_>> = places.into_iter().collect();
        Ok(Self {
            west: origin.0 + first_col as f64 * STEP_M,
            north: origin.1 - first_row as f64 * STEP_M,
            cols,
            places: places.ok_or_else(|| {
                wrong(
                    tiles[0].path(),
                    "the tiles do not cover the area with its surroundings",
                )
            })?,
        })
    }

    fn at(&self, x: f64, y: f64) -> Option<Place> {
        let (col, row) = ((x - self.west) / STEP_M, (self.north - y) / STEP_M);
        // The range check also refuses NaN, so the conversions are exact.
        let is_inside = (0.0..self.cols as f64).contains(&col) && row >= 0.0;
        let index = is_inside.then(|| row as usize * self.cols + col as usize)?;
        self.places.get(index).copied()
    }
}

fn open_tile(path: &Path) -> Result<RasterFile, GeoError> {
    let tile = RasterFile::open(path)?;
    let expected = SpatialRef::from_proj4(SYSTEM).map_err(GeoError::gdal(path))?;
    // A system with heights is another one, so nothing can be shifted to a geoid behind our back.
    if tile.system()? != expected {
        return Err(wrong(path, "its system is not the one of HMA"));
    }
    let is_step = |step: f64| (step - STEP_M).abs() <= TOLERANCE;
    if !is_step(tile.step.0) || !is_step(tile.step.1) {
        return Err(wrong(path, format!("its cells are not {STEP_M} m")));
    }
    if tile.no_data != Some(NO_HEIGHT) {
        return Err(wrong(path, format!("a missing value is not {NO_HEIGHT}")));
    }
    Ok(tile)
}

/// Looks up the nearest height for every point of every cell.
fn survey(tiles: &[RasterFile; 2], grid: Grid, halo: u32) -> Result<Vec<Points>, GeoError> {
    let path = tiles[0].path();
    let failed = GeoError::gdal(path);
    let product = SpatialRef::from_epsg(grid.zone().epsg()).map_err(&failed)?;
    // Only places are transformed, a height never passes through GDAL.
    let to_tiles = CoordTransform::new(&product, &tiles[0].system()?).map_err(&failed)?;
    let side = SIDE + 2 * halo;
    let (first, last) = (
        place(grid, halo, 0.0, 0.0),
        place(grid, halo, side.into(), side.into()),
    );
    let bounds = [first.east, last.north, last.east, first.north];
    let [west, south, east, north] = to_tiles.transform_bounds(&bounds, 100).map_err(&failed)?;
    // The bounds are found from some points of the edges, so they may be short by a bit.
    let bounds = [west - STEP_M, south - STEP_M, east + STEP_M, north + STEP_M];
    let mosaic = Mosaic::read(tiles, bounds)?;

    let mut cells = vec![Points::default(); (side * side) as usize];
    let middle = |part: u32| (f64::from(part) + 0.5) / f64::from(PARTS);
    for row in 0..side * PARTS {
        let line = (0..side * PARTS).map(|col| place(grid, halo, middle(row), middle(col)));
        let (mut x, mut y): (Vec<_>, Vec<_>) = line.map(|one| (one.east, one.north)).unzip();
        to_tiles
            .transform_coords(&mut x, &mut y, &mut [])
            .map_err(&failed)?;
        let first = (row / PARTS * side) as usize;
        for (col, (x, y)) in x.into_iter().zip(y).enumerate() {
            let found = mosaic.at(x, y);
            let found = found.ok_or_else(|| wrong(path, "a point is outside of the tiles"))?;
            if let Some(points) = cells.get_mut(first + col / PARTS as usize) {
                points.heights.extend(found.height);
                points.tile = found.tile;
            }
        }
    }
    Ok(cells)
}

/// Layers of the ground with the surroundings of the grid.
#[derive(Debug)]
struct Prepared {
    cells: Vec<Ground>,
    comparison: Comparison,
}

impl Prepared {
    /// Uses tiles whatever file they come from.
    fn new(
        tiles: &[&Path; 2],
        data: &Geodata,
        config: &Loaded<ValleySettings>,
    ) -> Result<Self, Box<dyn Error>> {
        let area = &config.project.area;
        let (grid, halo) = (area.grid(), area.halo_cells);
        let tiles = [open_tile(tiles[0])?, open_tile(tiles[1])?];
        let points = survey(&tiles, grid, halo)?;
        let surface = data.terrain.heights();
        let side = (SIDE + 2 * halo) as usize;
        let mut cells = Vec::with_capacity(points.len());
        for (index, (points, surface)) in points.iter().zip(surface.values()).enumerate() {
            let middle = |index: usize| index as f64 + 0.5;
            let (row, col) = (middle(index / side), middle(index % side));
            let center = LonLat::try_from(place(grid, halo, row, col))?;
            let undulation = data.geoid.between(center);
            let undulation = undulation.ok_or("the geoid does not cover the area")?;
            cells.push(Ground::choose(
                &points.heights,
                undulation,
                *surface,
                config.node.terrain.min_valid_pct,
            ));
        }
        let ice = Ice::cover(grid, halo, &data.glaciers);
        let tile_of: Vec<_> = points.iter().map(|points| points.tile).collect();
        let comparison = Comparison::new(&cells, surface, &ice.shares, &tile_of);
        let undulation = data.geoid.between(config.project.station.location());
        check_datum(&comparison, undulation.ok_or("the station has no geoid")?)?;
        Ok(Self { cells, comparison })
    }

    /// Writes all layers in the same cells and gives their names with SHA-256.
    fn write(
        &self,
        dir: &Path,
        grid: Grid,
        halo: u32,
    ) -> Result<serde_json::Value, Box<dyn Error>> {
        let spread = |get: fn(Spread) -> f32| self.layer(move |one| one.spread.map(get));
        let mut digests = serde_json::Map::new();
        for (name, what, values) in [
            (
                "hma_height.tif",
                "mean HMA height above EGM2008, m, too high here and not for the product",
                self.layer(|one| one.height.map(|(height, _)| height)),
            ),
            (
                "lowest_from_mean.tif",
                "lowest HMA height from the mean one of the cell, m",
                spread(|one| one.min),
            ),
            (
                "highest_from_mean.tif",
                "highest HMA height from the mean one of the cell, m",
                spread(|one| one.max),
            ),
            (
                "height_std.tif",
                "standard deviation of HMA heights, m",
                spread(|one| one.deviation),
            ),
            (
                "step.tif",
                "false step of the height towards a replaced neighbour, m",
                self.comparison.steps.clone(),
            ),
        ] {
            let values = values
                .into_iter()
                .map(|one| one.unwrap_or(NO_HEIGHT as f32));
            let path = dir.join(name);
            write_layer(&path, what, grid, halo, values.collect(), Some(NO_HEIGHT))?;
            digests.insert(name.to_owned(), digest(&path)?.to_string().into());
        }
        let valid = self.cells.iter().map(|one| one.valid_pct).collect();
        let source = |one: &Ground| one.height.map_or(0, |(_, source)| source as u8);
        let source = self.cells.iter().map(source).collect();
        for (name, what, values, no_data) in [
            (
                "valid_pct.tif",
                "share of the cell known to HMA, %",
                valid,
                None,
            ),
            (
                "source.tif",
                "source of the height: 1 HMA, 2 replaced by GLO-30",
                source,
                Some(0.0),
            ),
        ] {
            let path = dir.join(name);
            write_layer::<u8>(&path, what, grid, halo, values, no_data)?;
            digests.insert(name.to_owned(), digest(&path)?.to_string().into());
        }
        Ok(digests.into())
    }

    fn layer(&self, get: impl Fn(&Ground) -> Option<f32>) -> Vec<Option<f32>> {
        self.cells.iter().map(get).collect()
    }
}

/// Refuses heights that are nearer to a geoid forgotten or subtracted twice than to the
/// other surface. Errors of HMA itself are up to 25 m on wide areas, so no finer limit holds.
fn check_datum(comparison: &Comparison, undulation: f64) -> Result<(), String> {
    let Some(stable) = &comparison.stable else {
        return Err("there is no flat ground without ice to check the heights".to_owned());
    };
    if stable.p50.abs() >= undulation.abs() / 2.0 {
        let by = stable.p50;
        return Err(format!(
            "heights differ from the other surface by {by:.1} m, the geoid by {undulation:.1} m"
        ));
    }
    Ok(())
}

fn write_layer<T: GdalType + Copy>(
    path: &Path,
    what: &str,
    grid: Grid,
    halo: u32,
    values: Vec<T>,
    no_data: Option<f64>,
) -> Result<(), GeoError> {
    let side = (SIDE + 2 * halo) as usize;
    let corner = place(grid, halo, 0.0, 0.0);
    let pixel = f64::from(PIXEL_M);
    let write = || {
        let driver = DriverManager::get_driver_by_name("GTiff")?;
        let options = RasterCreationOptions::from_iter(["COMPRESS=DEFLATE"]);
        let mut file =
            driver.create_with_band_type_with_options::<T, _>(path, side, side, 1, &options)?;
        // The height system is only described: a declared one could be applied once more.
        file.set_spatial_ref(&SpatialRef::from_epsg(grid.zone().epsg())?)?;
        file.set_geo_transform(&[corner.east, pixel, 0.0, corner.north, 0.0, -pixel])?;
        file.set_metadata_item("SOURCE", &CREDITS.join(" "), "")?;
        let mut band = file.rasterband(1)?;
        band.set_description(what)?;
        band.set_no_data_value(no_data)?;
        band.write((0, 0), (side, side), &mut Buffer::new((side, side), values))?;
        file.close()
    };
    write().map_err(GeoError::gdal(path))
}

/// Prepares the layers in a new directory. The report is written last, without it the
/// directory is not complete.
pub fn prepare(
    data_dir: &Path,
    tiles_dir: &Path,
    out: &Path,
    config: &Loaded<ValleySettings>,
) -> Result<(), Box<dyn Error>> {
    let tiles = TILES.map(|(name, ..)| tiles_dir.join(name));
    for (path, (_, size, sha256)) in tiles.iter().zip(TILES) {
        let found = fs::metadata(path).map_err(|error| format!("{}: {error}", path.display()))?;
        if found.len() != size {
            return Err(wrong(path, format!("{} bytes instead of {size}", found.len())).into());
        }
        check_digest(path, sha256)?;
    }
    let data = Geodata::open(data_dir, config)?;
    let prepared = Prepared::new(&[&tiles[0], &tiles[1]], &data, config)?;

    let area = &config.project.area;
    fs::create_dir(out).map_err(|error| format!("{}: {error}", out.display()))?;
    let layers = prepared.write(out, area.grid(), area.halo_cells)?;
    let report = report(&prepared, &data, config, layers)?;
    let text = serde_json::to_string_pretty(&report)?;
    let path = out.join("report.json");
    fs::write(&path, &text).map_err(|error| format!("{}: {error}", path.display()))?;
    println!("{text}");
    Ok(())
}

fn report(
    prepared: &Prepared,
    data: &Geodata,
    config: &Loaded<ValleySettings>,
    layers: serde_json::Value,
) -> Result<serde_json::Value, Box<dyn Error>> {
    let area = &config.project.area;
    let halo = area.halo_cells as usize;
    let side = SIDE as usize + 2 * halo;
    let at = |cell: Cell| {
        let index = (cell.row() as usize + halo) * side + cell.col() as usize + halo;
        prepared.cells.get(index)
    };
    let count = |cells: &mut dyn Iterator<Item = &Ground>| {
        let mut counts = [0_u32; 3];
        for cell in cells {
            counts[cell.height.map_or(0, |(_, source)| source as usize)] += 1;
        }
        let [unknown, hma, replaced] = counts;
        json!({"hma": hma, "replaced": replaced, "unknown": unknown})
    };
    let station = config.project.station_cell()?;
    let station = station.and_then(|cell| {
        let ground = at(cell)?;
        Some(json!({
            "cell": [cell.row(), cell.col()],
            "height_m": ground.height.map(|(height, _)| height),
            "source": ground.height.map(|(_, source)| source),
            "valid_pct": ground.valid_pct,
            "glo30_m": data.terrain.heights().at(cell),
            "site_m": config.project.station.elevation_m,
            "geoid_m": data.geoid.between(config.project.station.location()),
        }))
    });
    let tiles = TILES.map(|(name, _, sha256)| (name, sha256.to_owned()));
    let used = |(name, _): &(&str, String)| [SURFACE, GEOID].contains(name);
    let used = originals(&config.node.terrain).into_iter().filter(used);
    let originals = tiles.into_iter().chain(used);
    Ok(json!({
        "terrain": area.terrain.id(),
        "west": area.west,
        "north": area.north,
        "pixel_m": area.pixel_m,
        "crs": area.crs.to_string(),
        "vertical": area.vertical,
        "cells": SIDE,
        "halo_cells": area.halo_cells,
        "min_valid_pct": config.node.terrain.min_valid_pct,
        "originals": originals.collect::<std::collections::BTreeMap<_, _>>(),
        "layers": layers,
        "area": count(&mut Grid::cells().filter_map(at)),
        "with_halo": count(&mut prepared.cells.iter()),
        "station": station,
        "hma_minus_glo30_m": prepared.comparison,
        "credits": CREDITS,
    }))
}

#[cfg(test)]
mod tests;
