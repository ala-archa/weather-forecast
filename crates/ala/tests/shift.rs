//! Ways to carry the temperature of a model: T08 and T09 of the temperature addendum.

#![allow(clippy::unwrap_used)]

use ala::core::{ModelAir, Profile, Shift, Shifted, Unshifted, Unusable, shifted};
use ala::domain::{Pressure, PressureUnit};

fn hpa(value: f64) -> Pressure {
    Pressure::new(value, PressureUnit::HPa).unwrap()
}

/// Levels as pairs of a height and a temperature, from the bottom up.
fn profile(ground: f64, levels: &[(f64, f64)]) -> Profile {
    let pressures = (0..).map(|number| hpa(690.0 - 10.0 * f64::from(number)));
    let levels = pressures.zip(levels.iter().map(|&level| Ok(level)));
    Profile::new(ground, hpa(700.0), levels).unwrap()
}

fn air(ground: f64, temperature: f64, profile: Option<&Profile>) -> ModelAir<'_> {
    ModelAir {
        ground: Some(ground),
        temperature: Some(temperature),
        profile,
    }
}

fn is_near(found: f64, expected: f64) -> bool {
    (found - expected).abs() < 1e-9
}

/// Temperature of the ground at 3000 m and levels above it, brought to 3370 m.
fn carried(way: Shift, levels: &[(f64, f64)]) -> Result<Shifted, Unshifted> {
    let profile = profile(3000.0, levels);
    shifted(way, air(3000.0, 0.0, Some(&profile)), 3370.0)
}

#[test]
fn t08_constant_gradients_go_up_and_down() {
    for (way, up, down) in [
        (Shift::Raw, -5.0, -5.0),
        (Shift::K45, -6.665, -3.884),
        (Shift::K65, -7.405, -3.388),
        (Shift::K85, -8.145, -2.892),
    ] {
        for (ground, expected, rise) in [(3000.0, up, 370.0), (3618.0, down, -248.0)] {
            let found = shifted(way, air(ground, -5.0, None), 3370.0).unwrap();
            assert!(is_near(found.temperature, expected), "{way:?} {found:?}");
            assert_eq!(found.rise, Some(rise));
        }
    }
}

#[test]
fn t08_nothing_is_carried_farther_than_1200_m() {
    let levels = [(3500.0, 0.0), (4000.0, -3.0)];
    for (ground, place) in [(3000.0, 4200.0), (3000.0, 1800.0)] {
        let profile = profile(ground, &levels);
        let air = air(ground, -5.0, Some(&profile));
        for way in [Shift::K45, Shift::K65, Shift::K85, Shift::Free] {
            assert!(shifted(way, air, place).is_ok(), "{way:?}");
            let farther = place + if place > ground { 1.0 } else { -1.0 };
            assert_eq!(shifted(way, air, farther), Err(Unshifted::TooFar));
        }
    }
    // The profile reaches as far from its last level, not from the ground.
    let profile = profile(3000.0, &levels);
    let air = air(3000.0, -5.0, Some(&profile));
    assert!(shifted(Shift::Profile, air, 5198.0).is_ok());
    let farther = shifted(Shift::Profile, air, 5199.0);
    assert_eq!(farther, Err(Unshifted::TooFar));
}

#[test]
fn t08_every_absence_has_its_reason() {
    let unknown = ModelAir {
        ground: None,
        temperature: Some(-5.0),
        profile: None,
    };
    let raw = shifted(Shift::Raw, unknown, 3370.0).unwrap();
    assert_eq!((raw.temperature, raw.rise), (-5.0, None));
    let found = shifted(Shift::K65, unknown, 3370.0);
    assert_eq!(found, Err(Unshifted::NoSurfaceHeight));
    let surface = air(3000.0, -5.0, None);
    for way in [Shift::Profile, Shift::Free] {
        assert_eq!(shifted(way, surface, 3370.0), Err(Unshifted::NoProfile));
    }
    for way in Shift::ALL {
        let found = shifted(way, air(3000.0, f64::NAN, None), 3370.0);
        assert_eq!(found, Err(Unshifted::NoTemperature));
    }
}

