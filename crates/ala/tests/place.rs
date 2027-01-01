// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use ala::core::{
    Control, HalfHour, ImergSeries, Outline, PlaceFacts, Seen, Slope, Variant, Water, drop_m,
    light, upwind_ice, water_of_hour,
};
use ala::domain::{Interval, UtcHour, UtcSecond, WindVector};
use ala::geo::{Cell, Grid, Heights, LonLat, SIDE, Sun, Terrain, Zone};

const STATION: LonLat = LonLat {
    lon: 74.528937,
    lat: 42.53494,
};
const HALO: u32 = SIDE;
const LINE: u32 = SIDE + 2 * HALO;

/// Ground made of the row and the column counted from the middle cell.
fn terrain(height: impl Fn(i64, i64) -> Option<f32>) -> Terrain {
    let middle = i64::from(LINE / 2);
    let rows = 0..i64::from(LINE);
    let values = rows.flat_map(|row| (0..i64::from(LINE)).map(move |col| (row, col)));
    let values = values.map(|(row, col)| height(row - middle, col - middle));
    let heights = Heights::new(
        Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
        HALO,
        values.collect(),
    );
    Terrain::new(heights.unwrap())
}

fn middle() -> Cell {
    Cell::new(SIDE / 2, SIDE / 2).unwrap()
}

fn wind(east: f64, north: f64) -> WindVector {
    WindVector::new(east, north).unwrap()
}

/// Against PyEphem 4 without refraction.
#[test]
fn sun_stands_where_the_almanac_puts_it() {
    for (time, elevation, bearing) in [
        ("2026-12-21T07:03:00Z", 24.023, 180.792),
        ("2026-12-31T03:00:00Z", 3.528, 126.166),
        ("2026-06-21T01:30:00Z", 20.276, 76.322),
        ("2026-06-21T07:05:00Z", 70.900, 180.942),
        ("2026-06-21T13:00:00Z", 16.248, 287.147),
        ("2026-03-20T18:00:00Z", -44.658, 335.271),
        ("2026-09-23T06:00:00Z", 45.651, 160.363),
    ] {
        let sun = Sun::at(time.parse().unwrap(), STATION);
        assert!((sun.elevation_deg - elevation).abs() < 0.03, "{sun:?}");
        assert!((sun.bearing_deg - bearing).abs() < 0.05, "{sun:?}");
    }
}

#[test]
fn slope_to_the_sun_has_more_light() {
    let view = terrain(|_, _| Some(3000.0))
        .view(middle())
        .unwrap()
        .unwrap();
    let sun = Sun {
        elevation_deg: 30.0,
        bearing_deg: 180.0,
    };
    let tilted = |slope_deg, aspect_deg| Slope::Tilted {
        slope_deg,
        aspect_deg,
    };
    let near = |slope, expected: f64| {
        let share = light(slope, &view, sun).unwrap();
        assert!((share - expected).abs() < 1e-9, "{slope:?}: {share}");
    };
    near(Slope::Flat, 0.5);
    near(tilted(60.0, 180.0), 1.0);
    near(tilted(30.0, 0.0), 0.0);
    near(tilted(20.0, 90.0), 0.5 * 20f64.to_radians().cos());
    // The sun is behind the slope itself.
    near(tilted(45.0, 0.0), 0.0);
    let night = Sun {
        elevation_deg: -1.0,
        ..sun
    };
    assert_eq!(light(tilted(60.0, 180.0), &view, night), Some(0.0));
}

#[test]
fn mountain_shades_and_unknown_ground_leaves_no_answer() {
    let at = |elevation_deg| Sun {
        elevation_deg,
        bearing_deg: 180.0,
    };
    // A wall of 1000 m stands 1500 m to the south, at 33.7 degrees.
    let wall = |row: i64| if row >= 50 { 4000.0 } else { 3000.0 };
    let view = |of: &Terrain| of.view(middle()).unwrap().unwrap();
    let shaded = view(&terrain(|row, _| Some(wall(row))));
    assert_eq!(light(Slope::Flat, &shaded, at(33.0)), Some(0.0));
    assert!(light(Slope::Flat, &shaded, at(35.0)).unwrap() > 0.5);
    // Behind the wall nothing is known: it could be higher, but the shade is there anyway.
    let hole = view(&terrain(|row, _| (row < 60).then(|| wall(row))));
    assert_eq!(light(Slope::Flat, &hole, at(33.0)), Some(0.0));
    assert_eq!(light(Slope::Flat, &hole, at(35.0)), None);
    // From a peak all the ground is far below, but at night it is dark there as well.
    let peak = view(&terrain(|row, col| {
        Some(4000.0 - 30.0 * row.abs().max(col.abs()) as f32)
    }));
    let south = Slope::Tilted {
        slope_deg: 45.0,
        aspect_deg: 180.0,
    };
    assert_eq!(light(south, &peak, at(-10.0)), Some(0.0));
    assert!(light(south, &peak, at(1.0)).unwrap() > 0.7);
}

