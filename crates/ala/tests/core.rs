// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use ala::core::{
    Column, ColumnError, Crossing, Gust, GustKind, Humidity, Level, Missing, Surface, chill, phase,
    published_gust, relative_humidity, saturation, wet_bulb,
};
use ala::domain::{
    Flags, Phase, Pressure, PressureUnit, SnowState, SpeedUnit, WindSpeed, WindVector,
};

/// The reference functions of the specification.
#[rustfmt::skip]
#[allow(dead_code, clippy::all)]
#[path = "../../../doc/ala-archa-rust-spec-v1.0/lab/src/lib.rs"]
mod reference;

const CARRIED: Flags = Flags::EXTRAPOLATED;

fn hpa(value: f64) -> Pressure {
    Pressure::new(value, PressureUnit::HPa).unwrap()
}

fn ms(value: f64) -> WindSpeed {
    WindSpeed::new(value, SpeedUnit::MetersPerSecond).unwrap()
}

fn vector(u: f64, v: f64) -> WindVector {
    WindVector::new(u, v).unwrap()
}

/// Ground of a model at 3000 m and 700 hPa.
fn surface(temperature: f64) -> Surface {
    Surface {
        height: 3000.0,
        pressure: Some(hpa(700.0)),
        temperature: Some(temperature),
        humidity: None,
        wind: None,
    }
}

fn level(height: f64, temperature: f64) -> Level {
    Level {
        height,
        // Falls with height evenly, only the order matters here.
        pressure: hpa(700.0 - (height - 3000.0) / 20.0),
        temperature: Some(temperature),
        humidity: None,
        wind: None,
    }
}

fn windy(height: f64, u: f64, v: f64) -> Level {
    Level {
        temperature: None,
        wind: Some(vector(u, v)),
        ..level(height, 0.0)
    }
}

fn column(surface: Surface, levels: &[(f64, f64)]) -> Column {
    let levels: Vec<_> = levels.iter().map(|&(z, t)| level(z, t)).collect();
    Column::new(&surface, &levels).unwrap()
}

/// Column of saturated air: its wet bulb temperature is its temperature.
fn saturated(temperature: f64, levels: &[(f64, f64)]) -> Column {
    let humidity = Some(Humidity::Relative(100.0));
    let bottom = Surface {
        humidity,
        ..surface(temperature)
    };
    let levels: Vec<_> = levels
        .iter()
        .map(|&(z, t)| Level {
            humidity,
            ..level(z, t)
        })
        .collect();
    Column::new(&bottom, &levels).unwrap()
}

#[track_caller]
fn close(actual: f64, expected: f64, tolerance: f64) {
    assert!(
        (actual - expected).abs() <= tolerance,
        "{actual} is not {expected}"
    );
}

#[track_caller]
fn temperature_is(column: &Column, height: f64, expected: f64, flags: Flags) {
    let found = column.temperature(height, None).unwrap();
    close(found.value, expected, 1e-9);
    assert_eq!(found.flags, flags);
}

/// Repeatable numbers from 0 to 1.
fn random(seed: &mut u64) -> f64 {
    *seed = seed
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(1_442_695_040_888_963_407);
    (*seed >> 33) as f64 / (1_u64 << 31) as f64
}

// Vertical profile.

#[test]
fn temperature_is_interpolated_from_two_metres_above_the_ground() {
    // T09 of the addendum.
    let warm = column(surface(0.0), &[(3302.0, 3.0), (3602.0, 6.0)]);
    temperature_is(&warm, 3372.0, 3.7, Flags::NONE);
    temperature_is(&warm, 3002.0, 0.0, Flags::NONE);
    temperature_is(&warm, 3152.0, 1.5, Flags::NONE);
    temperature_is(&warm, 3302.0, 3.0, Flags::NONE);
    temperature_is(&warm, 3602.0, 6.0, Flags::NONE);
    // An inversion inside a pair is kept, however steep it is.
    let steep = column(surface(-10.0), &[(3202.0, 0.0)]);
    temperature_is(&steep, 3102.0, -5.0, Flags::NONE);
}

#[test]
fn temperature_below_the_model_ground_follows_the_limited_gradient() {
    for (level, gradient) in [(-2.0, -4.0), (-9.0, -10.0), (6.0, 5.0)] {
        let column = column(surface(0.0), &[(3502.0, level)]);
        close(column.gradient(2502.0).unwrap(), gradient, 1e-9);
        temperature_is(&column, 2502.0, -0.5 * gradient, CARRIED);
        temperature_is(&column, 4502.0, level + gradient, CARRIED);
    }
}

