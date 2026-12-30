// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::OnceLock;

use ala::config::{ProjectSettings, load_valley};
use ala::geo::{CELLS, Cell, Grid, LonLat, SIDE, Utm43};

/// The reference functions of the specification.
#[rustfmt::skip]
#[allow(dead_code, clippy::all)]
#[path = "../../../doc/ala-archa-rust-spec-v1.0/lab/src/lib.rs"]
mod reference;

const WEST: f64 = 460_551.0;
const NORTH: f64 = 4_709_805.0;
const EAST: f64 = 465_561.0;
const SOUTH: f64 = 4_704_795.0;

fn project() -> &'static ProjectSettings {
    // Read once, the tests below ask for the grid at every point.
    static PROJECT: OnceLock<ProjectSettings> = OnceLock::new();
    PROJECT.get_or_init(|| {
        let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let loaded = load_valley(&config.join("project.yaml"), &config.join("valley.yaml"));
        loaded.unwrap().project
    })
}

fn compact() -> Grid {
    project().area.grid()
}

fn cell(row: u32, col: u32) -> Cell {
    Cell::new(row, col).unwrap()
}

/// Compares every answer with the reference implementation.
fn locate(east: f64, north: f64) -> Option<(u32, u32)> {
    let found = compact().locate(Utm43 { east, north });
    let expected = reference::cell(east, north);
    assert_eq!(found.map(Cell::index), expected, "{east} {north}");
    found.map(|cell| (cell.row(), cell.col()))
}

#[test]
fn station_is_in_its_cell() {
    let point = Utm43::try_from(project().station.location()).unwrap();
    assert_eq!(compact().locate(point), Some(cell(17, 25)));
}

#[test]
fn western_and_northern_edges_are_inside() {
    let (east, north) = (463_000.0, 4_707_000.0);
    let (row, col) = locate(east, north).unwrap();
    // Each edge with the nearest numbers on both sides of it.
    assert_eq!(locate(WEST.next_down(), north), None);
    assert_eq!(locate(WEST, north), Some((row, 0)));
    assert_eq!(locate(WEST.next_up(), north), Some((row, 0)));

    assert_eq!(locate(EAST.next_down(), north), Some((row, 166)));
    assert_eq!(locate(EAST, north), None);
    assert_eq!(locate(EAST.next_up(), north), None);

    assert_eq!(locate(east, NORTH.next_up()), None);
    assert_eq!(locate(east, NORTH), Some((0, col)));
    assert_eq!(locate(east, NORTH.next_down()), Some((0, col)));

    assert_eq!(locate(east, SOUTH.next_up()), Some((166, col)));
    assert_eq!(locate(east, SOUTH), None);
    assert_eq!(locate(east, SOUTH.next_down()), None);

    assert_eq!(locate(WEST, NORTH), Some((0, 0)));
    assert_eq!(locate(EAST, NORTH), None);
    assert_eq!(locate(WEST, SOUTH), None);
    assert_eq!(locate(EAST, SOUTH), None);
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX] {
        assert_eq!(locate(bad, north), None);
        assert_eq!(locate(east, bad), None);
    }
}

#[test]
fn centers_and_their_neighbours() {
    let grid = compact();
    let mut count = 0;
    for (index, cell) in Grid::cells().enumerate() {
        assert_eq!(cell.index(), index);
        assert_eq!(Cell::from_index(index), Some(cell));
        let center = grid.center(cell);
        let (row, col) = (cell.row(), cell.col());
        assert_eq!(locate(center.east, center.north), Some((row, col)));
        // Compass direction and the address there, absent at the edges.
        for (east, north, row, col) in [
            (30.0, 0.0, Some(row), col.checked_add(1)),
            (-30.0, 0.0, Some(row), col.checked_sub(1)),
            (0.0, 30.0, row.checked_sub(1), Some(col)),
            (0.0, -30.0, row.checked_add(1), Some(col)),
        ] {
            let neighbour = row.zip(col).filter(|(row, col)| *row < SIDE && *col < SIDE);
            let (east, north) = (center.east + east, center.north + north);
            assert_eq!(locate(east, north), neighbour);
            if let Some((row, col)) = neighbour {
                let expected = Utm43 { east, north };
                assert_eq!(grid.center(Cell::new(row, col).unwrap()), expected);
            }
        }
        // The shared edge belongs to this cell in the west and north only.
        let west = locate(center.east - 15.0, center.north);
        let north = locate(center.east, center.north + 15.0);
        assert_eq!((west, north), (Some((row, col)), Some((row, col))));
        count += 1;
    }
    assert_eq!(count, CELLS);
    let first = grid.center(cell(0, 0));
    assert_eq!((first.east, first.north), (WEST + 15.0, NORTH - 15.0));
}