/// The wind that blows to the east comes over the ice in the west.
#[test]
fn ice_counts_only_where_the_wind_comes_from() {
    let flat = terrain(|_, _| Some(3000.0));
    let middle_col = LINE / 2;
    // Ice from 600 m to the west and further.
    let percents: Vec<u8> = (0..LINE * LINE)
        .map(|place| {
            if place % LINE + 20 <= middle_col {
                100
            } else {
                0
            }
        })
        .collect();
    let upwind = |wind| upwind_ice(&flat, &percents, middle(), wind).unwrap();
    // 47 of the 57 cells between 300 and 2000 m.
    assert!((upwind(wind(5.0, 0.0)).unwrap() - 100.0 * 47.0 / 57.0).abs() < 1e-9);
    assert_eq!(upwind(wind(-5.0, 0.0)), Some(0.0));
    assert_eq!(upwind(wind(0.0, 5.0)), Some(0.0));
    // Calm has no direction.
    assert_eq!(upwind(wind(0.3, 0.0)), None);
    // Nothing is known of the ice there.
    assert_eq!(
        upwind_ice(&flat, &[], middle(), wind(5.0, 0.0)).unwrap(),
        None
    );
}

#[test]
fn way_beyond_the_known_ground_is_absent() {
    let side = SIDE * SIDE;
    let values = vec![Some(3000.0); side as usize];
    let bare = Heights::new(Grid::new(Zone::DEFAULT, 459_531, 4_710_825), 0, values).unwrap();
    let bare = Terrain::new(bare);
    let corner = Cell::new(0, 0).unwrap();
    let ice = vec![100; side as usize];
    assert_eq!(
        upwind_ice(&bare, &ice, corner, wind(5.0, 0.0)).unwrap(),
        None
    );
    assert_eq!(
        upwind_ice(&bare, &ice, corner, wind(-5.0, 5.0)).unwrap(),
        Some(100.0)
    );
    let other = Cell::new(100, SIDE - 1).unwrap();
    assert_eq!(
        upwind_ice(&bare, &ice, other, wind(-5.0, 0.0)).unwrap(),
        None
    );
    assert_eq!(bare.way(middle(), f64::NAN, 300..=300).unwrap(), None);
}

#[test]
fn drop_is_measured_down_the_slope() {
    // 3 m lower with every cell to the south.
    let ground = terrain(|row, _| Some(3000.0 - 3.0 * row as f32));
    let slope = |aspect_deg| Slope::Tilted {
        slope_deg: 5.7,
        aspect_deg,
    };
    let drop = |slope| drop_m(&ground, middle(), slope).unwrap();
    assert_eq!(drop(slope(180.0)), Some(-30.0));
    assert_eq!(drop(slope(0.0)), Some(30.0));
    assert_eq!(drop(Slope::Flat), None);
}

fn facts() -> PlaceFacts<'static> {
    PlaceFacts {
        height_m: Some(3370.0),
        light: Some(0.4),
        cloud: Some(0.0),
        wind: Some(wind(3.0, 4.0)),
        outline: Outline {
            percent: 25,
            day: Some("2002-07-10"),
        },
        upwind_ice: Some(60.0),
        drop_m: Some(-80.0),
        seen: Some(Seen {
            at: "2026-12-27T05:57:11Z".parse().unwrap(),
            areas: 0.9,
        }),
    }
}

/// S04: a cloud leaves the ground unknown and the old outline as it was.
#[test]
fn s04_variants_are_nested_and_a_cloud_is_not_a_zero() {
    let known = facts();
    let [height, aspect, ice] = Variant::ALL.map(|one| one.numbers(&known).unwrap());
    assert_eq!(height, [3370.0]);
    assert_eq!(aspect, [3370.0, 0.4, 0.0]);
    assert_eq!(ice, [3370.0, 0.4, 0.0, 25.0, 0.9, 60.0, 5.0, -80.0]);
    let clouded = PlaceFacts {
        seen: None,
        ..facts()
    };
    assert_eq!(clouded.outline, known.outline);
    assert_eq!(Variant::Ice.numbers(&clouded), None);
    assert_eq!(Variant::Aspect.numbers(&clouded), Some(aspect));
    let without_light = PlaceFacts {
        light: None,
        ..facts()
    };
    assert_eq!(Variant::Aspect.numbers(&without_light), None);
    assert_eq!(Variant::Height.numbers(&without_light), Some(height));
}

