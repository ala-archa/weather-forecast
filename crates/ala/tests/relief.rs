//! The wind over the relief: libraries with known numbers against what comes out.

// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "common/relief.rs"]
mod library;

use std::sync::Arc;

use ala::core::{
    Anchor, GustKind, Inputs, LevelSeries, ModelRun, Node, PointHour, Relief, ReliefError, Series,
};
use ala::domain::{Family, Flags, Pressure, PressureUnit, UtcHour, UtcSecond};
use ala::geo::{CELLS, Cell, Grid, Layout, LonLat, Mesh, Zone};

use library::{Library, Parts, ROUGHNESS_M, UNKNOWN};

const PLACE: LonLat = LonLat {
    lon: 74.5,
    lat: 42.5,
};
const ANCHOR: Anchor = Anchor {
    height_m: 1000.0,
    from_ms: 5.0,
    full_ms: 10.0,
};
/// Of the models, and that of the cell.
const GROUND: f64 = 3000.0;
const HEIGHT: f64 = 3300.0;
/// Near the ground of the models.
const NEAR: [f64; 2] = [3.0, 0.0];
const MODEL_GUST: f64 = 7.0;
const PLAIN: Parts = (1.0, 0.0, 0.0, 0);

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 460_551, 4_709_805)
}

fn cell() -> Cell {
    Cell::new(17, 25).unwrap()
}

/// Speed at a height over the plain as a part of the one at 10 m.
fn growth(height_m: f64) -> f64 {
    let speed = |height: f64| ((height + ROUGHNESS_M) / ROUGHNESS_M).ln();
    speed(height_m) / speed(10.0)
}

/// Two models with levels and one without them, the wind is given high above the ground.
struct Winds {
    gfs: Option<[f64; 2]>,
    ifs: Option<[f64; 2]>,
}

fn same(wind: [f64; 2]) -> Winds {
    Winds {
        gfs: Some(wind),
        ifs: Some(wind),
    }
}

/// The wind of this speed that blows from a direction.
fn from(degrees: f64, speed: f64) -> [f64; 2] {
    let (sin, cos) = degrees.to_radians().sin_cos();
    [-speed * sin, -speed * cos]
}

fn run(family: Family, high: Option<[f64; 2]>) -> ModelRun {
    let time: UtcSecond = "2026-12-29T06:00:00Z".parse().unwrap();
    let schedule: Arc<[UtcSecond]> = (0..3)
        .map(|hour| time.checked_add(hour * 3600).unwrap())
        .collect();
    let steady = |value: f64| Series::new(&schedule, |_| Some(value));
    let level = |hpa: f64, height: f64, [u, v]: [f64; 2]| LevelSeries {
        pressure: Pressure::new(hpa, PressureUnit::HPa).unwrap(),
        height: steady(height),
        temperature: steady(-10.0),
        vapour: steady(1.0),
        wind: [steady(u), steady(v)],
    };
    let levels = high.map(|wind| vec![level(600.0, 4200.0, wind), level(500.0, 5600.0, wind)]);
    let node = Node {
        height: Some(GROUND),
        pressure: steady(700.0),
        temperature: steady(-5.0),
        vapour: steady(2.0),
        wind: NEAR.map(steady),
        cloud: steady(50.0),
        levels: levels.unwrap_or_default(),
        water: Vec::new(),
        maxima: Vec::new(),
        gust: steady(MODEL_GUST),
    };
    ModelRun {
        family,
        start: time,
        is_thermometer: false,
        has_levels: !node.levels.is_empty(),
        has_own_pressure: true,
        mesh: 0,
        nodes: vec![Some(node)],
        water_periods: Vec::new(),
    }
}