#[test]
fn value_is_not_carried_farther_than_the_limit() {
    let lonely = column(surface(-5.0), &[]);
    // T08 of the addendum: the heights of the site and of the model ground.
    temperature_is(&lonely, 3372.0, -7.405, CARRIED);
    let high = Surface {
        height: 3618.0,
        ..surface(-5.0)
    };
    temperature_is(&column(high, &[]), 3372.0, -3.388, CARRIED);

    temperature_is(&lonely, 4202.0, -12.8, CARRIED);
    temperature_is(&lonely, 1802.0, 2.8, CARRIED);
    for height in [4203.0, 1801.0, f64::NAN, f64::INFINITY] {
        let found = lonely.temperature(height, None);
        assert_eq!(found, Err(Missing::TooFar), "{height}");
    }
}

#[test]
fn gradient_of_another_source_is_only_a_reserve() {
    let lonely = column(surface(-5.0), &[]);
    let found = lonely.temperature(3502.0, Some(-4.0)).unwrap();
    close(found.value, -7.0, 1e-9);
    assert_eq!(found.flags, CARRIED | Flags::BORROWED);
    let found = lonely.temperature(3502.0, Some(f64::NAN)).unwrap();
    close(found.value, -8.25, 1e-9);
    assert_eq!(found.flags, CARRIED);

    let own = column(surface(0.0), &[(3502.0, -4.0)]);
    let found = own.temperature(2502.0, Some(-1.0)).unwrap();
    close(found.value, 4.0, 1e-9);
    assert_eq!(found.flags, CARRIED);
}

#[test]
fn gradient_needs_a_pair_at_a_suitable_distance() {
    for (distance, suitable) in [
        (149.0, false),
        (150.0, true),
        (1800.0, true),
        (1801.0, false),
    ] {
        let column = column(surface(0.0), &[(3002.0 + distance, -0.3)]);
        assert_eq!(column.gradient(3000.0).is_some(), suitable, "{distance}");
    }
    let close_pair = column(
        surface(0.0),
        &[(3102.0, 1.0), (3602.0, -3.0), (4602.0, -8.0)],
    );
    // The nearest neighbours are too close, so the next pair is taken.
    close(close_pair.gradient(3002.0).unwrap(), -5.0, 1e-9);
    close(close_pair.gradient(4900.0).unwrap(), -5.0, 1e-9);
    // Both pairs are equally far, the lower one wins.
    let equal = column(
        surface(0.0),
        &[(3202.0, -1.0), (3402.0, -1.0), (3602.0, -1.8)],
    );
    close(equal.gradient(3302.0).unwrap(), 0.0, 1e-9);
}

#[test]
fn wide_gap_is_not_interpolated() {
    let whole = column(surface(0.0), &[(4802.0, -9.0)]);
    temperature_is(&whole, 3902.0, -4.5, Flags::NONE);
    let gap = column(surface(0.0), &[(5002.0, -9.0)]);
    // The gradient is the reserve one, and the nearest known height is taken.
    temperature_is(&gap, 3502.0, -3.25, CARRIED);
    temperature_is(&gap, 4502.0, -5.75, CARRIED);
    // The lower one of two equally far.
    temperature_is(&gap, 4002.0, -6.5, CARRIED);
}

#[test]
fn levels_under_the_ground_are_left_out() {
    let clean = column(surface(0.0), &[(3500.0, -3.0)]);
    let mut levels = [
        level(2500.0, 50.0),
        level(3000.0, 50.0),
        // Above the ground by height, but not by pressure.
        level(3100.0, 50.0),
        level(3500.0, -3.0),
    ];
    levels[0].pressure = hpa(750.0);
    levels[1].pressure = hpa(699.0);
    levels[2].pressure = hpa(700.0);
    assert_eq!(Column::new(&surface(0.0), &levels), Ok(clean));

    // Between the ground and the point of the temperature only the pressure is of use.
    let low = column(surface(0.0), &[(3001.0, 50.0), (3502.0, -5.0)]);
    temperature_is(&low, 3252.0, -2.5, Flags::NONE);
}

#[test]
fn broken_column_is_not_repaired() {
    let (low, middle, high) = (level(3300.0, 1.0), level(3600.0, 0.0), level(3900.0, -1.0));
    let new = |levels: &[Level]| Column::new(&surface(0.0), levels);
    assert!(new(&[low, middle, high]).is_ok());
    assert_eq!(new(&[middle, low, high]), Err(ColumnError::Disordered));
    assert_eq!(new(&[low, low]), Err(ColumnError::Disordered));
    for broken in [
        Level {
            pressure: low.pressure,
            ..middle
        },
        Level {
            height: low.height,
            ..middle
        },
    ] {
        assert_eq!(new(&[low, broken, high]), Err(ColumnError::Disordered));
    }
    let nowhere = Surface {
        height: f64::NAN,
        ..surface(0.0)
    };
    assert_eq!(
        Column::new(&nowhere, &[]),
        Err(ColumnError::NoSurfaceHeight)
    );
}

