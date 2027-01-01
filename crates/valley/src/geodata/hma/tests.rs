// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use ala::geo::{Utm, Zone};

use super::super::raster::Raster;
use super::super::tests::{DATA, Files, config, scratch};
use super::*;

/// Few cells around the grid, the usual surroundings take too long here.
const HALO: u32 = 2;
/// Size and the north-western corner of the synthetic tiles in cells of 8 m.
const COLS: usize = 600;
const ROWS: usize = 1120;
const HOLE: f32 = -9999.0;

struct Stand {
    config: Loaded<ValleySettings>,
    data: Geodata,
    /// Corner of the western tile in the projection of HMA.
    west: f64,
    north: f64,
    back: CoordTransform,
    dir: Files,
}

impl Stand {
    fn new(name: &str) -> Self {
        let mut config = config();
        config.project.area.halo_cells = HALO;
        let data = Geodata::open(Path::new(DATA), &config.project).unwrap();
        let product = SpatialRef::from_epsg(Zone::DEFAULT.epsg()).unwrap();
        let albers = SpatialRef::from_proj4(SYSTEM).unwrap();
        // The seam passes 16 cells to the west of the middle, where much ground is flat.
        let middle = place(config.project.area.grid(), 0, 117.5, 101.5);
        let (mut x, mut y) = ([middle.east], [middle.north]);
        let to_tiles = CoordTransform::new(&product, &albers).unwrap();
        to_tiles.transform_coords(&mut x, &mut y, &mut []).unwrap();
        Self {
            config,
            data,
            west: x[0] - COLS as f64 * STEP_M,
            north: y[0] + ROWS as f64 / 2.0 * STEP_M,
            back: CoordTransform::new(&albers, &product).unwrap(),
            dir: scratch(name),
        }
    }

    fn sketch(&self, number: usize, values: Vec<f32>) -> Sketch {
        Sketch {
            system: SpatialRef::from_proj4(SYSTEM).unwrap(),
            west: self.west + (number * COLS) as f64 * STEP_M,
            north: self.north,
            step: STEP_M,
            no_data: Some(NO_HEIGHT),
            values,
        }
    }

    /// Writes both tiles, the second one continues the first one to the east.
    fn tiles(&self, height: impl Fn(LonLat) -> f32) -> [PathBuf; 2] {
        [0, 1].map(|number| {
            let west = self.west + (number * COLS) as f64 * STEP_M;
            let mut values = Vec::new();
            for row in 0..ROWS {
                let mut x: Vec<_> = (0..COLS)
                    .map(|col| west + (col as f64 + 0.5) * STEP_M)
                    .collect();
                let mut y = vec![self.north - (row as f64 + 0.5) * STEP_M; COLS];
                self.back.transform_coords(&mut x, &mut y, &mut []).unwrap();
                for (east, north) in x.into_iter().zip(y) {
                    values.push(height(
                        Utm {
                            zone: Zone::DEFAULT,
                            east,
                            north,
                        }
                        .try_into()
                        .unwrap(),
                    ));
                }
            }
            let path = self.dir.join(format!("tile-{number}.tif"));
            self.sketch(number, values).write(&path);
            path
        })
    }

    fn prepare(&self, tiles: &[PathBuf; 2]) -> Result<Prepared, String> {
        let prepared = Prepared::new(&[&tiles[0], &tiles[1]], &self.data, &self.config);
        prepared.map_err(|error| error.to_string())
    }

    /// Height of the original surface above the ellipsoid, as HMA would give it.
    fn like_surface(&self) -> impl Fn(LonLat) -> f32 {
        let surface = Raster::read(&Path::new(DATA).join(SURFACE), 4326).unwrap();
        move |point| {
            let geoid = self.data.geoid.between(point).unwrap();
            (surface.between(point).unwrap() + geoid) as f32
        }
    }
}

struct Sketch {
    system: SpatialRef,
    west: f64,
    north: f64,
    step: f64,
    no_data: Option<f64>,
    values: Vec<f32>,
}

impl Sketch {
    fn write(self, path: &Path) {
        let _ = fs::remove_file(path);
        let driver = DriverManager::get_driver_by_name("GTiff").unwrap();
        let mut file = driver
            .create_with_band_type::<f32, _>(path, COLS, ROWS, 1)
            .unwrap();
        file.set_spatial_ref(&self.system).unwrap();
        file.set_geo_transform(&[self.west, self.step, 0.0, self.north, 0.0, -self.step])
            .unwrap();
        let mut band = file.rasterband(1).unwrap();
        band.set_no_data_value(self.no_data).unwrap();
        let mut buffer = Buffer::new((COLS, ROWS), self.values);
        band.write((0, 0), (COLS, ROWS), &mut buffer).unwrap();
        file.close().unwrap();
    }
}