/// The hour as the models give it and the same one over the relief.
fn both(relief: &Relief, winds: &Winds, (cell, height): (Cell, f64)) -> [PointHour; 2] {
    let mesh = Mesh::new(Layout::Regular { step_deg: 0.25 }, vec![PLACE]).unwrap();
    let runs = vec![
        run(Family::Gfs, winds.gfs),
        run(Family::Icon, None),
        run(Family::Ifs, winds.ifs),
    ];
    let first: UtcHour = "2026-12-29T06:00:00Z".parse().unwrap();
    let inputs = Inputs::new(first, 1, vec![mesh], runs).unwrap();
    let air = inputs.hour(0).unwrap();
    let spot = inputs.spot(PLACE, height);
    let usual = air.at(&spot);
    let inflow = air.inflow(relief, &inputs.spot(PLACE, 0.0));
    [
        usual,
        air.over_relief(usual, (&spot, cell), inflow.as_ref()).hour,
    ]
}

fn over(relief: &Relief, winds: &Winds) -> PointHour {
    both(relief, winds, (cell(), HEIGHT))[1]
}

fn read(library: &Library) -> Relief {
    Relief::read(&library.bytes(), grid(), ANCHOR).unwrap()
}

/// Every eighth of the circle has the same numbers.
fn even(parts: Parts) -> Relief {
    read(&Library::even(grid(), &[parts; 8]))
}

/// A library of eight directions with their own numbers.
fn uneven(change: impl Fn(usize) -> Parts) -> Relief {
    let parts: Vec<_> = (0..8).map(change).collect();
    read(&Library::even(grid(), &parts))
}

#[track_caller]
fn blows(hour: &PointHour, expected: [f64; 2]) {
    let found = hour.wind.values.unwrap();
    let apart = (found[0] - expected[0]).hypot(found[1] - expected[1]);
    assert!(apart < 1e-5, "{found:?} is not {expected:?}");
}

fn gust(hour: &PointHour) -> f64 {
    hour.gust.unwrap().speed.ms()
}

#[test]
fn vectors_of_the_description_come_out() {
    let wind = same(from(270.0, 10.0 * growth(1000.0)));
    blows(&over(&even(PLAIN), &wind), [10.0, 0.0]);
    blows(&over(&even((0.0, 1.0, 0.0, 0)), &wind), [0.0, 10.0]);
    blows(&over(&even((-0.5, 0.25, 0.0, 2)), &wind), [-5.0, 2.5]);
    assert!((growth(1000.0) - 1.79).abs() < 0.005);
}

#[test]
fn wind_turns_with_that_of_the_models() {
    let relief = even((0.6, 0.3, 0.0, 0));
    let speed = 10.0;
    for degrees in (0..=720).map(|half| f64::from(half) / 2.0) {
        let hour = over(&relief, &same(from(degrees, speed * growth(1000.0))));
        let [along, left] = [from(degrees, speed), from(degrees - 90.0, speed)];
        blows(
            &hour,
            [0, 1].map(|axis| 0.6 * along[axis] + 0.3 * left[axis]),
        );
    }
}

#[test]
fn directions_are_joined_around_the_north_too() {
    let relief = uneven(|number| (number as f32, 0.0, 0.0, 0));
    for (degrees, expected) in [
        (0.0, 0.0),
        (22.5, 0.5),
        (45.0, 1.0),
        (315.0, 7.0),
        // The next one after the last is the first.
        (337.5, 3.5),
        (351.0, 1.4),
        (360.0, 0.0),
    ] {
        let hour = over(&relief, &same(from(degrees, 10.0 * growth(1000.0))));
        blows(&hour, from(degrees, 10.0 * expected));
    }
    // The first direction need not be the north.
    let turned = Library {
        first_deg: 15.0,
        ..Library::even(grid(), &[0, 1, 2, 3].map(|one| (one as f32, 0.0, 0.0, 0)))
    };
    let hour = over(&read(&turned), &same(from(0.0, 10.0 * growth(1000.0))));
    blows(&hour, from(0.0, 10.0 * 3.0 * 15.0 / 90.0));
}

