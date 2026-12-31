// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;

use gdal::DriverManager;
use gdal::raster::Buffer;
use gdal::spatial_ref::SpatialRef;

use ala::config::{Loaded, ValleySettings, load_valley};
use ala::geo::CELLS;

use super::*;

const DATA: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/geo/data"
);

/// Name, longitude and latitude, row and column, height.
type Point = (&'static str, [f64; 2], (u32, u32), f32);

/// Control points of `geo/candidates.yaml`.
#[rustfmt::skip]
const POINTS: [Point; 9] = [
    ("station", [74.528937, 42.53494], (17, 25), 3369.31),
    ("uchitel", [74.5530646, 42.5380201], (6, 91), 4529.92),
    ("svobodnaya_koreya", [74.5450258, 42.4965137], (159, 68), 4622.12),
    ("semenova", [74.5715485, 42.5208893], (70, 141), 4834.46),
    ("korona_1", [74.5649655, 42.5095055], (112, 123), 4730.09),
    ("korona_2", [74.5652381, 42.5089018], (114, 124), 4724.67),
    ("korona_3", [74.5659873, 42.508151], (117, 126), 4788.36),
    ("korona_4", [74.5662677, 42.5074093], (119, 127), 4826.83),
    ("korona_6", [74.5710934, 42.504688], (130, 140), 4656.25),
];

fn config() -> Loaded<ValleySettings> {
    let config = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../config"));
    load_valley(&config.join("project.yaml"), &config.join("valley.yaml")).unwrap()
}

/// Directory that is removed after the test.
struct Files(PathBuf);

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

/// A new directory with links to the good files.
fn copy_of_data(name: &str) -> Files {
    let dir = std::env::temp_dir().join(format!("ala-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for file in [
        SURFACE,
        GEOID,
        GLACIERS,
        "compact_dem.tif",
        "compact_glacier.tif",
    ] {
        std::os::unix::fs::symlink(Path::new(DATA).join(file), dir.join(file)).unwrap();
    }
    Files(dir)
}

fn plain_heights() -> Vec<f32> {
    let plain = fs::read(Path::new(DATA).join("compact_dem.f32le")).unwrap();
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
            edges: [460_551.0, 30.0, 0.0, 4_709_805.0, 0.0, -30.0],
            side: 167,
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
    let refused = Geodata::read(dir, &config().project);
    refused.expect_err("must be refused").to_string()
}

#[test]
fn control_points_have_their_cells_and_heights() {
    let config = config();
    let data = Geodata::open(Path::new(DATA), &config.project).unwrap();
    let grid = config.project.area.grid();
    for (name, [lon, lat], (row, col), height) in POINTS {
        let cell = grid
            .locate(Utm43::try_from(LonLat { lon, lat }).unwrap())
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
    assert_eq!(data.outlines.count, 141);
    assert_eq!(
        data.outlines.dates,
        ("1994-09-01".into(), "2002-07-10".into())
    );
}

#[test]
fn files_have_the_same_values_as_plain_arrays() {
    let data = Geodata::open(Path::new(DATA), &config().project).unwrap();
    assert_eq!(data.heights.values(), plain_heights());
    let plain = fs::read(Path::new(DATA).join("compact_glacier.u8")).unwrap();
    let plain: Vec<_> = plain.into_iter().map(f32::from).collect();
    assert_eq!(data.ice.values(), plain);
}

#[test]
fn wrong_heights_are_refused() {
    let dir = copy_of_data("geodata-heights");
    let path = dir.join("compact_dem.tif");
    let check = |change: fn(&mut Sketch), reason: &str| {
        let mut sketch = Sketch::new();
        change(&mut sketch);
        sketch.write::<f32>(&path, |value| value);
        let refused = refusal(&dir);
        assert!(refused.contains(reason), "{reason}: {refused}");
        assert!(refused.contains("compact_dem.tif"), "{refused}");
    };
    Sketch::new().write::<f32>(&path, |value| value);
    Geodata::read(&dir, &config().project).unwrap();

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
        |one| one.values = one.values.rchunks(167).flatten().copied().collect(),
        "differs from the surface",
    );
    check(|one| one.values[7] = 12_000.0, "12000 is not possible");
    check(
        |one| {
            one.side = 166;
            one.values.truncate(166 * 166);
        },
        "not those of the project",
    );

    Sketch::new().write::<f64>(&path, f64::from);
    assert!(refusal(&dir).contains("not Float32"));
}

#[test]
fn unknown_originals_are_refused() {
    let dir = copy_of_data("geodata-originals");
    let config = config();
    Geodata::open(&dir, &config.project).unwrap();
    let path = dir.join(GLACIERS);
    let mut text = fs::read(&path).unwrap();
    text.push(b' ');
    fs::remove_file(&path).unwrap();
    fs::write(&path, text).unwrap();
    // The content is the same, still it is another file.
    Geodata::read(&dir, &config.project).unwrap();
    let refused = Geodata::open(&dir, &config.project).unwrap_err();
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
    Geodata::read(&dir, &config().project).unwrap();
    geoid(37.0);
    assert!(refusal(&dir).contains("37 is not possible"));
}

#[test]
fn wrong_ice_is_refused() {
    let dir = copy_of_data("geodata-ice");
    let path = dir.join("compact_glacier.tif");
    let ice = |value| Sketch {
        no_data: Some(255.0),
        values: vec![value; CELLS],
        ..Sketch::new()
    };
    ice(100.0).write::<u8>(&path, |value| value as u8);
    Geodata::read(&dir, &config().project).unwrap();
    ice(101.0).write::<u8>(&path, |value| value as u8);
    assert!(refusal(&dir).contains("101 is not possible"));
}

/// The surface that replaces holes must have none itself.
#[test]
fn hole_or_short_surface_is_refused() {
    let dir = copy_of_data("geodata-surface");
    let surface = |hole: f32, east: f64| {
        let side = 1100;
        let mut values = vec![4000.0; side * side];
        values[side * 400 + 500] = hole;
        Sketch {
            epsg: 4326,
            edges: [east, 1.0 / 3600.0, 0.0, 42.63, 0.0, -1.0 / 3600.0],
            side,
            no_data: Some(-1.0),
            values,
        }
        .write::<f32>(&dir.join(SURFACE), |value| value);
    };
    let mut heights = Sketch::new();
    heights.values.fill(4000.0);
    heights.write::<f32>(&dir.join("compact_dem.tif"), |value| value);
    surface(4000.0, 74.40);
    Geodata::read(&dir, &config().project).unwrap();
    surface(-1.0, 74.40);
    assert!(refusal(&dir).contains("does not cover"));
    surface(0.0, 74.40);
    assert!(refusal(&dir).contains("a part of the surface is missing"));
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
    let data = Geodata::read(&dir, &config().project).unwrap();
    assert_eq!(data.outlines.dates.0, "1994-09-01");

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