/// The control example of the specification: the geoid is subtracted, and only once.
#[test]
fn geoid_is_subtracted_once() {
    let points = [3332.63; 100];
    let found = Ground::choose(&points, -37.373, None, 80);
    let (height, source) = found.height.unwrap();
    assert!((height - 3370.003).abs() < 0.001, "{height}");
    assert_eq!((source, found.valid_pct), (Source::Hma, 100));
}

#[test]
fn heights_within_a_cell_are_described() {
    let mut points = vec![90.0; 40];
    points.extend([110.0; 40]);
    let found = Ground::choose(&points, -30.0, Some(7.0), 80);
    assert_eq!(found.height, Some((130.0, Source::Hma)));
    let spread = Spread {
        min: -10.0,
        max: 10.0,
        deviation: 10.0,
    };
    assert_eq!(found.spread, Some(spread));

    // One point less and the whole cell is replaced, its height is above the geoid already.
    let found = Ground::choose(&points[1..], -30.0, Some(7.0), 80);
    assert_eq!(found.height, Some((7.0, Source::Glo30)));
    assert_eq!((found.spread, found.valid_pct), (None, 79));
    let found = Ground::choose(&points[1..], -30.0, None, 80);
    assert_eq!((found.height, found.spread), (None, None));
    assert_eq!(Ground::choose(&[], -30.0, None, 1).height, None);
}

/// Whole way from files: the seam, a hole and the station.
#[test]
fn tiles_give_the_heights_of_the_ground() {
    let stand = Stand::new("hma-ground");
    let height = stand.like_surface();
    let station = stand.config.project.station.location();
    // A hole of about 160 m around the station.
    let tiles = stand.tiles(|point| {
        let is_far =
            (point.lon - station.lon).abs() > 0.001 || (point.lat - station.lat).abs() > 0.0007;
        if is_far { height(point) } else { HOLE }
    });
    let prepared = stand.prepare(&tiles).unwrap();

    let side = (SIDE + 2 * HALO) as usize;
    let surface = stand.data.terrain.heights();
    let mut sum = 0.0;
    for (index, (cell, surface)) in prepared.cells.iter().zip(surface.values()).enumerate() {
        let (height, source) = cell.height.unwrap();
        let difference = (height - surface.unwrap()).abs();
        match source {
            Source::Glo30 => assert_eq!(difference, 0.0),
            Source::Hma => sum += f64::from(difference),
        }
        assert_eq!(source == Source::Hma, cell.valid_pct >= 80, "{index}");
        assert_eq!(source == Source::Hma, cell.spread.is_some(), "{index}");
    }
    // Interpolation cuts sharp ridges by some metres. A shift by one cell of a tile would
    // change every slope by about as much.
    let mean = sum / prepared.cells.len() as f64;
    assert!(mean < 1.0, "{mean}");
    let at_station = (51 + HALO as usize) * side + 59 + HALO as usize;
    assert_eq!(prepared.cells[at_station].valid_pct, 0);
    let count = |source| {
        let cells = prepared.cells.iter();
        cells.filter(|one| one.height.unwrap().1 == source).count()
    };
    assert!((20..50).contains(&count(Source::Glo30)));
    let found = &prepared.comparison;
    assert!(found.stable.as_ref().unwrap().p50.abs() < 0.3);
    for tile in &found.tiles {
        let near = tile.near_seam.as_ref().unwrap();
        assert!(near.cells > 25 && near.p50.abs() < 0.3, "{near:?}");
    }

    // The layers have the same cells, and what is not known has no height in them.
    let out = scratch("hma-layers");
    let grid = stand.config.project.area.grid();
    let layers = prepared.write(&out, grid, HALO).unwrap();
    assert_eq!(layers.as_object().unwrap().len(), 7);
    for name in layers.as_object().unwrap().keys() {
        let file = gdal::Dataset::open(out.join(name)).unwrap();
        assert_eq!(file.raster_size(), (side, side), "{name}");
        let edges = file.geo_transform().unwrap();
        assert_eq!(
            edges,
            [459_471.0, 30.0, 0.0, 4_710_885.0, 0.0, -30.0],
            "{name}"
        );
        let system = file.spatial_ref().unwrap();
        assert_eq!(system.auth_code().unwrap(), 32643, "{name}");
        let values = file.rasterband(1).unwrap().read_band_as::<f32>().unwrap();
        let cell = &prepared.cells[at_station];
        let expected = match name.as_str() {
            "hma_height.tif" => cell.height.unwrap().0,
            "source.tif" => 2.0,
            "valid_pct.tif" => 0.0,
            _ => HOLE,
        };
        assert_eq!(values.data()[at_station], expected, "{name}");
    }
    let report = report(&prepared, &stand.data, &stand.config, layers).unwrap();
    assert_eq!(report["station"]["source"], "glo30");
    assert_eq!(report["with_halo"]["replaced"], count(Source::Glo30));
    assert_eq!(report["with_halo"]["unknown"], 0);
}