#[test]
fn height_of_the_cell_is_not_counted_twice() {
    let wind = same(from(200.0, 20.0));
    // Stronger than without the relief at both heights, otherwise that gust would stay.
    let at = |height| both(&even((2.0, 0.0, 0.0, 0)), &wind, (cell(), height));
    let (low, high) = (at(3100.0), at(4300.0));
    assert_ne!(low[0].wind.values, high[0].wind.values);
    assert_eq!(low[1].wind, high[1].wind);
    assert_eq!(low[1].gust, high[1].gust);
}

#[test]
fn every_family_is_brought_over_by_itself() {
    // Nothing is left of a wind from the north, that from the west is as over the plain.
    let relief = uneven(|number| {
        if number == 0 {
            (0.0, 0.0, 0.0, 0)
        } else {
            PLAIN
        }
    });
    let winds = Winds {
        gfs: Some(from(0.0, 20.0 * growth(1000.0))),
        ifs: Some(from(270.0, 20.0 * growth(1000.0))),
    };
    let hour = over(&relief, &winds);
    blows(&hour, [10.0, 0.0]);
    // ICON has no wind high above the ground, so it has no voice and is missed.
    assert!(hour.wind.voices[1].is_err());
    assert_eq!(hour.wind.flags, Flags::MISSING_INPUT);
    assert!(hour.gust_voices[1].is_ok());
    let alone = Winds { ifs: None, ..winds };
    let hour = over(&relief, &alone);
    blows(&hour, [0.0, 0.0]);
    assert_eq!(hour.wind.flags, Flags::MISSING_INPUT | Flags::DEGRADED);
}

#[test]
fn gust_keeps_what_the_models_add_and_what_the_whirls_need() {
    let wind = same(from(270.0, 10.0 * growth(1000.0)));
    let hour = over(&even((1.5, 0.0, 0.0, 0)), &wind);
    assert!((gust(&hour) - (15.0 + MODEL_GUST - NEAR[0])).abs() < 1e-5);
    // Behind a ridge: 0.1 of the speed is left, a deviation is 0.6 of it.
    let hour = over(&even((-0.1, 0.0, 0.54, 2)), &wind);
    assert!((gust(&hour) - 19.0).abs() < 1e-5, "{}", gust(&hour));
    assert_eq!(hour.gust.unwrap().kind, GustKind::Proxy);
    assert!(hour.gust_flags.contains(Flags::PROXY));
}

#[test]
fn unknown_places_keep_the_usual_wind_with_a_mark() {
    let wind = same(from(10.0, 20.0));
    let mut library = Library::even(grid(), &[PLAIN; 8]);
    library.directions[1].1[cell().index()] = UNKNOWN;
    let relief = read(&library);
    let kept = |relief: &Relief, winds: &Winds, cell: Cell| {
        let [usual, found] = both(relief, winds, (cell, HEIGHT));
        let marked = Flags::WITHOUT_RELIEF;
        assert!(!usual.wind.flags.contains(marked));
        let is_marked = found.wind.flags == usual.wind.flags | marked;
        let values = |hour: &PointHour| (hour.wind.values, hour.gust, hour.gust_flags);
        let is_kept = values(&found) == values(&usual);
        assert_eq!(is_marked, is_kept);
        is_kept
    };
    assert!(kept(&relief, &wind, cell()));
    assert!(!kept(&relief, &wind, Cell::new(17, 26).unwrap()));
    // Exactly from the north the other direction plays no part.
    assert!(!kept(&relief, &same(from(0.0, 20.0)), cell()));
    // It is enough that one family needs it.
    let winds = Winds {
        gfs: Some(from(200.0, 20.0)),
        ..wind
    };
    assert!(kept(&relief, &winds, cell()));

    // A missing direction is not replaced by farther ones.
    let mut library = Library::even(grid(), &[PLAIN; 8]);
    library.directions[1] = (0, vec![UNKNOWN; CELLS]);
    let relief = read(&library);
    for (degrees, expected) in [(10.0, true), (80.0, true), (100.0, false), (350.0, false)] {
        let wind = same(from(degrees, 20.0));
        assert_eq!(kept(&relief, &wind, cell()), expected, "{degrees}");
    }

    // One family without its direction takes the whole hour back, in every cell.
    let winds = Winds {
        gfs: Some(from(200.0, 20.0)),
        ifs: Some(from(10.0, 20.0)),
    };
    for number in [0, cell().index(), CELLS - 1] {
        assert!(kept(&relief, &winds, Cell::from_index(number).unwrap()));
    }

    // The wind near the ground of a model does not stand for the one high above it.
    let none = Winds {
        gfs: None,
        ifs: None,
    };
    assert!(kept(&even(PLAIN), &none, cell()));
    // Neither where it could be carried that far and would be strong enough.
    let low = Anchor {
        height_m: 500.0,
        from_ms: 0.0,
        full_ms: 1.0,
    };
    let library = Library::even(grid(), &[PLAIN; 8]).bytes();
    let low = Relief::read(&library, grid(), low).unwrap();
    assert!(!kept(&low, &same(from(200.0, 20.0)), cell()));
    assert!(kept(&low, &none, cell()));
}