#[test]
fn missing_values_do_not_become_numbers() {
    let nan = Level {
        height: f64::NAN,
        ..level(3300.0, 1.0)
    };
    let lost = Level {
        temperature: Some(f64::NAN),
        humidity: Some(Humidity::Specific(f64::NAN)),
        ..level(3500.0, 0.0)
    };
    let all = [nan, lost, level(4002.0, -10.0)];
    let holed = Column::new(&surface(0.0), &all).unwrap();
    temperature_is(&holed, 3502.0, -5.0, Flags::NONE);
    assert_eq!(holed.vapour(3502.0, None), Err(Missing::NotGiven));
    assert_eq!(holed.wind(3502.0), Err(Missing::NotGiven));

    // Levels cannot be told from the underground ones without the pressure.
    let unknown = Surface {
        pressure: None,
        ..surface(0.0)
    };
    let unknown = Column::new(&unknown, &all).unwrap();
    temperature_is(&unknown, 3502.0, -3.25, CARRIED);
    assert_eq!(unknown.pressure(3000.0, None), Err(Missing::NotGiven));

    let empty = Surface {
        temperature: None,
        ..surface(0.0)
    };
    let levels_only = Column::new(&empty, &all).unwrap();
    temperature_is(&levels_only, 3502.0, -6.75, CARRIED);
    let empty = Column::new(&empty, &[]).unwrap();
    assert_eq!(empty.temperature(3002.0, None), Err(Missing::NotGiven));
    // The pressure of the ground itself does not need the temperature.
    assert!(empty.pressure(3000.0, None).is_ok());
    let carried = empty.pressure(3100.0, None);
    assert_eq!(carried, Err(Missing::NoTemperature));
}

/// Temperature and pressure of the standard atmosphere.
fn standard(height: f64) -> (f64, f64) {
    let kelvin = 288.15 - 0.0065 * height;
    let pressure = 1013.25 * (kelvin / 288.15_f64).powf(5.255_88);
    (kelvin - 273.15, pressure)
}

/// All the levels of GFS over a model ground, with wind and humidity that grow evenly.
fn standard_column(ground: f64) -> Column {
    let share = |height: f64| 0.004 - height * 4e-7;
    let (temperature, pressure) = standard(ground);
    let bottom = Surface {
        height: ground,
        pressure: Some(hpa(pressure)),
        temperature: Some(temperature - 0.013),
        humidity: Some(Humidity::Specific(share(ground))),
        wind: Some(vector(ground / 1000.0, -2.0)),
    };
    let levels = [750, 700, 650, 600, 550, 500, 450, 400].map(|pressure| {
        let pressure = f64::from(pressure);
        let height = 288.15 / 0.0065 * (1.0 - (pressure / 1013.25_f64).powf(1.0 / 5.255_88));
        Level {
            height,
            pressure: hpa(pressure),
            temperature: Some(standard(height).0),
            humidity: Some(Humidity::Specific(share(height))),
            wind: Some(vector(height / 1000.0, -2.0)),
        }
    });
    Column::new(&bottom, &levels).unwrap()
}

#[test]
fn whole_column_follows_the_standard_atmosphere() {
    // Grounds of the model below, inside and above the heights of the area.
    for model in [2600.0, 3300.0, 3687.0, 4400.0] {
        let column = standard_column(model);
        for step in 0..=32 {
            let ground = 3300.0 + 50.0 * f64::from(step);
            let local = column.local(ground, None);
            let is_below = ground < model;
            if model - ground > 1200.0 {
                assert_eq!(local.temperature, Err(Missing::TooFar));
                continue;
            }
            let flags = if is_below { CARRIED } else { Flags::NONE };
            let (t, p) = (local.temperature.unwrap(), local.pressure.unwrap());
            close(t.value, standard(ground + 2.0).0, 1e-6);
            // A reserve of 1200 m may be worse than a pair of levels.
            close(p.value.hpa(), standard(ground).1, 0.2);
            let vapour = local.vapour.unwrap();
            let share = if is_below { model } else { ground };
            let share = Humidity::Specific(0.004 - share * 4e-7);
            let expected = share.vapour(None, Some(p.value)).unwrap();
            close(vapour.value.hpa, expected, 0.02);
            assert!(!vapour.value.saturated);
            let wind = local.wind.unwrap();
            let expected = if is_below { model } else { ground + 10.0 } / 1000.0;
            close(wind.value.u(), expected, 0.011);
            close(wind.value.v(), -2.0, 1e-12);
            for found in [t.flags, p.flags, vapour.flags, wind.flags] {
                assert_eq!(found, flags, "{model} {ground}");
            }
        }
    }
}

