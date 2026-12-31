//! Levels that are hidden and restored: J24 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use ala::core::{
    Column, Level, Missing, NotRestored, Restorations, Surface, WITHHELD, WindError, restore,
};
use ala::domain::{Flags, Pressure, PressureUnit, WindVector};

/// Heights of the levels of GFS near the hut.
const LEVELS: [(u16, f64); 5] = [
    (700, 3010.0),
    (650, 3580.0),
    (600, 4190.0),
    (550, 4850.0),
    (500, 5600.0),
];

fn hpa(value: u16) -> Pressure {
    Pressure::new(value.into(), PressureUnit::HPa).unwrap()
}

fn wind(u: f64, v: f64) -> Option<WindVector> {
    Some(WindVector::new(u, v).unwrap())
}

fn ground(height: f64, pressure: u16) -> Surface {
    Surface {
        height,
        pressure: Some(hpa(pressure)),
        temperature: Some(0.0),
        humidity: None,
        wind: wind(1.0, 1.0),
    }
}

/// Everything changes evenly with the height.
fn even() -> Vec<Level> {
    let level = |(pressure, height): (u16, f64)| Level {
        height,
        pressure: hpa(pressure),
        temperature: Some(-height / 200.0),
        humidity: None,
        wind: wind(height / 500.0, 10.0 - height / 1000.0),
    };
    LEVELS.map(level).to_vec()
}

fn near(found: f64, expected: f64) -> bool {
    (found - expected).abs() < 1e-9
}

#[test]
fn even_profile_is_restored_exactly() {
    for (hidden, share) in WITHHELD.into_iter().zip([570.0 / 1180.0, 660.0 / 1410.0]) {
        let found = restore(&ground(2900.0, 710), &even(), hidden).unwrap();
        assert!(near(found.share, share), "{found:?}");
        assert!(near(found.temperature.unwrap(), 0.0));
        let error = found.wind.unwrap();
        assert!(near(error.speed, 0.0) && near(error.vector, 0.0));
    }
}

/// The hidden values are only compared with: they do not change what is restored.
#[test]
fn hidden_level_does_not_take_part() {
    let surface = ground(2900.0, 710);
    for (number, hidden) in [(1, WITHHELD[0]), (3, WITHHELD[1])] {
        let mut levels = even();
        levels[number].temperature = levels[number].temperature.map(|t| t - 3.0);
        let truth = levels[number].wind.unwrap();
        levels[number].wind = wind(truth.u() + 3.0, truth.v() - 4.0);
        let found = restore(&surface, &levels, hidden).unwrap();
        assert!(near(found.temperature.unwrap(), 3.0));
        let error = found.wind.unwrap();
        assert!(near(error.vector, 5.0));
        let speed = |u: f64, v: f64| (u * u + v * v).sqrt();
        let expected = speed(truth.u(), truth.v()) - speed(truth.u() + 3.0, truth.v() - 4.0);
        assert!(near(error.speed, expected));
    }
}

#[test]
fn opposite_winds_leave_a_calm_in_the_middle() {
    let mut levels = even();
    levels[1].height = 3600.0;
    levels[0].wind = wind(8.0, -6.0);
    levels[1].wind = wind(3.0, 4.0);
    levels[2].wind = wind(-8.0, 6.0);
    let found = restore(&ground(2900.0, 710), &levels, WITHHELD[0]).unwrap();
    assert!(near(found.share, 0.5));
    // The mean of the speeds would be 10 m/s and the error 5.
    let expected = WindError {
        speed: -5.0,
        vector: 5.0,
    };
    let error = found.wind.unwrap();
    assert!(near(error.speed, expected.speed) && near(error.vector, expected.vector));
}