#[test]
fn weak_wind_comes_over_without_a_jump() {
    let parts = (-0.2, 0.1, 1.5, 0);
    let relief = even(parts);
    let hours = (400..=1100).map(|speed| {
        let speed = f64::from(speed) / 100.0;
        let [usual, found] = both(&relief, &same(from(270.0, speed)), (cell(), HEIGHT));
        (speed, usual, found)
    });
    let hours: Vec<_> = hours.collect();
    for (speed, usual, found) in &hours {
        let wind = |hour: &PointHour| hour.wind.values;
        assert_eq!(wind(usual) == wind(found), *speed <= 5.0, "{speed}");
        let is_marked = found.wind.flags.contains(Flags::WITHOUT_RELIEF);
        assert_eq!(is_marked, *speed < 10.0, "{speed}");
        let [u, v] = wind(found).unwrap();
        assert!(gust(found) >= u.hypot(v), "{speed}");
    }
    for pair in hours.windows(2) {
        let [(speed, _, one), (_, _, other)] = pair else {
            unreachable!()
        };
        let [one_wind, other_wind] = [one, other].map(|hour| hour.wind.values.unwrap());
        let apart = (one_wind[0] - other_wind[0]).hypot(one_wind[1] - other_wind[1]);
        assert!(apart < 0.05, "{apart} at {speed}");
        let apart = (gust(one) - gust(other)).abs();
        assert!(apart < 0.05, "{apart} at {speed}");
    }
    // Half of the way is half of each.
    let (_, usual, half) = hours[350];
    let whole = Anchor {
        from_ms: 0.0,
        full_ms: 1.0,
        ..ANCHOR
    };
    let library = Library::even(grid(), &[parts; 8]);
    let whole = Relief::read(&library.bytes(), grid(), whole).unwrap();
    let whole = over(&whole, &same(from(270.0, 7.5)));
    let [one, other] = [usual, whole].map(|hour| hour.wind.values.unwrap());
    blows(
        &half,
        [0, 1].map(|axis| f64::midpoint(one[axis], other[axis])),
    );
    assert!(gust(&whole) > gust(&usual) + 1.0);
    let expected = f64::midpoint(gust(&usual), gust(&whole));
    assert!((gust(&half) - expected).abs() < 1e-9);
}

