// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;

use gdal::raster::Buffer;
use gdal::spatial_ref::SpatialRef;
use gdal::{Dataset, DatasetOptions, DriverManager, GdalOpenFlags};

use ala::config::{Loaded, Originals, ValleySettings, load_valley};
use ala::core::{Slope, drop_m, light, upwind_ice};
use ala::domain::WindVector;
use ala::geo::{Sun, Zone};

use super::*;

pub const DATA: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../geo/data");

/// Name, longitude and latitude, row and column, height.
type Point = (&'static str, [f64; 2], (u32, u32), f32);

/// Control points of `geo/candidates.yaml`, 34 cells further than in the smaller area there.
#[rustfmt::skip]
const POINTS: [Point; 9] = [
    ("station", [74.528937, 42.53494], (51, 59), 3369.31),
    ("uchitel", [74.5530646, 42.5380201], (40, 125), 4529.92),
    ("svobodnaya_koreya", [74.5450258, 42.4965137], (193, 102), 4622.12),
    ("semenova", [74.5715485, 42.5208893], (104, 175), 4834.46),
    ("korona_1", [74.5649655, 42.5095055], (146, 157), 4730.09),
    ("korona_2", [74.5652381, 42.5089018], (148, 158), 4724.67),
    ("korona_3", [74.5659873, 42.508151], (151, 160), 4788.36),
    ("korona_4", [74.5662677, 42.5074093], (153, 161), 4826.83),
    ("korona_6", [74.5710934, 42.504688], (164, 174), 4656.25),
];

pub fn config() -> Loaded<ValleySettings> {
    let config = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
    load_valley(
        &config.join("weather-forecast-project.yaml"),
        &config.join("weather-forecast-valley.yaml"),
    )
    .unwrap()
}

/// With the real sums of the files of a directory, like those of another area.
fn config_of(dir: &Path, station_geoid_m: f64, no_glaciers: bool) -> Loaded<ValleySettings> {
    let sum = |name: &str| digest(&dir.join(name)).unwrap();
    let mut config = config();
    config.node.terrain.originals = Some(Originals {
        surface_sha256: sum(SURFACE),
        geoid_sha256: sum(GEOID),
        glaciers_sha256: sum(GLACIERS),
        station_geoid_m,
        no_glaciers,
    });
    config
}

/// Directory that is removed after the test.
pub struct Files(PathBuf);

impl Drop for Files {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl std::ops::Deref for Files {
    type Target = Path;

    fn deref(&self) -> &Path {
        &self.0
    }
}

/// A new empty directory.
pub fn scratch(name: &str) -> Files {
    let dir = std::env::temp_dir().join(format!("ala-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    Files(dir)
}

/// A new directory with links to the good files.
fn copy_of_data(name: &str) -> Files {
    let dir = scratch(name);
    for file in [SURFACE, GEOID, GLACIERS, "area7_dem.tif"] {
        std::os::unix::fs::symlink(Path::new(DATA).join(file), dir.join(file)).unwrap();
    }
    dir
}

fn plain_heights() -> Vec<f32> {
    let plain = fs::read(Path::new(DATA).join("area7_dem.f32le")).unwrap();
    let chunks = plain.as_chunks().0.iter();
    chunks.map(|one| f32::from_le_bytes(*one)).collect()
}

/// A raster to write, by default a good one with the cells of the project.
struct Sketch {
    epsg: u32,
    edges: [f64; 6],
    side: usize,
    no_data: Option<f64>,
    values: Vec<f32>,
}

impl Sketch {
    fn new() -> Self {
        Self {
            epsg: 32643,
            edges: [459_531.0, 30.0, 0.0, 4_710_825.0, 0.0, -30.0],
            side: 235,
            no_data: Some(-9999.0),
            values: plain_heights(),
        }
    }

    fn write<T: gdal::raster::GdalType + std::marker::Copy>(
        self,
        path: &Path,
        convert: fn(f32) -> T,
    ) {
        let _ = fs::remove_file(path);
        let driver = DriverManager::get_driver_by_name("GTiff").unwrap();
        let side = self.side;
        let mut file = driver
            .create_with_band_type::<T, _>(path, side, side, 1)
            .unwrap();
        file.set_spatial_ref(&SpatialRef::from_epsg(self.epsg).unwrap())
            .unwrap();
        file.set_geo_transform(&self.edges).unwrap();
        let mut band = file.rasterband(1).unwrap();
        if self.no_data.is_some() {
            band.set_no_data_value(self.no_data).unwrap();
        }
        let values = self.values.into_iter().map(convert).collect();
        let mut buffer = Buffer::new((side, side), values);
        band.write((0, 0), (side, side), &mut buffer).unwrap();
        file.close().unwrap();
    }
}

/// Why the directory is refused.
fn refusal(dir: &Path) -> String {
    let refused = Geodata::read(dir, &config());
    refused.expect_err("must be refused").to_string()
}

#[test]
fn control_points_have_their_cells_and_heights() {
    let config = config();
    let data = Geodata::open(Path::new(DATA), &config).unwrap();
    let grid = config.project.area.grid();
    for (name, [lon, lat], (row, col), height) in POINTS {
        let cell = grid
            .locate(LonLat { lon, lat }.in_zone(Zone::DEFAULT).unwrap())
            .unwrap();
        assert_eq!((cell.row(), cell.col()), (row, col), "{name}");
        let found = data.heights.values()[cell.index()];
        assert!((found - height).abs() <= 0.006, "{name}: {found}");
    }
    let geoid = data
        .geoid
        .between(config.project.station.location())
        .unwrap();
    assert!((geoid + 37.373).abs() < 0.001, "{geoid}");
}

#[test]
fn file_has_the_same_heights_as_the_plain_array() {
    let data = Geodata::open(Path::new(DATA), &config()).unwrap();
    assert_eq!(data.heights.values(), plain_heights());
}

#[test]
fn wrong_heights_are_refused() {
    let dir = copy_of_data("geodata-heights");
    let path = dir.join("area7_dem.tif");
    let check = |change: fn(&mut Sketch), reason: &str| {
        let mut sketch = Sketch::new();
        change(&mut sketch);
        sketch.write::<f32>(&path, |value| value);
        let refused = refusal(&dir);
        assert!(refused.contains(reason), "{reason}: {refused}");
        assert!(refused.contains("area7_dem.tif"), "{refused}");
    };
    Sketch::new().write::<f32>(&path, |value| value);
    Geodata::read(&dir, &config()).unwrap();

    check(|one| one.epsg = 32642, "not EPSG:32643");
    check(|one| one.edges[0] += 30.0, "not those of the project");
    check(|one| one.edges[3] -= 15.0, "not those of the project");
    check(|one| one.edges[1] = 29.0, "not those of the project");
    check(|one| one.edges[5] = 30.0, "north is not at the top");
    check(|one| one.edges[2] = 0.1, "north is not at the top");
    check(|one| one.no_data = None, "is not -9999");
    check(|one| one.values[7] = f32::NAN, "NaN is not possible");
    check(|one| one.values[7] = -9999.0, "a value is missing");
    // Shifted by one cell to the east, then heights above the ellipsoid, then south at the top.
    check(|one| one.values.rotate_right(1), "differs from the surface");
    check(
        |one| one.values.iter_mut().for_each(|value| *value -= 37.4),
        "differs from the surface",
    );
    check(
        |one| one.values = one.values.rchunks(235).flatten().copied().collect(),
        "differs from the surface",
    );
    check(|one| one.values[7] = 12_000.0, "12000 is not possible");
    check(
        |one| {
            one.side = 234;
            one.values.truncate(234 * 234);
        },
        "not those of the project",
    );

    Sketch::new().write::<f64>(&path, f64::from);
    assert!(refusal(&dir).contains("not Float32"));
}

/// The same ground six degrees to the east: every zone has the same metres around its own
/// meridian, so nothing may differ but the zone.
#[test]
fn ground_of_another_zone_is_the_same_around_its_meridian() {
    let dir = copy_of_data("geodata-zone");
    for (name, epsg) in [(SURFACE, 4326), (GEOID, 4979)] {
        let path = dir.join(name);
        let edit = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_UPDATE,
            ..DatasetOptions::default()
        };
        configure().unwrap();
        let bytes = fs::read(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        let mut file = Dataset::open_ex(&path, edit).unwrap();
        let mut edges = file.geo_transform().unwrap();
        edges[0] += 6.0;
        // The place of the pixels is written together with their system.
        let system = SpatialRef::from_epsg(epsg).unwrap();
        file.set_spatial_ref(&system).unwrap();
        file.set_geo_transform(&edges).unwrap();
        file.close().unwrap();
    }
    let path = dir.join(GLACIERS);
    let mut outlines: serde_json::Value =
        serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for one in outlines["features"].as_array_mut().unwrap() {
        move_east(&mut one["geometry"]["coordinates"]);
    }
    fs::remove_file(&path).unwrap();
    fs::write(&path, outlines.to_string()).unwrap();

    let mut there = config();
    there.project.area.crs = Zone::from_epsg(32_644).unwrap();
    there.project.station.lon += 6.0;
    let refused = Geodata::read(&dir, &there).unwrap_err().to_string();
    assert!(refused.contains("not EPSG:32644"), "{refused}");
    let path = dir.join("area7_dem.tif");
    let sketch = Sketch {
        epsg: 32_644,
        ..Sketch::new()
    };
    sketch.write::<f32>(&path, |value| value);
    let there = Geodata::read(&dir, &there).unwrap();

    let here = Geodata::read(Path::new(DATA), &config()).unwrap();
    let heights = |data: &Geodata| data.terrain.heights().values().to_vec();
    for (one, other) in heights(&here).iter().zip(heights(&there)) {
        assert!((one.unwrap() - other.unwrap()).abs() < 0.001);
    }
    assert_eq!(here.ice.shares, there.ice.shares);
    assert_eq!(here.ice.days, there.ice.days);
    let geoid = |data: &Geodata, lon| data.geoid.between(LonLat { lon, lat: 42.5 }).unwrap();
    assert!((geoid(&here, 74.5) - geoid(&there, 80.5)).abs() < 1e-6);
}

/// Every pair of numbers is a point, at any depth.
fn move_east(places: &mut serde_json::Value) {
    let places = places.as_array_mut().unwrap();
    match places[0].as_f64() {
        Some(lon) => places[0] = (lon + 6.0).into(),
        None => places.iter_mut().for_each(move_east),
    }
}

#[test]
fn unknown_originals_are_refused() {
    let dir = copy_of_data("geodata-originals");
    let config = config();
    Geodata::open(&dir, &config).unwrap();
    let path = dir.join(GLACIERS);
    let mut text = fs::read(&path).unwrap();
    text.push(b' ');
    fs::remove_file(&path).unwrap();
    fs::write(&path, text).unwrap();
    // The content is the same, still it is another file.
    Geodata::read(&dir, &config).unwrap();
    Geodata::open(&dir, &config_of(&dir, -37.4, false)).unwrap();
    let mut other = config_of(&dir, -37.4, false);
    if let Some(originals) = &mut other.node.terrain.originals {
        originals.surface_sha256 = originals.geoid_sha256;
    }
    let refused = Geodata::open(&dir, &other).unwrap_err().to_string();
    assert!(
        refused.contains("cop_all.tif: it is not the file"),
        "{refused}"
    );
    let refused = Geodata::open(&dir, &config).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("not the file that was checked")
    );
}

#[test]
fn geoid_of_the_wrong_sign_is_refused() {
    let dir = copy_of_data("geodata-geoid");
    let geoid = |value: f32| {
        Sketch {
            epsg: 4979,
            edges: [74.0, 0.05, 0.0, 43.0, 0.0, -0.05],
            side: 20,
            no_data: None,
            values: vec![value; 400],
        }
        .write::<f32>(&dir.join(GEOID), |value| value);
    };
    geoid(-37.0);
    Geodata::read(&dir, &config()).unwrap();
    geoid(37.0);
    assert!(refusal(&dir).contains("37 is not possible"));

    // Another area may have any sign, but only the one that its settings tell.
    let read = |expected: f64| {
        let read = Geodata::read(&dir, &config_of(&dir, expected, false));
        read.map(drop).map_err(|error| error.to_string())
    };
    for (height, expected, is_right) in [
        (52.0, 52.3, true),
        (52.0, 47.1, true),
        (52.0, 46.9, false),
        (-52.0, 52.3, false),
        (52.0, -52.3, false),
        (0.0, 52.3, false),
        (-37.0, -37.4, true),
    ] {
        geoid(height);
        let found = read(expected);
        assert_eq!(found.is_ok(), is_right, "{height} {expected}: {found:?}");
        if let Err(reason) = found {
            assert!(reason.contains("m at the station"), "{reason}");
        }
    }
    // Heights of the ground.
    geoid(3370.0);
    assert!(read(52.3).unwrap_err().contains("3370 is not possible"));
}

/// The surface that replaces holes must have none itself.
#[test]
fn hole_or_short_surface_is_refused() {
    let dir = copy_of_data("geodata-surface");
    let surface_with = |row: usize, hole: f32, east: f64| {
        let side = 1100;
        let mut values = vec![4000.0; side * side];
        values[side * row + 500] = hole;
        Sketch {
            epsg: 4326,
            edges: [east, 1.0 / 3600.0, 0.0, 42.63, 0.0, -1.0 / 3600.0],
            side,
            no_data: Some(-1.0),
            values,
        }
        .write::<f32>(&dir.join(SURFACE), |value| value);
    };
    let surface = |hole, east| surface_with(400, hole, east);
    let mut heights = Sketch::new();
    heights.values.fill(4000.0);
    heights.write::<f32>(&dir.join("area7_dem.tif"), |value| value);
    surface(4000.0, 74.40);
    Geodata::read(&dir, &config()).unwrap();
    surface(-1.0, 74.40);
    assert!(refusal(&dir).contains("does not cover"));
    surface(0.0, 74.40);
    assert!(refusal(&dir).contains("a part of the surface is missing"));
    // The edge of the surroundings is at the row 129, nobody asks what is behind it.
    surface_with(135, 0.0, 74.40);
    assert!(refusal(&dir).contains("a part of the surface is missing"));
    surface_with(120, 0.0, 74.40);
    Geodata::read(&dir, &config()).unwrap();
    surface(4000.0, 74.46);
    assert!(refusal(&dir).contains("does not cover"));
}

#[test]
fn wrong_outlines_are_refused() {
    let dir = copy_of_data("geodata-outlines");
    let path = dir.join(GLACIERS);
    let square = "[[74.5,42.5],[74.6,42.5],[74.6,42.6],[74.5,42.6],[74.5,42.5]]";
    let glacier = |id: &str, date: &str, ring: &str| {
        format!(
            r#"{{"type":"Feature","properties":{{"rgi_id":{id},"src_date":"{date}"}},
            "geometry":{{"type":"Polygon","coordinates":[{ring}]}}}}"#
        )
    };
    let write = |glaciers: &[String]| {
        let _ = fs::remove_file(&path);
        let all = glaciers.join(",");
        let text = format!(r#"{{"type":"FeatureCollection","features":[{all}]}}"#);
        fs::write(&path, text).unwrap();
    };
    let good = glacier(r#""a""#, "2002-07-10T00:00:00", square);
    write(&[good.clone(), glacier(r#""b""#, "1994-09-01", square)]);
    let data = Geodata::read(&dir, &config()).unwrap();
    assert_eq!(data.glaciers[1].day, "1994-09-01");

    // Both parts of a glacier are read, the second one with its hole.
    let hole = "[[74.52,42.52],[74.54,42.52],[74.54,42.54],[74.52,42.54],[74.52,42.52]]";
    let first = square.replace("74.", "74.0");
    let parts = format!("[{first}],[{square},{hole}]");
    let several = good
        .replace("Polygon", "MultiPolygon")
        .replace(square, &parts);
    write(&[several]);
    let data = Geodata::read(&dir, &config()).unwrap();
    let rings: Vec<_> = data.glaciers[0].polygons.iter().map(Vec::len).collect();
    assert_eq!(rings, [1, 2]);

    let write_one = |ring: &str| write(&[glacier(r#""a""#, "2002-07-10", ring)]);
    // Latitude and longitude in the wrong order, then metres.
    write_one("[[42.5,74.5],[42.5,74.6],[42.6,74.6],[42.6,74.5],[42.5,74.5]]");
    assert!(refusal(&dir).contains("a is far from the area"));
    write_one("[[8293000,5236000],[8294000,5236000],[8294000,5237000],[8293000,5236000]]");
    assert!(refusal(&dir).contains("a is far from the area"));

    write(&[good.clone(), good.clone()]);
    assert!(refusal(&dir).contains("a glacier is repeated"));
    write(&[good.clone(), glacier("null", "2002-07-10", square)]);
    assert!(refusal(&dir).contains("has no name"));
    write(&[good.clone(), glacier(r#""b""#, "2002-02-30", square)]);
    assert!(refusal(&dir).contains("b has no date"));
    let crossed = "[[74.5,42.5],[74.6,42.6],[74.6,42.5],[74.5,42.6],[74.5,42.5]]";
    write(&[good, glacier(r#""b""#, "2002-07-10", crossed)]);
    assert!(refusal(&dir).contains("outline of b is broken"));
}

/// Shares of the ice and the drop agree with a calculation by the plain arrays of the
/// specification, the hours of the sun are only kept as they are.
#[test]
fn hut_has_ice_to_the_south_and_little_winter_sun() {
    let config = config();
    let data = Geodata::open(Path::new(DATA), &config).unwrap();
    let area = &config.project.area;
    let around = Ice::cover(area.grid(), area.halo_cells, &data.glaciers).shares;
    let place = config.project.station.location();
    let cell = area
        .grid()
        .locate(place.in_zone(area.crs).unwrap())
        .unwrap();
    let mut shares = Vec::new();
    for from in [0.0_f64, 45.0, 90.0, 135.0, 180.0, 225.0, 270.0, 315.0] {
        let (east, north) = from.to_radians().sin_cos();
        let wind = WindVector::new(-5.0 * east, -5.0 * north).unwrap();
        let share = upwind_ice(&data.terrain, &around, cell, wind).unwrap();
        shares.push(share.unwrap().round());
    }
    assert_eq!(shares, [0.0, 0.0, 0.0, 21.0, 21.0, 7.0, 0.0, 0.0]);
    // From 03 to 11 UTC the ridges hide the sun all the time but two hours.
    let shape = data.terrain.shape(cell).unwrap();
    let slope = Slope::Tilted {
        slope_deg: shape.slope_deg.unwrap().into(),
        aspect_deg: shape.aspect_deg.unwrap().into(),
    };
    let view = data.terrain.view(cell).unwrap().unwrap();
    let lit = |time: &str| light(slope, &view, Sun::at(time.parse().unwrap(), place)).unwrap();
    let hours: Vec<_> = (3..12)
        .map(|hour| (100.0 * lit(&format!("2026-12-21T{hour:02}:00:00Z"))).round())
        .collect();
    assert_eq!(hours, [0.0, 0.0, 32.0, 40.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
    let drop = drop_m(&data.terrain, cell, slope).unwrap().unwrap();
    assert_eq!(drop.round(), -83.0);
}

#[test]
fn area_without_glaciers_has_to_say_so() {
    let dir = copy_of_data("geodata-no-ice");
    let refused = |no_glaciers| {
        let read = Geodata::read(&dir, &config_of(&dir, -37.4, no_glaciers));
        read.unwrap_err().to_string()
    };
    assert!(refused(true).contains("the settings say that there are none"));
    let path = dir.join(GLACIERS);
    fs::remove_file(&path).unwrap();
    fs::write(&path, r#"{"type":"FeatureCollection","features":[]}"#).unwrap();
    assert!(refusal(&dir).contains("it has no glaciers"));
    assert!(refused(false).contains("it has no glaciers"));
    let config = config_of(&dir, -37.4, true);
    let data = Geodata::open(&dir, &config).unwrap();
    assert!(data.glaciers.is_empty() && data.ice.days.is_empty());
    assert!(data.ice.shares.iter().all(|share| *share == 0));
    report(&dir, &config).unwrap();
    // No words of the settings make a damaged file good.
    fs::write(&path, "").unwrap();
    let read = Geodata::read(&dir, &config);
    assert!(read.is_err());
}