#[test]
fn all_values_reach_equally_far() {
    let bottom = Surface {
        humidity: Some(Humidity::DewPoint(-9.0)),
        wind: Some(vector(3.0, 4.0)),
        ..surface(-5.0)
    };
    let column = Column::new(&bottom, &[]).unwrap();
    for ground in [1800.0, 4200.0] {
        let local = column.local(ground, None);
        assert!(
            local.temperature.is_ok() && local.vapour.is_ok(),
            "{ground}"
        );
        assert!(local.pressure.is_ok() && local.wind.is_ok(), "{ground}");
    }
    for ground in [1799.0, 4201.0] {
        let local = column.local(ground, None);
        assert_eq!(local.temperature, Err(Missing::TooFar));
        assert_eq!(local.vapour, Err(Missing::TooFar));
        assert_eq!(local.pressure, Err(Missing::TooFar));
        assert_eq!(local.wind, Err(Missing::TooFar));
    }
}

#[test]
fn every_value_is_missing_by_itself() {
    let whole = Surface {
        humidity: Some(Humidity::DewPoint(-9.0)),
        wind: Some(vector(3.0, 4.0)),
        ..surface(-5.0)
    };
    let of = |bottom| Column::new(&bottom, &[]).unwrap().local(3100.0, None);
    let no_humidity = of(Surface {
        humidity: None,
        ..whole
    });
    assert_eq!(no_humidity.vapour, Err(Missing::NotGiven));
    assert_eq!(no_humidity.temperature, of(whole).temperature);
    assert_eq!(no_humidity.pressure, of(whole).pressure);
    let no_pressure = of(Surface {
        pressure: None,
        ..whole
    });
    assert_eq!(no_pressure.pressure, Err(Missing::NotGiven));
    assert_eq!(no_pressure.vapour, Err(Missing::NoPressure));
    assert_eq!(no_pressure.temperature, of(whole).temperature);
    let no_temperature = of(Surface {
        temperature: None,
        ..whole
    });
    assert_eq!(no_temperature.temperature, Err(Missing::NotGiven));
    assert_eq!(no_temperature.vapour, Err(Missing::NoTemperature));
    assert_eq!(no_temperature.pressure, Err(Missing::NoTemperature));
    assert_eq!(no_temperature.wind, of(whole).wind);
    let no_wind = of(Surface {
        wind: None,
        ..whole
    });
    assert_eq!(no_wind.wind, Err(Missing::NotGiven));
}

#[test]
fn pressure_is_logarithmic_between_levels() {
    let mut top = level(4000.0, -7.0);
    top.pressure = hpa(343.0);
    let column = Column::new(&surface(0.0), &[top]).unwrap();
    for (height, expected) in [(3000.0, 700.0), (3500.0, 490.0), (4000.0, 343.0)] {
        let found = column.pressure(height, None).unwrap();
        close(found.value.hpa(), expected, 1e-9);
        assert_eq!(found.flags, Flags::NONE);
    }
}

#[test]
fn reserve_pressure_agrees_with_the_standard_atmosphere() {
    let sea = Surface {
        height: 0.0,
        pressure: Some(hpa(1013.25)),
        ..surface(15.0)
    };
    let column = Column::new(&sea, &[]).unwrap();
    // The table of the standard atmosphere at 1000 and -1000 m.
    for (height, expected) in [(1000.0, 898.75), (-1000.0, 1139.3)] {
        let found = column.pressure(height, None).unwrap();
        close(found.value.hpa(), expected, 0.1);
        assert_eq!(found.flags, CARRIED);
    }
    let found = column.pressure(1000.0, Some(-5.0)).unwrap();
    assert_eq!(found.flags, CARRIED | Flags::BORROWED);
}

#[test]
fn wind_components_are_interpolated_from_ten_metres_above_the_ground() {
    let bottom = Surface {
        wind: Some(vector(-4.0, 2.0)),
        ..surface(0.0)
    };
    let levels = [windy(3005.0, 90.0, 90.0), windy(3410.0, 8.0, -6.0)];
    let column = Column::new(&bottom, &levels).unwrap();
    let wind = |height| column.wind(height).map(|found| (found.value, found.flags));
    assert_eq!(wind(3010.0), Ok((vector(-4.0, 2.0), Flags::NONE)));
    assert_eq!(wind(3110.0), Ok((vector(-1.0, 0.0), Flags::NONE)));
    assert_eq!(wind(3410.0), Ok((vector(8.0, -6.0), Flags::NONE)));
    // Nothing to interpolate: the wind of the model ground, not of the level.
    for height in [3009.0, 1810.0, 3411.0, 4210.0] {
        assert_eq!(wind(height), Ok((vector(-4.0, 2.0), CARRIED)), "{height}");
    }
    for height in [1809.0, 4211.0, f64::NAN] {
        assert_eq!(wind(height), Err(Missing::TooFar), "{height}");
    }
}

// Humidity.