#[test]
fn all_cells_and_families_have_one_share() {
    let mut library = Library::even(grid(), &[PLAIN; 8]);
    let other = Cell::new(100, 3).unwrap();
    for (_, cells) in &mut library.directions {
        cells[other.index()] = (-0.5, 0.5, 0.0, 2);
    }
    let relief = read(&library);
    // By themselves the first is too weak and the second is strong, together they are 8.5.
    let winds = Winds {
        gfs: Some([4.0, 0.0]),
        ifs: Some([13.0, 0.0]),
    };
    let mean = 8.5 / growth(1000.0);
    for (cell, height, [u, v]) in [
        (cell(), HEIGHT, [mean, 0.0]),
        (other, 4100.0, [-0.5 * mean, 0.5 * mean]),
    ] {
        let [usual, found] = both(&relief, &winds, (cell, height));
        let usual = usual.wind.values.unwrap();
        let mixed = [0.3 * usual[0] + 0.7 * u, 0.3 * usual[1] + 0.7 * v];
        blows(&found, mixed);
    }
}

#[test]
fn calm_behind_a_ridge_has_gusts_at_every_share() {
    let relief = even((0.2, 0.0, 0.2, 0));
    for (speed, least) in [(5.05, 1.5), (7.5, 1.5), (9.95, 2.0), (20.0, 4.0)] {
        let [usual, hour] = both(&relief, &same(from(270.0, speed)), (cell(), HEIGHT));
        let [u, v] = hour.wind.values.unwrap();
        let wind = u.hypot(v);
        assert!(
            gust(&hour) > least * wind,
            "{speed}: {} {wind}",
            gust(&hour)
        );
        // The mean wind alone would look like a shelter.
        let [before, _] = usual.wind.values.unwrap();
        assert!(wind < before, "{speed}: {wind} {before}");
    }
}

/// Nobody has measured the calmness behind the ridges.
#[test]
fn shelter_makes_neither_the_gust_nor_the_chill_milder() {
    let (mut usual_gusts, mut new_gusts) = (0, 0);
    for parts in [
        (0.0, 0.0, 0.0, 0),
        (-0.1, 0.05, 0.01, 2),
        (0.5, 0.1, 0.05, 0),
        (-0.1, 0.0, 0.54, 2),
        (1.8, 0.0, 0.02, 0),
    ] {
        let relief = even(parts);
        for speed in [3.0, 5.5, 7.5, 9.9, 12.0, 30.0] {
            let place = (cell(), HEIGHT);
            let [usual, hour] = both(&relief, &same(from(225.0, speed)), place);
            assert!(gust(&hour) >= gust(&usual), "{parts:?} {speed}");
            let of_wind = |hour: &PointHour| {
                let [u, v] = hour.wind.values.unwrap();
                u.hypot(v)
            };
            let chilling = hour.chilling.unwrap().ms();
            assert!((usual.chilling.unwrap().ms() - of_wind(&usual)).abs() < 1e-9);
            assert!((chilling - of_wind(&usual).max(of_wind(&hour))).abs() < 1e-9);
            if gust(&hour) > gust(&usual) {
                new_gusts += 1;
            } else {
                // With its own kind and remarks.
                assert_eq!(hour.gust, usual.gust);
                assert_eq!(hour.gust_flags, usual.gust_flags);
                assert_eq!(hour.gust_voices, usual.gust_voices);
                usual_gusts += 1;
            }
        }
    }
    assert!(
        usual_gusts > 10 && new_gusts > 8,
        "{usual_gusts} {new_gusts}"
    );
}

