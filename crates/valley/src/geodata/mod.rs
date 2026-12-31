//! Terrain, geoid and glaciers, the originals and what is prepared from them. Also the
//! files of the satellite.
//!
//! The only place that uses GDAL.

mod compare;
mod granule;
mod hma;
mod ice;
mod outlines;
mod raster;
mod scene;

use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};

use gdal::config::set_config_option;
use gdal::errors::GdalError;
use thiserror::Error;

use ala::config::ProjectSettings;
use ala::domain::Sha256Digest;
use ala::geo::{CELLS, Grid, Heights, LonLat, PIXEL_M, SIDE, Terrain, Utm43};
use ala::store::read_bounded;

pub use self::granule::read_granule;
pub use self::hma::prepare;

use self::ice::Ice;
use self::outlines::Glacier;
use self::raster::{PRODUCT_EPSG, Range, Raster};
pub use self::scene::SceneFile;

const SURFACE: &str = "cop_all.tif";
const GEOID: &str = "egm08_window.tif";
const GLACIERS: &str = "rgi_all.geojson";
/// SHA-256 of the originals, from the list of the specification.
const ORIGINALS: [(&str, &str); 3] = [
    (
        SURFACE,
        "809a12317a0c23d1f9efe63e3a0470b3d879bde5a1bdb6936c65676322df41cf",
    ),
    (
        GEOID,
        "a2f11696091e71da2b58983ee80bad89aa5ed5a52c059d0f9d0096cf17e802dc",
    ),
    (
        GLACIERS,
        "b4caca7533fc52db63e75d76036adceeb18bf3023960bbd0411ebf9f696fa7cc",
    ),
];
const WGS84_EPSG: u32 = 4326;
/// The same with a height above the ellipsoid.
const WGS84_3D_EPSG: u32 = 4979;
const NO_HEIGHT: f64 = -9999.0;
/// Heights that exist on the Earth.
const HEIGHTS: Range = Range(-500.0, 9000.0);
/// The geoid is below the ellipsoid in all of these mountains.
const UNDULATIONS: Range = Range(-60.0, -20.0);
/// Rounding of the reference and of our own mean, it stays below 0.23 m.
const SURFACE_ERROR_M: f32 = 0.5;
const FILE_MAX_BYTES: u64 = 1 << 30;

#[derive(Debug, Error)]
pub enum GeoError {
    #[error("{}: {source}", path.display())]
    Gdal { path: PathBuf, source: GdalError },
    #[error("{}: {reason}", path.display())]
    Wrong { path: PathBuf, reason: String },
}

impl GeoError {
    fn gdal(path: &Path) -> impl Fn(GdalError) -> Self {
        move |source| Self::Gdal {
            path: path.to_owned(),
            source,
        }
    }
}

fn wrong(path: &Path, reason: impl Into<String>) -> GeoError {
    GeoError::Wrong {
        path: path.to_owned(),
        reason: reason.into(),
    }
}

/// Files of the project area that have passed all checks.
#[derive(Debug)]
pub struct Geodata {
    /// Heights above EGM2008 in the cells of the product.
    pub heights: Raster,
    /// Shape of the ground from the original surface, with the surroundings of the grid.
    pub terrain: Terrain,
    /// Historical share of ice in the same cells.
    pub ice: Ice,
    /// Height of the geoid above the ellipsoid, in degrees.
    pub geoid: Raster,
    /// All outlines around the area, with those that are outside of it.
    pub glaciers: Vec<Glacier>,
}

impl Geodata {
    pub fn open(dir: &Path, project: &ProjectSettings) -> Result<Self, Box<dyn Error>> {
        for (name, expected) in ORIGINALS {
            check_digest(&dir.join(name), expected)?;
        }
        Self::read(dir, project)
    }