#[test]
fn saturation_agrees_with_the_tables() {
    // FAO 56, annex 2, table 2.3, in kPa.
    for (temperature, expected) in [(1.0, 0.657), (10.0, 1.228), (20.0, 2.338), (30.0, 4.243)] {
        close(saturation(temperature) / 10.0, expected, 6e-4);
    }
    for tenth in -500..=450 {
        let temperature = f64::from(tenth) / 10.0;
        close(saturation(temperature), reference::es(temperature), 1e-12);
    }
}

#[test]
fn vapour_comes_from_every_form_of_humidity() {
    let (t, p) = (Some(10.0), Some(hpa(650.0)));
    close(
        Humidity::DewPoint(0.0).vapour(None, None).unwrap(),
        6.108,
        1e-12,
    );
    // Half of 12.28 hPa from the table of FAO.
    close(
        Humidity::Relative(50.0).vapour(t, None).unwrap(),
        6.14,
        0.005,
    );
    // 650 * 0.005 / 0.62389.
    close(
        Humidity::Specific(0.005).vapour(None, p).unwrap(),
        5.2092,
        1e-4,
    );
    assert_eq!(Humidity::Specific(0.0).vapour(None, p), Some(0.0));

    for humidity in [
        Humidity::DewPoint(f64::NAN),
        Humidity::Relative(-1.0),
        Humidity::Relative(100.1),
        Humidity::Relative(f64::NAN),
        Humidity::Specific(-1e-9),
        // Grams instead of kilograms.
        Humidity::Specific(5.0),
        Humidity::Specific(f64::NAN),
    ] {
        assert_eq!(humidity.vapour(t, p), None, "{humidity:?}");
    }
    assert_eq!(Humidity::Relative(50.0).vapour(None, p), None);
    assert_eq!(Humidity::Specific(0.005).vapour(t, None), None);
}

#[test]
fn relative_humidity_stays_within_its_limits() {
    close(relative_humidity(0.0, 3.054).unwrap(), 50.0, 1e-9);
    assert_eq!(relative_humidity(0.0, 0.0), Some(0.0));
    assert_eq!(relative_humidity(0.0, 7.0), Some(100.0));
    for (t, vapour) in [(f64::NAN, 1.0), (0.0, f64::NAN), (0.0, -1.0)] {
        assert_eq!(relative_humidity(t, vapour), None);
    }
}

#[test]
fn wet_bulb_agrees_with_the_reference_and_the_charts() {
    for t in (-55..=50).step_by(5) {
        for rh in [0.5, 1.0, 40.0, 99.0, 100.0, 101.0] {
            for p in [299.0, 300.0, 640.0, 1050.0, 1051.0] {
                let t = f64::from(t);
                let (found, expected) = (wet_bulb(t, rh, hpa(p)), reference::wet(t, rh, p));
                assert_eq!(found.is_some(), expected.is_some(), "{t} {rh} {p}");
                if let (Some(found), Some(expected)) = (found, expected) {
                    close(found, expected, 1e-9);
                }
            }
        }
    }
    // A psychrometric chart at sea level.
    close(wet_bulb(20.0, 50.0, hpa(1013.25)).unwrap(), 13.8, 0.1);
    close(wet_bulb(30.0, 40.0, hpa(1013.25)).unwrap(), 20.1, 0.2);
    assert_eq!(wet_bulb(f64::NAN, 50.0, hpa(640.0)), None);
    assert_eq!(wet_bulb(0.0, f64::NAN, hpa(640.0)), None);
}

#[test]
fn vapour_is_interpolated_by_its_pressure() {
    let bottom = Surface {
        humidity: Some(Humidity::DewPoint(0.0)),
        ..surface(5.0)
    };
    let top = Level {
        humidity: Some(Humidity::Specific(0.0)),
        ..level(3202.0, 3.0)
    };
    let column = Column::new(&bottom, &[top]).unwrap();
    let found = column.vapour(3102.0, None).unwrap();
    close(found.value.hpa, 3.054, 1e-9);
    assert_eq!(found.flags, Flags::NONE);
}

#[test]
fn carried_vapour_keeps_its_share_and_does_not_exceed_saturation() {
    let at = |dew_point, height| {
        let bottom = Surface {
            humidity: Some(Humidity::DewPoint(dew_point)),
            ..surface(5.0)
        };
        let column = Column::new(&bottom, &[]).unwrap();
        let pressure = column.pressure(height - 2.0, None).unwrap().value;
        let found = column.vapour(height, None).unwrap();
        assert_eq!(found.flags, CARRIED);
        (found.value, pressure)
    };
    // The vapour changes together with the pressure of the air.
    for height in [2502.0, 3502.0] {
        let (vapour, pressure) = at(-5.0, height);
        assert!(!vapour.saturated);
        close(vapour.hpa, saturation(-5.0) * pressure.hpa() / 700.0, 1e-9);
    }
    // 1000 m higher it is -1.5 °C there, too cold for this vapour.
    let (vapour, _) = at(4.0, 4002.0);
    assert!(vapour.saturated);
    close(vapour.hpa, saturation(-1.5), 1e-9);
}