#[test]
fn places_where_the_air_goes_back_are_marked() {
    let back: Parts = (-0.5, 0.25, 0.0, 2);
    // From the east, the south and the west the air goes on.
    let relief = uneven(|number| match number {
        1 | 7 => back,
        // A changed ground is another thing.
        4 => (1.0, 0.0, 0.0, 4),
        _ => PLAIN,
    });
    let marked = |winds: &Winds| {
        let hour = over(&relief, winds);
        hour.wind.flags.contains(Flags::WITHOUT_RELIEF)
    };
    for (degrees, expected) in [
        // Exactly from the north its neighbours have no weight.
        (0.0, false),
        (0.5, true),
        (359.5, true),
        (45.0, true),
        (89.5, true),
        (90.0, false),
        (135.0, false),
        (180.0, false),
        (269.5, false),
        (270.5, true),
    ] {
        assert_eq!(marked(&same(from(degrees, 20.0))), expected, "{degrees}");
    }
    // One family is enough, and the wind is still the new one.
    let winds = Winds {
        gfs: Some(from(180.0, 20.0)),
        ifs: Some(from(45.0, 20.0)),
    };
    assert!(marked(&winds));
    let turned = Winds {
        gfs: winds.ifs,
        ifs: winds.gfs,
    };
    assert!(marked(&turned));
    let speed = 10.0;
    let hour = over(&relief, &same(from(45.0, speed * growth(1000.0))));
    let [along, left] = [from(45.0, speed), from(-45.0, speed)];
    blows(
        &hour,
        [0, 1].map(|axis| -0.5 * along[axis] + 0.25 * left[axis]),
    );
}

/// Directions of the second version.
const ELEVEN: [f32; 11] = [
    0.0, 45.0, 90.0, 135.0, 180.0, 202.5, 225.0, 247.5, 270.0, 292.5, 315.0,
];

/// The same parts everywhere in every of these directions.
fn of_degrees(degrees: &[f32], parts: impl Fn(usize) -> Parts) -> Library {
    let parts: Vec<_> = (0..degrees.len()).map(parts).collect();
    Library {
        uneven: Some(degrees.to_vec()),
        ..Library::even(grid(), &parts)
    }
}

#[test]
fn directions_with_different_steps_are_joined_by_their_own_gaps() {
    let relief = read(&of_degrees(&ELEVEN, |number| (number as f32, 0.0, 0.0, 0)));
    let share = 44.0 / 45.0;
    for (degrees, expected) in [
        (213.75, 4.5 + 1.0),
        (337.5, 5.0),
        (359.0, 10.0 * (1.0 - share)),
        (22.5, 0.5),
        (247.5, 7.0),
        (185.625, 4.25),
        (315.0, 10.0),
    ] {
        // Many times the usual wind, a part of it stays within the limits of the numbers.
        let hour = over(&relief, &same(from(degrees, 10.0 * growth(1000.0))));
        blows(&hour, from(degrees, 10.0 * expected));
    }

    // Everywhere the same is the same as with an even step.
    let parts = (0.6, 0.3, 0.1, 0);
    let (one, other) = (even(parts), read(&of_degrees(&ELEVEN, |_| parts)));
    for degrees in (0..720).map(|half| f64::from(half) / 2.0) {
        let winds = same(from(degrees, 15.0));
        let [one, other] = [&one, &other].map(|relief| over(relief, &winds));
        let [u, v] = one.wind.values.unwrap();
        blows(&other, [u, v]);
        assert!((gust(&one) - gust(&other)).abs() < 1e-9, "{degrees}");
        assert_eq!(one.wind.flags, other.wind.flags);
    }
}

#[test]
fn rules_of_the_cells_hold_with_different_steps_too() {
    let marked = |library: &Library, degrees: f64| {
        let hour = over(&read(library), &same(from(degrees, 20.0)));
        hour.wind.flags.contains(Flags::WITHOUT_RELIEF)
    };
    // A direction without an answer takes both gaps next to it and no others.
    let mut absent = of_degrees(&ELEVEN, |_| PLAIN);
    absent.directions[1] = (0, vec![UNKNOWN; CELLS]);
    let back = of_degrees(&ELEVEN, |number| match number {
        1 => (-0.5, 0.25, 0.0, 2),
        _ => PLAIN,
    });
    for library in [&absent, &back] {
        for (degrees, expected) in [
            (0.0, false),
            (1.0, true),
            (45.0, true),
            (89.0, true),
            (90.0, false),
            (91.0, false),
            (350.0, false),
        ] {
            assert_eq!(marked(library, degrees), expected, "{degrees}");
        }
    }
    let [usual, hour] = both(&read(&back), &same(from(45.0, 20.0)), (cell(), HEIGHT));
    assert!(gust(&hour) >= gust(&usual));
    assert!(hour.chilling >= usual.chilling);
}

