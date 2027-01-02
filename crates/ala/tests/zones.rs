//! Grids in other zones of UTM, and that nothing has changed for the first one.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ala::geo::{Bounds, Cell, Fit, Grid, Layout, LonLat, Mesh, Utm, Zone, ZoneError};

#[allow(dead_code)]
#[path = "common/projection_0_7_0.rs"]
mod former;

const WEST: u32 = 459_531;
const NORTH: u32 = 4_710_825;
/// Cells of the area with its surroundings, and where they begin in cells of the grid.
const WITH_HALO: u32 = 569;
const HALO: u32 = 167;

fn zone(number: u32) -> Zone {
    Zone::from_epsg(32_600 + number).unwrap()
}

/// Zone, longitude and latitude, easting and northing. Calculated by GDAL 3.10.3 with PROJ
/// 9.6.0 from EPSG:4326.
#[rustfmt::skip]
const GDAL: [(u32, f64, f64, f64, f64); 20] = [
    (1, -178.3, 64.2, 436872.4253237, 7119945.8322314),
    // Behind the date line.
    (1, 179.9, 51.9, 286734.2036961, 5754458.1212035),
    (11, -118.2923, 36.5785, 384381.7953774, 4048892.7545224),
    (19, -69.0, 0.0, 500000.0, 0.0),
    (32, 7.6586, 45.9763, 396088.2661042, 5092288.9869783),
    (32, 6.8652, 45.8326, 334200.7700957, 5077664.5903656),
    // Further than the edge of the zone.
    (32, 12.4, 47.1, 757993.3250180, 5221887.5150302),
    (33, 18.45, 69.9, 632260.5786633, 7758462.2923285),
    (38, 42.4453, 43.3499, 292952.0158061, 4802841.4832036),
    (42, 71.9, 38.5, 752898.3612872, 4265279.5338284),
    (43, 74.528937, 42.53494, 461316.0936509, 4709280.2855694),
    (43, 79.5, 10.0, 993660.1201776, 1108784.0076029),
    (43, 70.5, 60.0, 249129.5488003, 6659949.5735831),
    (43, 79.5, 0.0, 1001256.4133548, 0.0),
    (44, 80.528937, 42.53494, 461316.0936509, 4709280.2855694),
    (45, 86.925, 27.9881, 492624.9996327, 3095886.4130873),
    (54, 138.7274, 35.3606, 293517.3470185, 3915404.0169337),
    (58, 168.0, 63.0, 651916.8524650, 6989134.0482311),
    (60, -179.6, 66.3, 652438.8489126, 7357492.6582634),
    (60, 174.0, 84.0, 465005.3449389, 9329005.1824474),
];

#[test]
fn every_zone_agrees_with_gdal_in_both_directions() {
    for (number, lon, lat, east, north) in GDAL {
        let point = LonLat { lon, lat }.in_zone(zone(number)).unwrap();
        assert!((point.east - east).abs() < 1e-6, "{lon} {lat}: {point:?}");
        assert!((point.north - north).abs() < 1e-6, "{lon} {lat}: {point:?}");
        let back = LonLat::try_from(point).unwrap();
        assert!((back.lon - lon).abs() < 1e-10, "{lon} {lat}: {back:?}");
        assert!((back.lat - lat).abs() < 1e-11, "{lon} {lat}: {back:?}");
    }
}

#[test]
fn first_zone_is_projected_to_the_same_bits() {
    let bits = |one: f64, other: f64| [one.to_bits(), other.to_bits()];
    let first = f64::from(HALO) * -30.0;
    let mut count = 0;
    for row in 0..=2 * WITH_HALO {
        for col in 0..=2 * WITH_HALO {
            // Corners, middles of the sides and centres of the cells.
            let [east, south] = [col, row].map(|half| first + 15.0 * f64::from(half));
            let point = Grid::new(zone(43), WEST, NORTH).point(east, south);
            let old = former::Utm43 {
                east: f64::from(WEST) + east,
                north: f64::from(NORTH) - south,
            };
            assert_eq!(bits(point.east, point.north), bits(old.east, old.north));
            let place = LonLat::try_from(point).unwrap();
            let old = former::LonLat::try_from(old).unwrap();
            assert_eq!(bits(place.lon, place.lat), bits(old.lon, old.lat));
            let back = place.in_zone(zone(43)).unwrap();
            let old = former::Utm43::try_from(old).unwrap();
            assert_eq!(bits(back.east, back.north), bits(old.east, old.north));
            count += 1;
        }
    }
    assert_eq!(count, 1139 * 1139);
    // All over the zone, in steps that fall on no round number.
    for number in 0..60_000 {
        let lon = 72.0 + 6.0 * (f64::from(number) * 0.618_034).fract();
        let lat = f64::from(number) * 0.0014;
        let point = LonLat { lon, lat }.in_zone(zone(43)).unwrap();
        let old = former::Utm43::try_from(former::LonLat { lon, lat }).unwrap();
        assert_eq!(bits(point.east, point.north), bits(old.east, old.north));
        let place = LonLat::try_from(point).unwrap();
        let old = former::LonLat::try_from(old).unwrap();
        assert_eq!(bits(place.lon, place.lat), bits(old.lon, old.lat));
    }
}