// Snow line and phase.

#[test]
fn snow_line_agrees_with_the_reference() {
    let mut seed = 7;
    let mut met = [0; 6];
    for number in 0..3000 {
        let count = 1 + number % 5;
        let start = 12.0 * random(&mut seed) - 4.0;
        let mut points = vec![(3002.0, start)];
        for _ in 0..count {
            let (z, t) = *points.last().unwrap();
            let step = 100.0 + 1690.0 * random(&mut seed);
            points.push((z + step, t + 6.0 * random(&mut seed) - 4.5));
        }
        let column = saturated(start, &points[1..]);

        let (state, height) = reference::crossing(&points, 1.0);
        let line = column.snowline();
        assert_eq!(line.state().code(), state, "{points:?}");
        assert_eq!(line.height().is_some(), height.is_some());
        if let (Some(found), Some(expected)) = (line.height(), height) {
            close(found, expected, 1e-3);
        }
        let zero = reference::crossing(&points, 0.0).1;
        assert_eq!(column.freezing().height().is_some(), zero.is_some());
        if let (Some(found), Some(expected)) = (column.freezing().height(), zero) {
            close(found, expected, 1e-9);
        }
        met[usize::try_from(state).unwrap()] += 1;
    }
    assert!(met[1..5].iter().all(|&count| count > 100), "{met:?}");
}

#[test]
fn every_state_of_the_snow_line_is_reached() {
    let states = |column: &Column| {
        let line = column.snowline();
        assert_eq!(line.during(Some(0.005)), line);
        for (water, state) in [
            (Some(0.0), SnowState::Dry),
            (Some(0.0049), SnowState::Dry),
            (None, SnowState::Unknown),
            (Some(f64::NAN), SnowState::Unknown),
            (Some(-1.0), SnowState::Unknown),
        ] {
            let hour = line.during(water);
            assert_eq!((hour.state(), hour.height()), (state, None));
        }
        (line.state(), line.height().map(f64::round))
    };
    let of = |start, levels: &[(f64, f64)]| states(&saturated(start, levels));
    assert_eq!(of(4.0, &[(4002.0, -1.0)]), (SnowState::Found, Some(3602.0)));
    assert_eq!(of(0.0, &[(4002.0, -7.0)]), (SnowState::BelowProfile, None));
    assert_eq!(of(9.0, &[(4002.0, 2.0)]), (SnowState::AboveProfile, None));
    // An inversion with cold air at the ground, then several crossings.
    assert_eq!(of(-3.0, &[(3502.0, 4.0)]), (SnowState::Complex, None));
    let layers = [(3402.0, -1.0), (3802.0, 3.0), (4402.0, -4.0)];
    assert_eq!(of(4.0, &layers), (SnowState::Complex, None));
    assert_eq!(of(4.0, &[]), (SnowState::Unknown, None));
    // No humidity, no wet bulb.
    let dry = column(surface(4.0), &[(4002.0, -1.0)]);
    assert_eq!(states(&dry), (SnowState::Unknown, None));
    close(dry.freezing().height().unwrap(), 3802.0, 1e-9);
}

#[test]
fn threshold_itself_belongs_to_the_cold_side() {
    let freezing = |start, top| column(surface(start), &[(4002.0, top)]).freezing().height();
    assert_eq!(freezing(4.0, 0.0), Some(4002.0));
    assert_eq!(freezing(0.0, -5.0), None);
}

#[test]
fn gap_that_may_hide_a_crossing_makes_the_line_unknown() {
    let state = |start, levels: &[(f64, f64)]| saturated(start, levels).snowline().state();
    assert_eq!(state(4.0, &[(4802.0, -5.0)]), SnowState::Found);
    for (start, levels) in [
        (4.0, &[(4803.0, -5.0)][..]),
        (0.0, &[(4803.0, -5.0)]),
        (20.0, &[(4803.0, 5.0)]),
        (4.0, &[(3802.0, -2.0), (5603.0, -9.0)]),
    ] {
        assert_eq!(state(start, levels), SnowState::Unknown, "{levels:?}");
    }
    // What has been seen is not undone by a gap.
    let inverted = [(3402.0, 4.0), (5402.0, -9.0)];
    assert_eq!(state(-3.0, &inverted), SnowState::Complex);
    let gap = column(surface(4.0), &[(4803.0, -5.0)]);
    assert_eq!(gap.freezing().height(), None);
}