#[test]
fn s04_correction_needs_stations_on_the_ice_and_off_it() {
    let is_enough = |on_ice, off_ice| Control { on_ice, off_ice }.is_enough();
    // All the stations that there are now.
    assert!(!is_enough(0, 4));
    assert!(!is_enough(2, 0));
    assert!(is_enough(1, 1));
}

const HOUR: &str = "2026-07-01T06:00:00Z";

/// From one minute of the hour to another.
fn part(from: i64, to: i64, water: Water) -> HalfHour {
    let start: UtcSecond = HOUR.parse().unwrap();
    let at = |minute: i64| start.checked_add(minute * 60).unwrap();
    HalfHour {
        time: Interval::new(at(from), at(to)).unwrap(),
        series: ImergSeries::Late,
        version: "V07B".to_owned(),
        is_good: true,
        water,
    }
}

fn hour() -> UtcHour {
    let start: UtcSecond = HOUR.parse().unwrap();
    UtcHour::floor(start)
}

#[test]
fn s04_intensities_and_sums_both_give_four_millimetres() {
    use Water::{Mm, MmPerHour};
    let rates = [part(0, 30, MmPerHour(2.0)), part(30, 60, MmPerHour(6.0))];
    let sums = [part(0, 30, Mm(1.0)), part(30, 60, Mm(3.0))];
    assert_eq!(water_of_hour(hour(), &rates), Some(4.0));
    assert_eq!(water_of_hour(hour(), &sums), Some(4.0));
    let [first, second] = rates.clone();
    assert_eq!(water_of_hour(hour(), &[second, first]), Some(4.0));
    let dry = [part(0, 30, Mm(0.0)), part(30, 60, Mm(0.0))];
    assert_eq!(water_of_hour(hour(), &dry), Some(0.0));
}

#[test]
fn s04_hour_of_unlike_or_absent_parts_is_unknown() {
    let good = [part(0, 30, Water::Mm(1.0)), part(30, 60, Water::Mm(3.0))];
    let refused = |parts: &[HalfHour]| assert_eq!(water_of_hour(hour(), parts), None, "{parts:?}");
    refused(&[]);
    refused(&good[..1]);
    refused(&[good[0].clone(), good[0].clone()]);
    // An overlap, a gap, another hour and three parts.
    refused(&[good[0].clone(), part(15, 60, Water::Mm(3.0))]);
    refused(&[part(0, 20, Water::Mm(1.0)), good[1].clone()]);
    refused(&[part(0, 20, Water::Mm(1.0)), part(40, 60, Water::Mm(3.0))]);
    refused(&[good[0].clone(), part(30, 50, Water::Mm(3.0))]);
    refused(&[good[0].clone(), part(60, 90, Water::Mm(3.0))]);
    refused(&[part(-30, 0, Water::Mm(1.0)), good[1].clone()]);
    refused(&[part(60, 90, Water::Mm(1.0)), part(90, 120, Water::Mm(3.0))]);
    refused(&[good[0].clone(), good[1].clone(), good[1].clone()]);
    let with = |change: fn(&mut HalfHour)| {
        let mut parts = good.clone();
        change(&mut parts[1]);
        refused(&parts);
    };
    with(|one| one.series = ImergSeries::Early);
    with(|one| one.series = ImergSeries::Final);
    with(|one| one.version = "V07C".to_owned());
    with(|one| one.is_good = false);
    with(|one| one.water = Water::Mm(-9999.9));
    with(|one| one.water = Water::MmPerHour(f64::NAN));
}

/// S04: IMERG comes long after the hour, so nothing of the forecast may ask for it.
#[test]
fn s04_no_configuration_names_imerg() {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
    let mut count = 0;
    for file in std::fs::read_dir(config).unwrap() {
        let path = file.unwrap().path();
        if path.extension().is_some_and(|one| one == "yaml") {
            let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
            assert!(!text.contains("imerg"), "{}", path.display());
            count += 1;
        }
    }
    assert!(count >= 4);
}