#[test]
fn names_of_the_zones() {
    assert_eq!("EPSG:32643".parse(), Ok(Zone::DEFAULT));
    for number in 1..=60 {
        let zone = zone(number);
        assert_eq!(zone.epsg(), 32_600 + number);
        assert_eq!(zone.to_string(), format!("EPSG:{}", 32_600 + number));
        assert_eq!(zone.to_string().parse(), Ok(zone));
        assert_eq!(Zone::containing(f64::from(number) * 6.0 - 183.0), zone);
    }
    for code in [0, 43, 4326, 32_600, 32_661, 32_743, u32::MAX] {
        assert_eq!(Zone::from_epsg(code), None, "{code}");
    }
    for name in ["EPSG:32701", "EPSG:32743", "EPSG:32760"] {
        let refused = Err(ZoneError::Southern(name.to_owned()));
        assert_eq!(name.parse::<Zone>(), refused);
    }
    for name in [
        "",
        "32643",
        "43N",
        "EPSG:",
        "EPSG:4326",
        "EPSG:3857",
        "EPSG:32600",
        "EPSG:32661",
        "EPSG:32700",
        "EPSG:32761",
        "EPSG:+32643",
        "EPSG:032643",
        "EPSG: 32643",
        "epsg:32643",
    ] {
        let refused = Err(ZoneError::NotUtm(name.to_owned()));
        assert_eq!(name.parse::<Zone>(), refused);
    }
    // The western border belongs to a zone, and the date line begins the first one.
    for (lon, number) in [
        (72.0, 43),
        (77.999_999, 43),
        (78.0, 44),
        (0.0, 31),
        (-0.001, 30),
        (-180.0, 1),
        (180.0, 1),
        (179.999, 60),
    ] {
        assert_eq!(Zone::containing(lon), zone(number), "{lon}");
    }
}

#[test]
fn metres_of_another_zone_are_another_place() {
    let here = Grid::new(zone(43), WEST, NORTH);
    let there = Grid::new(zone(44), WEST, NORTH);
    assert_ne!(here, there);
    let cell = Cell::new(51, 59).unwrap();
    assert_eq!(here.locate(here.center(cell)), Some(cell));
    assert_eq!(there.locate(there.center(cell)), Some(cell));
    assert_eq!(there.locate(here.center(cell)), None);
    let [one, other] = [here, there].map(|grid| LonLat::try_from(grid.center(cell)).unwrap());
    assert!((other.lon - one.lon - 6.0).abs() < 1e-12);
    assert_eq!(one.lat, other.lat);
}

#[test]
fn grid_knows_its_corners() {
    let grid = Grid::new(zone(32), 400_000, 5_100_000);
    let at = |point: Utm| (point.zone, point.east, point.north);
    let zone = zone(32);
    assert_eq!(
        grid.corners().map(at),
        [
            (zone, 400_000.0, 5_100_000.0),
            (zone, 407_050.0, 5_100_000.0),
            (zone, 400_000.0, 5_092_950.0),
            (zone, 407_050.0, 5_092_950.0),
        ]
    );
    assert_eq!(grid.middle(), grid.center(Cell::new(117, 117).unwrap()));
}