#[test]
fn dry_air_lowers_the_snow_line_but_not_the_freezing_level() {
    let humidity = Some(Humidity::Relative(40.0));
    let bottom = Surface {
        humidity,
        ..surface(9.0)
    };
    let top = Level {
        humidity,
        ..level(4002.0, -4.0)
    };
    let column = Column::new(&bottom, &[top]).unwrap();
    let freezing = column.freezing().height().unwrap();
    close(freezing, 3002.0 + 9000.0 / 13.0, 1e-9);
    // Straight between the wet bulb temperatures of the reference.
    let low = reference::wet(9.0, 40.0, 700.0).unwrap();
    let high = reference::wet(-4.0, 40.0, top.pressure.hpa()).unwrap();
    let expected = 3002.0 + 1000.0 * (1.0 - low) / (high - low);
    close(column.snowline().height().unwrap(), expected, 1e-6);
    assert!(expected < freezing - 300.0);
}

fn line_at(height: f64) -> Crossing {
    // One degree per 100 m, the wet bulb is 1 °C exactly there.
    let start = 1.0 + (height - 3002.0) / 100.0;
    let line = saturated(start, &[(4502.0, start - 15.0)]).snowline();
    close(line.height().unwrap(), height, 1e-3);
    line
}

#[test]
fn phase_follows_the_mean_wet_bulb() {
    let line = line_at(3500.0);
    let of = |start, end| phase(Some(1.0), [Some(start), Some(end)], 3500.0, line);
    for (start, end, expected) in [
        (0.5, 0.5, Phase::Snow),
        (0.5, 0.52, Phase::Mixed),
        (1.5, 1.48, Phase::Mixed),
        (1.5, 1.5, Phase::Rain),
        (-1.0, 2.0, Phase::Snow),
        (0.0, 3.0, Phase::Rain),
        (f64::NAN, 0.0, Phase::Unknown),
    ] {
        assert_eq!(of(start, end), expected, "{start} {end}");
    }
    for wet in [[Some(0.0), None], [None, Some(0.0)], [None, None]] {
        assert_eq!(phase(Some(1.0), wet, 3500.0, line), Phase::Unknown);
        // Nothing falls, whatever the temperature is.
        assert_eq!(phase(Some(0.004), wet, 3500.0, line), Phase::Dry);
    }
    let cold = [Some(-5.0); 2];
    assert_eq!(phase(Some(0.005), cold, 3500.0, line), Phase::Snow);
    for water in [None, Some(f64::NAN), Some(-1.0)] {
        assert_eq!(phase(water, cold, 3500.0, line), Phase::Unknown);
    }
}

#[test]
fn phase_that_contradicts_the_snow_line_is_unknown() {
    let (snow, rain) = ([Some(0.0); 2], [Some(3.0); 2]);
    let line = line_at(3500.0);
    let of = |wet, height| phase(Some(1.0), wet, height, line);
    assert_eq!(of(snow, 3101.0), Phase::Snow);
    assert_eq!(of(snow, 3099.0), Phase::Unknown);
    assert_eq!(of(snow, 4500.0), Phase::Snow);
    assert_eq!(of(rain, 3899.0), Phase::Rain);
    assert_eq!(of(rain, 3901.0), Phase::Unknown);
    assert_eq!(of(rain, 2500.0), Phase::Rain);

    let complex = saturated(-3.0, &[(3502.0, 4.0)]).snowline();
    assert_eq!(phase(Some(1.0), rain, 3500.0, complex), Phase::Unknown);
    let absent = saturated(4.0, &[]).snowline();
    assert_eq!(phase(Some(1.0), rain, 3500.0, absent), Phase::Rain);
}

#[test]
fn phase_on_a_slope_changes_at_the_snow_line() {
    let humidity = Some(Humidity::Relative(80.0));
    let bottom = Surface {
        humidity,
        ..surface(7.0)
    };
    let top = Level {
        humidity,
        ..level(4602.0, -5.0)
    };
    let column = Column::new(&bottom, &[top]).unwrap();
    let line = column.snowline().during(Some(1.0));
    let border = line.height().unwrap();
    let at = |ground: f64| {
        let local = column.local(ground, None);
        let t = local.temperature.unwrap().value;
        let humidity = relative_humidity(t, local.vapour.unwrap().value.hpa).unwrap();
        let wet = wet_bulb(t, humidity, local.pressure.unwrap().value);
        phase(Some(1.0), [wet; 2], ground, line)
    };
    // The wet bulb changes by about 0.7 °C per 100 m.
    for (from_line, expected) in [
        (-350.0, Phase::Rain),
        (-150.0, Phase::Rain),
        (0.0, Phase::Mixed),
        (150.0, Phase::Snow),
        (900.0, Phase::Snow),
    ] {
        assert_eq!(at(border + from_line), expected, "{from_line}");
    }
}

// Wind.