#[test]
fn addresses_outside_do_not_exist() {
    for (row, col) in [(167, 0), (0, 167), (u32::MAX, 0), (0, u32::MAX)] {
        assert_eq!(Cell::new(row, col), None);
    }
    assert_eq!(Cell::from_index(CELLS), None);
    assert_eq!(Cell::from_index(usize::MAX), None);
}

/// Points of `geo/candidates.yaml` with their cells and heights in the reference DEM.
const ANCHORS: [(f64, f64, f64, f64, u32, u32, f64); 9] = [
    (
        74.528937,
        42.53494,
        461316.094,
        4709280.286,
        17,
        25,
        3369.31,
    ),
    (
        74.5530646,
        42.5380201,
        463299.27,
        4709611.568,
        6,
        91,
        4529.92,
    ),
    (
        74.5450258,
        42.4965137,
        462614.418,
        4705006.242,
        159,
        68,
        4622.12,
    ),
    (
        74.5715485,
        42.5208893,
        464807.489,
        4707701.534,
        70,
        141,
        4834.46,
    ),
    (
        74.5649655,
        42.5095055,
        464260.282,
        4706440.241,
        112,
        123,
        4730.09,
    ),
    (
        74.5652381,
        42.5089018,
        464282.333,
        4706373.092,
        114,
        124,
        4724.67,
    ),
    (
        74.5659873,
        42.508151,
        464343.457,
        4706289.408,
        117,
        126,
        4788.36,
    ),
    (
        74.5662677,
        42.5074093,
        464366.072,
        4706206.933,
        119,
        127,
        4826.83,
    ),
    (
        74.5710934,
        42.504688,
        464761.007,
        4705902.746,
        130,
        140,
        4656.25,
    ),
];

#[test]
fn known_peaks_have_known_places_and_heights() {
    let dem = include_bytes!("../../../doc/ala-archa-rust-spec-v1.0/geo/data/compact_dem.f32le");
    let (heights, rest) = dem.as_chunks::<4>();
    assert!(heights.len() == CELLS && rest.is_empty());
    for (lon, lat, east, north, row, col, height) in ANCHORS {
        let point = Utm43::try_from(LonLat { lon, lat }).unwrap();
        assert!((point.east - east).abs() < 0.001, "{point:?}");
        assert!((point.north - north).abs() < 0.001, "{point:?}");
        let found = compact().locate(point).unwrap();
        assert_eq!(found, cell(row, col));
        let actual = f64::from(f32::from_le_bytes(heights[found.index()]));
        assert!((actual - height).abs() < 0.006, "{actual} {height}");
    }
}

/// Calculated by GDAL 3.8.2 from OGC:CRS84 to EPSG:32643.
const GDAL: [(f64, f64, f64, f64); 10] = [
    (75.0, 0.0, 500000.0, 0.0),
    (75.0, 42.5, 500000.0, 4705293.0797884),
    (72.0, 42.5, 253491.6061621, 4709655.1455804),
    (78.0, 42.5, 746508.3938378, 4709655.1455804),
    (72.0, 0.0, 166021.4430805, 0.0),
    (78.0, 0.0, 833978.5569195, 0.0),
    (72.0, 84.0, 465005.3449389, 9329005.1824474),
    (78.0, 83.9, 535575.6801896, 9317856.4661483),
    (76.25, 30.0, 620564.4251550, 3319442.9954193),
    (73.1, 60.25, 394832.7814561, 6680767.7701940),
];

#[test]
fn projection_agrees_with_gdal_in_both_directions() {
    for (lon, lat, east, north) in GDAL {
        let point = Utm43::try_from(LonLat { lon, lat }).unwrap();
        assert!((point.east - east).abs() < 1e-6, "{lon} {lat}: {point:?}");
        assert!((point.north - north).abs() < 1e-6, "{lon} {lat}: {point:?}");
        let back = LonLat::try_from(point).unwrap();
        assert!((back.lon - lon).abs() < 1e-10, "{lon} {lat}: {back:?}");
        assert!((back.lat - lat).abs() < 1e-11, "{lon} {lat}: {back:?}");
    }
}

#[test]
fn projection_is_limited_to_its_zone() {
    for (lon, lat) in [
        (71.999, 42.5),
        (78.001, 42.5),
        (75.0, -0.001),
        (75.0, 84.001),
        // Longitude and latitude of the station the wrong way round.
        (42.53494, 74.528937),
        (f64::NAN, 42.5),
        (75.0, f64::NAN),
        (f64::INFINITY, 42.5),
    ] {
        assert!(Utm43::try_from(LonLat { lon, lat }).is_err(), "{lon} {lat}");
    }
    for (east, north) in [
        (165_000.0, 0.0),
        (835_000.0, 0.0),
        (500_000.0, -1.0),
        (500_000.0, 9_400_000.0),
        (f64::NAN, 0.0),
        (500_000.0, f64::NAN),
    ] {
        assert!(LonLat::try_from(Utm43 { east, north }).is_err());
    }
}
