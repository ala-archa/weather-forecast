//! Units, missing values and wind in the forecast of one cell.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ala::domain::Seq;
use ala::geo::Cell;
use ala::wire::{Hour, HourField, PlaneField, Point, Static, StaticField, Window};
use serde_json::{Value, json};

fn cell() -> Cell {
    Cell::new(17, 25).unwrap()
}

/// The answer for one hour with the given values.
fn answer(values: &[(HourField, f64)]) -> Value {
    let mut terrain = Static::missing();
    for (field, value) in [(StaticField::Height, 3370.0), (StaticField::Ice, 0.0)] {
        terrain.set(field, cell(), Some(value)).unwrap();
    }
    let mut hour = Hour::missing();
    for &(field, value) in values {
        hour.set(field, cell(), Some(value)).unwrap();
    }
    let mut point = Point::new(Seq::FIRST, cell(), &terrain);
    point.push("2026-01-01T23:00:00Z".parse().unwrap(), &hour.cell(cell()));
    serde_json::to_value(&point).unwrap()
}

fn wind(u: f64, v: f64) -> (Value, Value) {
    let point = answer(&[(HourField::U10, u), (HourField::V10, v)]);
    let hour = &point["series"][0];
    (hour["wind_speed"].clone(), hour["wind_from_deg"].clone())
}

#[test]
fn values_have_physical_units() {
    use HourField::*;
    let values = [
        (T2, -12.3),
        (U10, 3.0),
        (V10, -4.0),
        (Gust, 7.5),
        (Rh2, 81.0),
        (Ps, 678.9),
        (Precip, 0.07),
        (Phase, 3.0),
        (Snowline, 2950.0),
        (Freezing, -120.0),
        (Cloud, 100.0),
        (PWet, 40.0),
        (PGust, 0.0),
        (Chill, -19.9),
        (TP10, -14.0),
        (TP90, -10.1),
        (SnowState, 1.0),
        (Flags, 96.0),
    ];
    assert_eq!(values.len(), HourField::ALL.len());
    let expected = json!({
        "seq": 1, "col": 25, "row": 17, "z_m": 3370, "ice_percent": 0,
        "series": [{
            "start": "2026-01-01T23:00:00Z",
            "t2": -12.3, "u10": 3.0, "v10": -4.0, "gust": 7.5, "rh2": 81, "ps": 678.9,
            "precip": 0.07, "phase": 3, "snowline": 2950, "freezing": -120, "cloud": 100,
            "p_wet": 40, "p_gust": 0, "chill": -19.9, "t_p10": -14.0, "t_p90": -10.1,
            "snow_state": 1, "flags": 96, "wind_speed": 5.0, "wind_from_deg": 323,
        }],
    });
    assert_eq!(answer(&values), expected);
}

#[test]
fn missing_value_is_null_and_zero_is_zero() {
    for &absent in HourField::ALL {
        let values: Vec<_> = HourField::ALL
            .iter()
            .filter(|&&field| field != absent)
            .map(|&field| (field, 0.0))
            .collect();
        let point = answer(&values);
        let hour = &point["series"][0];
        for &field in HourField::ALL {
            let value = &hour[field.spec().id];
            if field == absent {
                assert!(value.is_null(), "{absent:?}");
            } else {
                assert_eq!(value.as_f64(), Some(0.0), "{field:?}");
            }
        }
        let has_wind = ![HourField::U10, HourField::V10].contains(&absent);
        assert_eq!(!hour["wind_speed"].is_null(), has_wind);
        assert!(hour["wind_from_deg"].is_null());
    }
}

#[test]
fn cell_without_a_height_is_empty() {
    let mut point = Point::new(Seq::FIRST, cell(), &Static::missing());
    point.push(
        "2026-01-01T00:00:00Z".parse().unwrap(),
        &Hour::missing().cell(cell()),
    );
    let point = serde_json::to_value(&point).unwrap();
    assert!(point["z_m"].is_null() && point["ice_percent"].is_null());
    let hour = point["series"][0].as_object().unwrap();
    assert_eq!(hour.len(), 21);
    assert_eq!(hour.values().filter(|value| value.is_null()).count(), 20);
}

#[test]
fn direction_is_where_the_wind_comes_from() {
    for (u, v, from) in [
        (0.0, -3.0, 0),
        (-3.0, 0.0, 90),
        (0.0, 3.0, 180),
        (3.0, 0.0, 270),
        (-3.0, -3.0, 45),
        // 359.6 degrees is the north and not 360.
        (0.1, -14.3, 0),
        (0.3, -14.3, 359),
    ] {
        assert_eq!(wind(u, v).1, from, "{u} {v}");
    }
}

#[test]
fn calm_has_a_speed_but_no_direction() {
    assert_eq!(wind(0.0, 0.0), (json!(0.0), Value::Null));
    assert_eq!(wind(0.4, -0.2), (json!(0.45), Value::Null));
    // Rounded to tenths, this one would look like a wind of 0.5 m/s.
    assert_eq!(wind(0.3, 0.3), (json!(0.42), Value::Null));
    assert_eq!(wind(0.0, -0.5), (json!(0.5), json!(0)));
    assert_eq!(wind(0.3, 0.4), (json!(0.5), json!(217)));
}

#[test]
fn window_holds_only_whole_requests() {
    let window = Window {
        first: 13,
        count: 71,
    };
    for (first, count, expected) in [
        (13, 71, true),
        (13, 1, true),
        (83, 1, true),
        (12, 1, false),
        (12, 72, false),
        (13, 72, false),
        (84, 1, false),
        (14, 71, false),
        (13, 0, false),
        (u32::MAX, u32::MAX, false),
    ] {
        assert_eq!(window.contains(first, count), expected, "{first} {count}");
    }
    let nothing = Window { first: 0, count: 0 };
    assert!(!nothing.contains(0, 1));
}