#[test]
fn only_a_full_circle_of_different_steps_is_read() {
    let found = |degrees: &[f32]| {
        let library = of_degrees(degrees, |_| PLAIN);
        Relief::read(&library.bytes(), grid(), ANCHOR).map(|_| ())
    };
    let changed = |number: usize, degrees: f32| {
        let mut all = ELEVEN;
        all[number] = degrees;
        found(&all)
    };
    let order = |number| Err(ReliefError::Order(number));
    let gap = |from, to| Err(ReliefError::Gap { from, to });
    assert_eq!(found(&ELEVEN), Ok(()));
    let eighths: [f32; 8] = std::array::from_fn(|number| number as f32 * 45.0);
    assert_eq!(found(&eighths), Ok(()));
    assert_eq!(found(&eighths.map(|one| one + 10.0)), Ok(()));
    let many =
        |count: usize| -> Vec<f32> { (0..count).map(|number| (number * 15) as f32).collect() };
    assert_eq!(found(&many(24)), Ok(()));

    // A wrong order, a repeat and what is not a direction.
    assert_eq!(changed(5, 226.0), order(6));
    assert_eq!(changed(5, 180.0), order(5));
    assert_eq!(changed(0, -1.0), order(0));
    assert_eq!(changed(10, 360.0), order(10));
    for (number, degrees) in [(0, f32::NAN), (4, f32::NAN), (10, f32::INFINITY)] {
        assert_eq!(changed(number, degrees), order(number));
    }
    assert_eq!(changed(1, 46.0), gap(0.0, 46.0));
    assert_eq!(changed(9, 269.0), order(9));
    // Over the north.
    assert_eq!(changed(10, 314.0), gap(314.0, 0.0));
    assert_eq!(changed(0, 1.0), gap(315.0, 1.0));

    let counted = |count| Err(ReliefError::Count { version: 2, count });
    assert_eq!(found(&eighths[..7]), counted(7));
    let closer: Vec<_> = (0..25).map(|number| number as f32 * 14.0).collect();
    assert_eq!(found(&closer), counted(25));

    let good = of_degrees(&ELEVEN, |_| PLAIN).bytes();
    let error = |bytes: &[u8]| Relief::read(bytes, grid(), ANCHOR).unwrap_err();
    for wrong in [&good[..good.len() - 1], &[&good[..], &[0]].concat()] {
        assert!(matches!(error(wrong), ReliefError::Size { .. }));
    }
    // One direction more or less than there are bytes for.
    for count in [10, 12] {
        let mut bytes = good.clone();
        bytes[48] = count;
        assert!(matches!(error(&bytes), ReliefError::Size { .. }), "{count}");
    }
    // The directions of one version are not those of the other one.
    let mut bytes = good.clone();
    bytes[8] = 1;
    assert_eq!(error(&bytes), ReliefError::Uneven);
    bytes[8] = 3;
    assert_eq!(error(&bytes), ReliefError::Version(3));
    assert_eq!(
        ReliefError::Version(3).to_string(),
        "it is a library of version 3, only 1 and 2 can be read"
    );
}