/// Triangles of scattered nodes look the same everywhere, on a border of two zones as well.
#[test]
fn nodes_are_weighted_alike_in_every_zone() {
    let weights = |from: f64| {
        let nodes = [(0.0, 0.0), (0.15, 0.01), (0.01, 0.12), (0.16, 0.13)];
        let nodes = nodes.map(|(lon, lat)| LonLat {
            lon: from + lon,
            lat: 42.5 + lat,
        });
        let mesh = Mesh::new(Layout::Scattered { step_m: 13_000.0 }, nodes.to_vec()).unwrap();
        let place = LonLat {
            lon: from + 0.05,
            lat: 42.54,
        };
        let stencil = mesh.stencil(place).unwrap();
        stencil.nodes().collect::<Vec<_>>()
    };
    let usual = weights(74.5);
    assert_eq!(usual.len(), 3);
    for from in [80.5, 8.5, -117.5, 77.95] {
        let found = weights(from);
        assert_eq!(found.len(), 3);
        for (one, other) in usual.iter().zip(&found) {
            assert_eq!(one.0, other.0);
            assert!(
                (one.1 - other.1).abs() < 1e-3,
                "{from}: {found:?} {usual:?}"
            );
        }
    }
}

/// The places of the product do, unlike the nodes of a model.
#[test]
fn places_keep_to_their_zone() {
    let is_known = |lon, lat| LonLat { lon, lat }.in_zone(zone(43)).is_ok();
    for (lon, lat) in [(70.5, 42.5), (79.5, 42.5), (75.0, 0.0), (75.0, 84.0)] {
        assert!(is_known(lon, lat), "{lon} {lat}");
    }
    for (lon, lat) in [
        (70.4, 42.5),
        (79.6, 42.5),
        (75.0, -0.1),
        (75.0, 84.1),
        (f64::NAN, 42.5),
        (75.0, f64::NAN),
    ] {
        assert!(!is_known(lon, lat), "{lon} {lat}");
    }
}

/// The nodes of ICON reach two degrees beyond the area on every side.
#[test]
fn nodes_around_an_area_may_lie_in_other_zones_and_beyond_the_equator() {
    // The Matterhorn with the first node in the zone before it, an area on a border of two
    // zones and the Rwenzori.
    for (west, south, lon, lat) in [
        (5.75, 44.0, 7.66, 45.98),
        (9.75, 44.0, 12.0, 46.0),
        (28.0, -1.75, 29.87, 0.39),
    ] {
        let steps = || (0..36).map(|step| f64::from(step) * 0.1);
        let nodes = steps().flat_map(|up| {
            steps().map(move |right| LonLat {
                // Not a regular grid, every other row is moved.
                lon: west + right + 0.05 * f64::from((up * 10.0).round() as u32 % 2),
                lat: south + up,
            })
        });
        let nodes: Vec<_> = nodes.collect();
        let mesh = Mesh::new(Layout::Scattered { step_m: 13_000.0 }, nodes.clone()).unwrap();
        let stencil = mesh.stencil(LonLat { lon, lat }).unwrap();
        assert_eq!(stencil.fit, Fit::Triangle);
        let mean = |of: fn(&LonLat) -> f64| -> f64 {
            let parts = stencil
                .nodes()
                .map(|(one, weight)| weight * of(&nodes[one]));
            parts.sum()
        };
        assert!((mean(|node| node.lon) - lon).abs() < 1e-3, "{lon}");
        assert!((mean(|node| node.lat) - lat).abs() < 1e-3, "{lat}");
        let is_close = |node: &LonLat| (node.lon - lon).hypot(node.lat - lat) < 0.15;
        assert!(stencil.nodes().all(|(one, _)| is_close(&nodes[one])));
    }
    let nowhere = LonLat {
        lon: f64::NAN,
        lat: 45.0,
    };
    assert!(Mesh::new(Layout::Scattered { step_m: 13_000.0 }, vec![nowhere]).is_err());
}

#[test]
fn grid_knows_its_degrees() {
    // By GDAL 3.8.2, like the corners below.
    let first = Grid::new(zone(43), WEST, NORTH).bounds().unwrap();
    let Bounds {
        west,
        south,
        east,
        north,
    } = first;
    for (found, expected) in [
        (west, 74.507_090_848_9),
        (south, 42.485_270_569_2),
        (east, 74.593_368_797_6),
        (north, 42.549_096_660_6),
    ] {
        assert!((found - expected).abs() < 1e-9, "{found} {expected}");
    }
    // Every cell is inside, also where the grid is turned the most.
    for grid in [
        Grid::new(zone(43), WEST, NORTH),
        Grid::new(zone(32), 268_000, 7_700_000),
        Grid::new(zone(11), 720_000, 4_000_000),
    ] {
        let bounds = grid.bounds().unwrap();
        for cell in Grid::cells() {
            let LonLat { lon, lat } = grid.center(cell).try_into().unwrap();
            assert!((bounds.west..=bounds.east).contains(&lon), "{cell:?}");
            assert!((bounds.south..=bounds.north).contains(&lat), "{cell:?}");
        }
    }
}