    /// Checks what the files hold, even when they are not the known ones.
    fn read(dir: &Path, project: &ProjectSettings) -> Result<Self, Box<dyn Error>> {
        configure()?;
        let grid = project.area.grid();
        let area = corners(grid, project.area.halo_cells)?;

        let path = dir.join(SURFACE);
        let surface = Raster::read(&path, WGS84_EPSG)?;
        check_values(&path, &surface, HEIGHTS)?;
        check_cover(&path, &surface, &area)?;
        // The original has no height only at sea level, there is none here.
        if surface.values().contains(&0.0) {
            return Err(wrong(&path, "a part of the surface is missing").into());
        }

        let halo = project.area.halo_cells;
        let around = Heights::new(grid, halo, surface.means(grid, halo)?)?;
        let terrain = Terrain::new(around);

        let path = dir.join(GEOID);
        let geoid = Raster::read(&path, WGS84_3D_EPSG)?;
        check_values(&path, &geoid, UNDULATIONS)?;
        check_cover(&path, &geoid, &area)?;

        let glaciers = Glacier::read_all(&dir.join(GLACIERS), &surface)?;
        let ice = Ice::cover(grid, 0, &glaciers);

        let path = dir.join(format!("{}_dem.tif", project.area.id));
        let heights = Raster::read(&path, PRODUCT_EPSG)?;
        check_prepared(&path, &heights, grid)?;
        check_values(&path, &heights, HEIGHTS)?;
        check_place(&path, &heights, terrain.heights())?;

        Ok(Self {
            heights,
            terrain,
            ice,
            geoid,
            glaciers,
        })
    }
}

fn configure() -> Result<(), GdalError> {
    for (option, value) in [
        // Only the files that are named here are read.
        ("GDAL_PAM_ENABLED", "NO"),
        ("GDAL_DISABLE_READDIR_ON_OPEN", "EMPTY_DIR"),
        // Otherwise the environment could move the originals by half a cell.
        ("GTIFF_POINT_GEO_IGNORE", "NO"),
        // Otherwise a system of heights in a file may be left out without a word.
        ("GTIFF_REPORT_COMPD_CS", "YES"),
    ] {
        set_config_option(option, value)?;
    }
    Ok(())
}

/// Checks the files and prints what is known about them.
pub fn report(dir: &Path, project: &ProjectSettings) -> Result<(), Box<dyn Error>> {
    let data = Geodata::open(dir, project)?;
    let id = &project.area.id;
    let heights = format!("{id}_dem.tif");
    for name in [SURFACE, GEOID, GLACIERS, &heights] {
        println!("{name} sha256 {}", digest(&dir.join(name))?);
    }
    if let Some(range) = Range::of(data.heights.values().iter().copied()) {
        println!("heights {range} m");
    }
    let ice: u32 = data.ice.shares.iter().copied().map(u32::from).sum();
    println!("ice {:.2} %", f64::from(ice) / CELLS as f64);
    let mut cells: BTreeMap<_, u32> = BTreeMap::new();
    for day in data.ice.seen.iter().flatten() {
        *cells.entry(day).or_default() += 1;
    }
    for (day, count) in cells {
        println!("ice seen {day} in {count} cells");
    }
    let days = &data.ice.days;
    if let (Some(oldest), Some(newest)) = (days.iter().min(), days.iter().max()) {
        println!(
            "glaciers {} of {}, seen {oldest} to {newest}",
            days.len(),
            data.glaciers.len()
        );
    }
    let geoid = data.geoid.between(project.station.location());
    let cell = project.station_cell()?;
    let height = cell.and_then(|cell| data.heights.values().get(cell.index()));
    if let (Some(height), Some(geoid)) = (height, geoid) {
        println!(
            "station cell {height:.2} m, site {} m, geoid {geoid:.3} m",
            project.station.elevation_m
        );
    }
    if let Some(cell) = cell {
        let shape = data.terrain.shape(cell)?;
        if let (Some(slope), Some(aspect)) = (shape.slope_deg, shape.aspect_deg) {
            println!("station slope {slope:.1} deg towards {aspect:.0} deg");
        }
        let view = data.terrain.view(cell)?;
        let horizon = |bearing| view.as_ref()?.horizon(bearing);
        let sides = [
            ("north", 0.0),
            ("east", 90.0),
            ("south", 180.0),
            ("west", 270.0),
        ];
        for (side, bearing) in sides {
            if let Some(reach) = horizon(bearing) {
                let note = if reach.is_complete {
                    ""
                } else {
                    ", not complete"
                };
                println!("station horizon {side} {:.1} deg{note}", reach.angle_deg);
            }
        }
    }
    Ok(())
}