#[test]
fn only_a_whole_library_of_this_area_is_read() {
    let library = Library::even(grid(), &[PLAIN; 8]);
    let good = library.bytes();
    let error = |bytes: &[u8]| Relief::read(bytes, grid(), ANCHOR).unwrap_err();
    assert!(!Relief::read(&good, grid(), ANCHOR).unwrap().is_trial());
    let trial = Library {
        is_trial: true,
        ..Library::even(grid(), &[PLAIN; 4])
    };
    assert!(read(&trial).is_trial());

    let place = Grid::new(Zone::DEFAULT, 460_551, 4_709_835);
    let other = Relief::read(&good, place, ANCHOR).unwrap_err();
    assert_eq!(other, ReliefError::Grid);
    // The same metres in another zone, from both sides.
    let there = Grid::new(Zone::from_epsg(32_644).unwrap(), 460_551, 4_709_805);
    let other = Library::even(there, &[PLAIN; 8]).bytes();
    assert!(Relief::read(&other, there, ANCHOR).is_ok());
    for (bytes, grid) in [(&good, there), (&other, grid())] {
        let refused = Relief::read(bytes, grid, ANCHOR).unwrap_err();
        assert_eq!(refused, ReliefError::Grid);
    }
    let changed = |at: usize, byte: u8| {
        let mut bytes = good.clone();
        bytes[at] ^= byte;
        error(&bytes)
    };
    assert_eq!(changed(8, 1), ReliefError::Version(0));
    assert_eq!(changed(8, 1 ^ 3), ReliefError::Version(3));
    for at in [0, 7, 12] {
        assert_eq!(changed(at, 1), ReliefError::Format, "{at}");
    }
    for at in [16, 20, 30, 38, 46, 92] {
        assert_eq!(changed(at, 1), ReliefError::Grid, "{at}");
    }
    let count = |count| ReliefError::Count { version: 1, count };
    assert_eq!(changed(48, 8 ^ 3), count(3));
    assert_eq!(changed(48, 8 ^ 73), count(73));
    // No memory is taken for a count that cannot be.
    let mut bytes = good.clone();
    bytes[48..52].fill(255);
    assert_eq!(error(&bytes), count(u32::MAX as usize));
    assert!(matches!(changed(48, 8 ^ 9), ReliefError::Size { .. }));
    for at in [128, 159, 256, 300, good.len() - 1] {
        assert_eq!(changed(at, 1), ReliefError::Digest, "{at}");
    }
    for at in [52, 160, 255] {
        assert!(matches!(changed(at, 2), ReliefError::Value(_)), "{at}");
    }
    let short = &good[..good.len() - 1];
    assert!(matches!(error(short), ReliefError::Size { .. }));
    let long = [&good[..], &[0]].concat();
    assert!(matches!(error(&long), ReliefError::Size { .. }));
    assert_eq!(error(&good[..255]), ReliefError::Format);
    assert_eq!(error(&[]), ReliefError::Format);
}

#[test]
fn impossible_numbers_are_refused_even_with_a_right_digest() {
    let error = |change: &dyn Fn(&mut Library)| {
        let mut library = Library::even(grid(), &[PLAIN; 8]);
        change(&mut library);
        Relief::read(&library.bytes(), grid(), ANCHOR).unwrap_err()
    };
    let last = CELLS - 1;
    for parts in [
        (f32::NAN, 0.0, 0.0, 0),
        (0.0, f32::INFINITY, 0.0, 0),
        (0.0, 0.0, f32::NAN, 0),
        (0.0, 0.0, -0.1, 0),
        (11.0, 0.0, 0.0, 0),
        (1.0, 0.0, 0.0, 8),
    ] {
        let found = error(&|library| library.directions[7].1[last] = parts);
        assert!(matches!(found, ReliefError::Value(_)), "{parts:?}");
    }
    // A direction without an answer has none in any cell.
    assert!(matches!(
        error(&|library| library.directions[3].0 = 0),
        ReliefError::Value(_)
    ));
    assert!(matches!(
        error(&|library| library.directions[3].0 = 3),
        ReliefError::Value(_)
    ));
    for first in [-1.0, 45.0] {
        let found = error(&|library| library.first_deg = first);
        assert_eq!(found, ReliefError::Uneven);
    }
}