#[test]
fn t08_level_that_is_absent_is_not_replaced() {
    let absent = Err(Unusable::Absent("t".to_owned()));
    let levels = [
        (hpa(650.0), Ok((3600.0, -4.0))),
        (hpa(600.0), absent),
        (hpa(550.0), Ok((5400.0, -16.0))),
    ];
    let profile = Profile::new(3000.0, hpa(700.0), levels).unwrap();
    assert_eq!(profile.excluded().len(), 1);
    // The other two are exactly as far from each other as is still allowed.
    let found = shifted(Shift::Free, air(3000.0, 0.0, Some(&profile)), 3370.0).unwrap();
    assert!(is_near(found.gradient.unwrap(), -12.0 / 1.8));
}

#[test]
fn t09_profile_follows_an_inversion_and_free_limits_it() {
    let levels = [(3302.0, 3.0), (3602.0, 6.0)];
    let found = carried(Shift::Profile, &levels).unwrap();
    assert!(is_near(found.temperature, 3.7), "{found:?}");
    assert_eq!((found.gradient, found.is_extrapolated), (None, false));
    let found = carried(Shift::Free, &levels).unwrap();
    assert!(is_near(found.temperature, 1.85), "{found:?}");
    assert_eq!(found.gradient, Some(5.0));
    let alone = carried(Shift::Free, &levels[..1]);
    assert_eq!(alone, Err(Unshifted::NoGradient));
}

#[test]
fn t09_only_pairs_from_150_to_1800_m_give_a_gradient() {
    for (gap, is_suitable) in [
        (149.0, false),
        (150.0, true),
        (1800.0, true),
        (1801.0, false),
    ] {
        let found = carried(Shift::Free, &[(3302.0, 3.0), (3302.0 + gap, 2.9)]);
        assert_eq!(found.is_ok(), is_suitable, "{gap}: {found:?}");
    }
}

#[test]
fn the_nearest_pair_is_measured_from_the_thermometer() {
    // Both pairs of neighbours are 600 m wide, the lower one is closer to 3372 m.
    let levels = [(3400.0, 0.0), (4000.0, -3.0), (4600.0, -9.0)];
    let found = carried(Shift::Free, &levels).unwrap();
    assert_eq!(found.gradient, Some(-5.0));
    // The upper pair is the nearest one only at the height of the place itself.
    let levels = [(3100.0, 0.0), (3300.0, -1.0), (3500.0, -2.6)];
    let found = carried(Shift::Free, &levels).unwrap();
    assert!(is_near(found.gradient.unwrap(), -8.0), "{found:?}");
    // Sums of the distances are equal, then the lower pair wins.
    let levels = [(3172.0, 0.0), (3372.0, -1.0), (3572.0, -3.0)];
    let found = carried(Shift::Free, &levels).unwrap();
    assert_eq!(found.gradient, Some(-5.0));
}

#[test]
fn profile_goes_beyond_its_points_and_says_so() {
    // Down from a model whose ground is higher than the place.
    let profile = profile(3600.0, &[(3902.0, -3.0), (4202.0, -6.0)]);
    let found = shifted(Shift::Profile, air(3600.0, 0.0, Some(&profile)), 3370.0).unwrap();
    assert!(is_near(found.temperature, 2.3), "{found:?}");
    assert_eq!((found.gradient, found.is_extrapolated), (Some(-10.0), true));
    // Between two points that are too far from each other, from the nearer one.
    let levels = [(4803.0, -20.0), (5003.0, -21.0)];
    let found = carried(Shift::Profile, &levels).unwrap();
    assert!(is_near(found.temperature, -1.85), "{found:?}");
    assert!(found.is_extrapolated);
    // A level at the very height needs no neighbour.
    let found = carried(Shift::Profile, &[(3372.0, -2.5)]).unwrap();
    assert_eq!((found.temperature, found.is_extrapolated), (-2.5, false));
}