fn check_prepared(path: &Path, raster: &Raster, grid: Grid) -> Result<(), GeoError> {
    if !raster.is_on(grid) {
        return Err(wrong(path, "its cells are not those of the project"));
    }
    if raster.no_data() != Some(NO_HEIGHT) {
        return Err(wrong(path, format!("a missing value is not {NO_HEIGHT}")));
    }
    if raster
        .values()
        .iter()
        .any(|value| raster.is_no_data(*value))
    {
        return Err(wrong(path, "a value is missing"));
    }
    Ok(())
}

/// Refuses numbers that are neither possible nor marked as missing.
fn check_values(path: &Path, raster: &Raster, possible: Range) -> Result<(), GeoError> {
    let is_known = |value: f32| (possible.0..=possible.1).contains(&value);
    let mut values = raster.values().iter().copied();
    match values.find(|value| !is_known(*value) && !raster.is_no_data(*value)) {
        Some(value) => Err(wrong(path, format!("value {value} is not possible"))),
        None => Ok(()),
    }
}

/// Refuses a raster that ends or has a hole inside of the needed area.
fn check_cover(path: &Path, raster: &Raster, area: &[LonLat]) -> Result<(), GeoError> {
    if area.iter().all(|point| raster.between(*point).is_some()) {
        Ok(())
    } else {
        Err(wrong(
            path,
            "it does not cover the area with its surroundings",
        ))
    }
}

/// Refuses heights that are not those of the original surface in the same places.
fn check_place(path: &Path, heights: &Raster, original: &Heights) -> Result<(), GeoError> {
    let mut differences = Grid::cells().zip(heights.values()).map(|(cell, height)| {
        let original = original.at(cell).unwrap_or(f32::NAN);
        (cell, (height - original).abs())
    });
    // An unknown difference is refused as well.
    match differences.find(|(_, one)| one.is_nan() || *one > SURFACE_ERROR_M) {
        Some((cell, by)) => {
            let (row, col) = (cell.row(), cell.col());
            let reason = format!("cell [{row}, {col}] differs from the surface by {by:.1} m");
            Err(wrong(path, reason))
        }
        None => Ok(()),
    }
}

fn check_digest(path: &Path, expected: &str) -> Result<(), Box<dyn Error>> {
    if digest(path)?.to_string() != expected {
        return Err(wrong(path, "it is not the file that was checked").into());
    }
    Ok(())
}

fn digest(path: &Path) -> Result<Sha256Digest, Box<dyn Error>> {
    let bytes = read_bounded(path, FILE_MAX_BYTES)
        .map_err(|error| format!("{}: {error}", path.display()))?;
    Ok(Sha256Digest::of(&bytes))
}

/// Point in cells from the north-western corner of the surroundings.
fn place(grid: Grid, halo: u32, row: f64, col: f64) -> Utm43 {
    let (halo, pixel) = (f64::from(halo), f64::from(PIXEL_M));
    Utm43 {
        east: f64::from(grid.west()) + (col - halo) * pixel,
        north: f64::from(grid.north()) - (row - halo) * pixel,
    }
}

/// Corners of all cells of the grid with its surroundings.
fn corners(grid: Grid, halo_cells: u32) -> Result<Vec<LonLat>, Box<dyn Error>> {
    let count = SIDE + 2 * halo_cells;
    let mut points = Vec::new();
    for row in 0..=count {
        for col in 0..=count {
            let corner = place(grid, halo_cells, row.into(), col.into());
            points.push(LonLat::try_from(corner)?);
        }
    }
    Ok(points)
}

#[cfg(test)]
mod tests;