#[test]
fn wind_turns_through_north_and_calm_as_a_vector() {
    let at = |below: WindVector, above: WindVector| {
        let bottom = Surface {
            wind: Some(below),
            ..surface(0.0)
        };
        let top = windy(3410.0, above.u(), above.v());
        let column = Column::new(&bottom, &[top]).unwrap();
        column.local(3200.0, None).wind.unwrap().value
    };
    // From 350 and 10 degrees: the middle is the north, not the south.
    let north = at(vector(1.0, -5.0), vector(-1.0, -5.0));
    assert_eq!(north.direction().unwrap().degrees(), 0.0);
    assert_eq!(north.speed().ms(), 5.0);
    // Opposite winds of 6 m/s leave a calm without a direction.
    let calm = at(vector(0.0, 6.0), vector(0.0, -6.0));
    assert_eq!((calm.speed().ms(), calm.direction()), (0.0, None));
    // The gust and the chill know a calm from an absent wind.
    let gust = Gust {
        speed: ms(7.0),
        kind: GustKind::Proxy,
    };
    let moved = gust.moved(ms(6.0), calm.speed()).unwrap();
    assert_eq!(moved.speed.ms(), 1.0);
    assert_eq!(published_gust(calm.speed(), &[moved]), Some(moved));
    assert_eq!(chill(-10.0, calm.speed()), Some(-10.0));
}

#[test]
fn gust_keeps_its_excess_over_the_wind() {
    let gust = Gust {
        speed: ms(12.0),
        kind: GustKind::HourMaximum,
    };
    let moved = gust.moved(ms(5.0), ms(8.0)).unwrap();
    assert_eq!((moved.speed.ms(), moved.kind), (15.0, gust.kind));
    // A gust below the wind of the model has no excess to subtract.
    assert_eq!(gust.moved(ms(14.0), ms(8.0)).unwrap().speed.ms(), 8.0);
}

#[test]
fn maxima_of_different_periods_are_not_mixed() {
    let maximum = |speed| Gust {
        speed: ms(speed),
        kind: GustKind::HourMaximum,
    };
    let proxy = |speed| Gust {
        speed: ms(speed),
        kind: GustKind::Proxy,
    };
    let mix = |wind, gusts: &[Gust]| published_gust(ms(wind), gusts);
    assert_eq!(mix(3.0, &[proxy(30.0), maximum(10.0)]), Some(maximum(10.0)));
    assert_eq!(
        mix(3.0, &[maximum(8.0), proxy(30.0), maximum(10.0)]),
        Some(maximum(9.0))
    );
    assert_eq!(mix(3.0, &[proxy(12.0), proxy(10.0)]), Some(proxy(11.0)));
    assert_eq!(mix(20.0, &[maximum(10.0)]), Some(maximum(20.0)));
    // No gust is invented from the wind.
    assert_eq!(mix(20.0, &[]), None);
}

#[test]
fn chill_agrees_with_the_reference_and_the_canadian_table() {
    // Temperature, km/h and the index of the published table.
    for (temperature, kmh, expected) in [
        (0.0, 5.0, -2.0),
        (-10.0, 5.0, -13.0),
        (-10.0, 20.0, -18.0),
        (-20.0, 20.0, -30.0),
        (-10.0, 40.0, -21.0),
        (-20.0, 40.0, -34.0),
    ] {
        // Conversion must not lead just below the lowest speed.
        let found = chill(temperature, ms(kmh / 3.6 + 1e-9)).unwrap();
        assert_eq!(found.round(), expected, "{temperature} {kmh}");
    }
    for tenth in -400..=20 {
        for speed in [0.0, 1.0, 1.38, 1.39, 5.0, 40.0] {
            let temperature = f64::from(tenth) / 10.0;
            let found = chill(temperature, ms(speed));
            // The reference has nothing for a weak wind and above the frost.
            if let Some(expected) = reference::chill(temperature, speed) {
                assert_eq!(found, Some(expected));
            }
        }
    }
    assert_eq!(chill(f64::NAN, ms(10.0)), None);
}

#[test]
fn air_feels_as_it_is_in_a_calm_and_in_the_warmth() {
    let felt = |temperature, kmh: f64| chill(temperature, ms(kmh / 3.6)).unwrap();
    for temperature in [-40.0, -10.0, 0.0, 4.0, 10.0] {
        assert_eq!(felt(temperature, 0.0), temperature);
        // The two formulas meet: no step on the map where the wind reaches 5 km/h.
        let step = felt(temperature, 4.999) - felt(temperature, 5.001);
        assert!(step.abs() < 0.02, "{temperature}: {step}");
        // Stronger wind is never warmer.
        let all: Vec<f64> = (0..=150).map(|kmh| felt(temperature, kmh.into())).collect();
        assert!(
            all.is_sorted_by(|weak, strong| weak > strong),
            "{temperature}"
        );
    }
    // Half way to 5 km/h: -10 + (-1.59 - 1.345) / 2.
    assert!((felt(-10.0, 2.5) + 11.4675).abs() < 1e-9);
    // Nothing jumps where the frost ends.
    assert!((felt(-0.01, 30.0) - felt(0.01, 30.0)).abs() < 0.05);
    assert_eq!(felt(10.1, 30.0), 10.1);
}