/// Every cell of level ground has the control height minus the geoid at its own place.
#[test]
fn heights_never_pass_through_a_shift_of_gdal() {
    let stand = Stand::new("hma-shift");
    let tiles = stand
        .tiles(|_| 3332.63)
        .map(|path| open_tile(&path).unwrap());
    let grid = stand.config.project.area.grid();
    for points in survey(&tiles, grid, HALO).unwrap() {
        assert_eq!(points.heights, [3332.63; 100]);
    }
    let station = stand.config.project.station.location();
    let undulation = stand.data.geoid.between(station).unwrap();
    let (height, _) = Ground::choose(&[3332.63; 100], undulation, None, 80)
        .height
        .unwrap();
    assert!((height - 3370.003).abs() < 0.001, "{height}");
}

/// Real tiles are 105 to the west and 106 to the east.
#[test]
fn tiles_are_put_side_by_side() {
    let stand = Stand::new("hma-mosaic");
    let tiles = stand.tiles(|_| 1000.0);
    stand.sketch(1, vec![2000.0; COLS * ROWS]).write(&tiles[1]);
    let tiles = tiles.map(|path| open_tile(&path).unwrap());
    let grid = stand.config.project.area.grid();
    let mut met = [0, 0, 0];
    for points in survey(&tiles, grid, HALO).unwrap() {
        let east = points.heights.iter().filter(|one| **one == 2000.0).count();
        let west = points.heights.iter().filter(|one| **one == 1000.0).count();
        assert_eq!(east + west, 100);
        let kind = usize::from(east > 0) + usize::from(west == 0);
        assert!(kind == 1 || points.tile * 2 == kind);
        met[kind] += 1;
    }
    // The seam goes near the middle and crosses every row at least once.
    assert!(
        met[0] > 22_000 && met[2] > 22_000 && met[1] >= 239,
        "{met:?}"
    );
}

#[test]
fn wrong_tiles_are_refused() {
    let stand = Stand::new("hma-refused");
    let tiles = stand.tiles(|_| 3500.0);
    let check = |change: &dyn Fn(&mut Sketch), reason: &str| {
        let mut sketch = stand.sketch(1, vec![3500.0; COLS * ROWS]);
        change(&mut sketch);
        sketch.write(&tiles[1]);
        let refused = stand.prepare(&tiles).unwrap_err();
        assert!(refused.contains(reason), "{reason}: {refused}");
    };
    let system = |text: &str| SpatialRef::from_definition(text).unwrap();
    // The same projection with heights above the geoid: GDAL would shift them by itself.
    let compound = format!("{SYSTEM} +geoidgrids=egm08_25.gtx +vunits=m");
    check(&|one| one.system = system(&compound), "not the one of HMA");
    let parallel = SYSTEM.replace("+lat_2=47", "+lat_2=46");
    check(&|one| one.system = system(&parallel), "not the one of HMA");
    check(
        &|one| one.system = system("EPSG:32643"),
        "not the one of HMA",
    );
    check(&|one| one.step = 8.1, "are not 8 m");
    check(&|one| one.no_data = Some(0.0), "is not -9999");
    check(&|one| one.no_data = None, "is not -9999");
    check(&|one| one.west += 4.0, "do not continue");
    check(&|one| one.west -= 8.0, "overlaps");
    check(&|one| one.west += 8.0, "do not cover");
    check(&|one| one.values.fill(-9998.0), "-9998 is not possible");
    check(&|one| one.values.fill(f32::NAN), "NaN is not possible");
}

#[test]
fn heights_of_another_datum_are_refused() {
    let stand = Stand::new("hma-datum");
    let height = stand.like_surface();
    let geoid = |point| stand.data.geoid.between(point).unwrap() as f32;
    // Heights that are above the geoid already, then heights without the geoid. On the flat
    // ground of the whole area it is 36.8 m deep, at the hut 37.4 m.
    for (sign, by) in [(-1.0, "36."), (1.0, "-36.")] {
        let tiles = stand.tiles(|point| height(point) + sign * geoid(point));
        let refused = stand.prepare(&tiles).unwrap_err();
        assert!(refused.contains(&format!("surface by {by}")), "{refused}");
    }
}