/// The support of a wind at 10 m above 4900 m is found by the height, not by the name of
/// the level.
#[test]
fn j24_target_above_550_hpa_takes_it_and_500() {
    let mut levels = even();
    levels[3].wind = wind(10.0, -20.0);
    levels[4].wind = wind(-10.0, 20.0);
    let column = |levels: &[Level]| Column::new(&ground(3800.0, 640), levels).unwrap();
    let whole = column(&levels).local(4900.0, None).wind.unwrap();
    // A share of 0.08 from 4850 to 5600 m.
    assert!(near(whole.value.u(), 10.0 - 0.08 * 20.0));
    assert!(near(whole.value.v(), -20.0 + 0.08 * 40.0));
    assert_eq!(whole.flags, Flags::NONE);
    // The temperature has a target of its own, 8 m lower.
    let temperature = column(&levels).local(4900.0, None).temperature.unwrap();
    assert!(near(temperature.value, -4902.0 / 200.0));

    // Without the upper levels only the usual reserve is left: the wind of the ground of
    // the model, and nothing when that is too far.
    let part = &levels[..4];
    let reserve = column(part).local(4900.0, None).wind.unwrap();
    assert_eq!(Some(reserve.value), wind(1.0, 1.0));
    assert_eq!(reserve.flags, Flags::EXTRAPOLATED);
    let far = Column::new(&ground(3600.0, 660), part).unwrap();
    assert_eq!(far.local(4900.0, None).wind, Err(Missing::TooFar));
}

#[test]
fn incomplete_profile_is_not_repaired() {
    let surface = ground(2900.0, 710);
    let [first, second] = WITHHELD;
    let reason =
        |surface: &Surface, levels: &[Level], hidden| restore(surface, levels, hidden).unwrap_err();
    // 500 hPa does not stand in for 600.
    let mut levels = even();
    levels.remove(2);
    for hidden in [first, second] {
        assert_eq!(reason(&surface, &levels, hidden), NotRestored::NoLevel);
    }
    // Under the ground by the pressure or by the height.
    for ground in [ground(2900.0, 700), ground(3010.0, 710)] {
        assert_eq!(reason(&ground, &even(), first), NotRestored::NoLevel);
        assert!(restore(&ground, &even(), second).is_ok());
    }
    let mut levels = even();
    levels[4].height = levels[2].height + 1800.0;
    assert!(restore(&surface, &levels, second).is_ok());
    levels[4].height += 0.5;
    assert_eq!(reason(&surface, &levels, second), NotRestored::TooFar);
    // A wrong order refuses the other pair too.
    let mut levels = even();
    levels.swap(3, 4);
    assert_eq!(reason(&surface, &levels, first), NotRestored::Disordered);
    let unknown = Surface {
        pressure: None,
        ..surface
    };
    assert_eq!(reason(&unknown, &even(), first), NotRestored::NoGround);

    // Without the wind the temperature is still compared.
    let mut levels = even();
    levels[2].wind = None;
    levels[4].temperature = Some(f64::NAN);
    let mut totals = Restorations::default();
    for hidden in [first, second] {
        totals.add(restore(&surface, &levels, hidden));
    }
    totals.add(Err(NotRestored::NoLevel));
    assert_eq!((totals.temperature.count, totals.vector.count), (1, 0));
    assert_eq!((totals.speed.mean(), totals.no_wind.len()), (None, 2));
    assert_eq!(totals.no_wind[&NotRestored::NoValue], 2);
    assert_eq!(totals.no_temperature[&NotRestored::NoValue], 1);
    assert_eq!(totals.no_temperature[&NotRestored::NoLevel], 1);
}

#[test]
fn errors_are_added_without_their_signs() {
    let mut totals = Restorations::default();
    for change in [1.0, -3.0] {
        let mut levels = even();
        levels[1].temperature = levels[1].temperature.map(|t| t + change);
        totals.add(restore(&ground(2900.0, 710), &levels, WITHHELD[0]));
    }
    assert_eq!(totals.temperature.count, 2);
    assert!(near(totals.temperature.mean().unwrap(), 2.0));
    assert!(near(totals.temperature.largest, 3.0));
}
