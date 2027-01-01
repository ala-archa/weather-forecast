// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::sync::OnceLock;

use ala::config::{ProjectSettings, load_valley};
use ala::geo::{CELLS, Cell, Grid, LonLat, SIDE, Utm, Zone};

/// The reference functions of the specification.
#[rustfmt::skip]
#[allow(dead_code, clippy::all)]
#[path = "../../../doc/ala-archa-rust-spec-v1.0/lab/src/lib.rs"]
mod reference;

const WEST: f64 = 459_531.0;
const NORTH: f64 = 4_710_825.0;
const EAST: f64 = 466_581.0;
const SOUTH: f64 = 4_703_775.0;
/// The area of the specification: its western and northern edges and the place of its first
/// cell in this one.
const OLD_WEST: f64 = 460_551.0;
const OLD_NORTH: f64 = 4_709_805.0;
const OLD_SIDE: u32 = 167;
const SHIFT: u32 = 34;

fn project() -> &'static ProjectSettings {
    // Read once, the tests below ask for the grid at every point.
    static PROJECT: OnceLock<ProjectSettings> = OnceLock::new();
    PROJECT.get_or_init(|| {
        let config = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config");
        let loaded = load_valley(
            &config.join("weather-forecast-project.yaml"),
            &config.join("weather-forecast-valley.yaml"),
        );
        loaded.unwrap().project
    })
}

fn area() -> Grid {
    project().area.grid()
}

fn cell(row: u32, col: u32) -> Cell {
    Cell::new(row, col).unwrap()
}

/// Compares every answer with the reference implementation, which knows only the cells of
/// the smaller area. It gets the same point as seen from the corner of that area, and the
/// point itself as well: there the numbers have to differ by the shift.
fn locate(east: f64, north: f64) -> Option<(u32, u32)> {
    let found = area().locate(Utm {
        zone: Zone::DEFAULT,
        east,
        north,
    });
    let found = found.map(|cell| (cell.row(), cell.col()));
    let place = |index: usize| {
        let index = u32::try_from(index).unwrap();
        (index / OLD_SIDE, index % OLD_SIDE)
    };
    let shifted = |(row, col)| (row + SHIFT, col + SHIFT);
    let inner = found.filter(|(row, col)| {
        let old = SHIFT..SHIFT + OLD_SIDE;
        old.contains(row) && old.contains(col)
    });
    let expected = reference::cell(east, north).map(place).map(shifted);
    assert_eq!(inner, expected, "{east} {north}");
    found
}

#[test]
fn station_is_in_its_cell() {
    let point = project().station.location().in_zone(Zone::DEFAULT).unwrap();
    assert_eq!(area().locate(point), Some(cell(51, 59)));
}

#[test]
fn western_and_northern_edges_are_inside() {
    let (east, north) = (463_000.0, 4_707_000.0);
    let (row, col) = locate(east, north).unwrap();
    // Each edge with the nearest numbers on both sides of it.
    assert_eq!(locate(WEST.next_down(), north), None);
    assert_eq!(locate(WEST, north), Some((row, 0)));
    assert_eq!(locate(WEST.next_up(), north), Some((row, 0)));

    assert_eq!(locate(EAST.next_down(), north), Some((row, 234)));
    assert_eq!(locate(EAST, north), None);
    assert_eq!(locate(EAST.next_up(), north), None);

    assert_eq!(locate(east, NORTH.next_up()), None);
    assert_eq!(locate(east, NORTH), Some((0, col)));
    assert_eq!(locate(east, NORTH.next_down()), Some((0, col)));

    assert_eq!(locate(east, SOUTH.next_up()), Some((234, col)));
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

/// Every cell of the earlier area is a cell of this one, 34 rows and columns further.
#[test]
fn cells_of_the_earlier_area_keep_their_places() {
    let mut count = 0;
    for row in 0..OLD_SIDE {
        for col in 0..OLD_SIDE {
            let east = OLD_WEST + 30.0 * f64::from(col) + 15.0;
            let north = OLD_NORTH - 30.0 * f64::from(row) - 15.0;
            let center = area().center(cell(row + SHIFT, col + SHIFT));
            assert_eq!((center.east, center.north), (east, north));
            assert_eq!(locate(east, north), Some((row + SHIFT, col + SHIFT)));
            count += 1;
        }
    }
    assert_eq!(count, 27_889);
}

#[test]
fn centers_and_their_neighbours() {
    let grid = area();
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
                let expected = Utm {
                    zone: Zone::DEFAULT,
                    east,
                    north,
                };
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
    for (row, col) in [(235, 0), (0, 235), (u32::MAX, 0), (0, u32::MAX)] {
        assert_eq!(Cell::new(row, col), None);
    }
    assert_eq!(Cell::from_index(CELLS), None);
    assert_eq!(Cell::from_index(usize::MAX), None);
}

/// Points of `geo/candidates.yaml` with their heights and their cells in the area of the
/// specification.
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
    let dem = include_bytes!("../../../geo/data/area7_dem.f32le");
    let (heights, rest) = dem.as_chunks::<4>();
    assert!(heights.len() == CELLS && rest.is_empty());
    for (lon, lat, east, north, row, col, height) in ANCHORS {
        let point = LonLat { lon, lat }.in_zone(Zone::DEFAULT).unwrap();
        assert!((point.east - east).abs() < 0.001, "{point:?}");
        assert!((point.north - north).abs() < 0.001, "{point:?}");
        let found = area().locate(point).unwrap();
        assert_eq!(found, cell(row + SHIFT, col + SHIFT));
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
        let point = LonLat { lon, lat }.in_zone(Zone::DEFAULT).unwrap();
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
        (70.499, 42.5),
        (79.501, 42.5),
        (75.0, -0.001),
        (75.0, 84.001),
        // Longitude and latitude of the station the wrong way round.
        (42.53494, 74.528937),
        (f64::NAN, 42.5),
        (75.0, f64::NAN),
        (f64::INFINITY, 42.5),
    ] {
        assert!(
            LonLat { lon, lat }.in_zone(Zone::DEFAULT).is_err(),
            "{lon} {lat}"
        );
    }
    for (east, north) in [
        (-2_001.0, 0.0),
        (1_002_001.0, 0.0),
        (500_000.0, -1.0),
        (500_000.0, 9_400_000.0),
        (f64::NAN, 0.0),
        (500_000.0, f64::NAN),
    ] {
        assert!(
            LonLat::try_from(Utm {
                zone: Zone::DEFAULT,
                east,
                north
            })
            .is_err()
        );
    }
}
