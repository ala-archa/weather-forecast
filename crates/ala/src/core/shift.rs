//! Ways to carry the temperature of a model from its own ground to the height of a
//! place. They are compared with each other and never repair one another: a way that has
//! no data gives nothing.

use thiserror::Error;

use super::column::{TEMPERATURE_M, gradient_near, interpolated, is_within_reach, nearest};
use super::profile::Profile;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Shift {
    /// As the model gives it, only to compare with.
    Raw,
    /// Colder by 4.5 °C for every km up.
    K45,
    K65,
    K85,
    /// Along the levels of the model together with its thermometer.
    Profile,
    /// From the thermometer with the gradient of the levels above it.
    Free,
}

impl Shift {
    pub const ALL: [Self; 6] = [
        Self::Raw,
        Self::K45,
        Self::K65,
        Self::K85,
        Self::Profile,
        Self::Free,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::K45 => "k45",
            Self::K65 => "k65",
            Self::K85 => "k85",
            Self::Profile => "profile",
            Self::Free => "free",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Unshifted {
    #[error("the model gives no temperature")]
    NoTemperature,
    #[error("the height of the model surface is not known")]
    NoSurfaceHeight,
    #[error("the place is too far above or below what is known")]
    TooFar,
    #[error("there is no profile")]
    NoProfile,
    #[error("no two levels are suitable for a gradient")]
    NoGradient,
}

/// What one model has above one node at one moment.
#[derive(Debug, Clone, Copy)]
pub struct ModelAir<'a> {
    /// Height of its ground in metres above sea level.
    pub ground: Option<f64>,
    /// In °C at 2 m.
    pub temperature: Option<f64>,
    /// Above the same ground. Whoever has built it knows why it is absent.
    pub profile: Option<&'a Profile>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shifted {
    /// In °C.
    pub temperature: f64,
    /// From the ground of the model to that of the place in metres, unknown only for
    /// the temperature that was not carried.
    pub rise: Option<f64>,
    /// °C per km, absent if the value lies between two known ones. A positive one means
    /// an inversion.
    pub gradient: Option<f64>,
    /// Carried along a profile beyond its suitable points.
    pub is_extrapolated: bool,
}

/// Temperature at 2 m above the ground of a place.
pub fn shifted(way: Shift, air: ModelAir<'_>, place: f64) -> Result<Shifted, Unshifted> {
    let finite = |value: &f64| value.is_finite();
    let temperature = air.temperature.filter(finite);
    let temperature = temperature.ok_or(Unshifted::NoTemperature)?;
    let ground = air.ground.filter(finite);
    let known_rise = ground.map(|ground| place - ground);
    let rise = known_rise.ok_or(Unshifted::NoSurfaceHeight);
    let target = place + TEMPERATURE_M;
    let gradient = match way {
        Shift::Raw => {
            return Ok(Shifted {
                temperature,
                rise: known_rise,
                gradient: None,
                is_extrapolated: false,
            });
        }
        Shift::K45 => -4.5,
        Shift::K65 => -6.5,
        Shift::K85 => -8.5,
        Shift::Free => gradient_near(&free_air(air)?, target).ok_or(Unshifted::NoGradient)?,
        Shift::Profile => {
            let rise = rise?;
            let mut points = vec![(target - rise, temperature)];
            points.extend(free_air(air)?);
            return along(&points, target, rise);
        }
    };
    let rise = rise?;
    if !is_within_reach(rise) {
        return Err(Unshifted::TooFar);
    }
    Ok(Shifted {
        temperature: temperature + gradient * rise / 1000.0,
        rise: Some(rise),
        gradient: Some(gradient),
        is_extrapolated: false,
    })
}

fn free_air(air: ModelAir<'_>) -> Result<Vec<(f64, f64)>, Unshifted> {
    let levels = air.profile.ok_or(Unshifted::NoProfile)?.levels();
    let point = |level: &super::ProfileLevel| (level.height, level.temperature);
    Ok(levels.iter().map(point).collect())
}

fn along(points: &[(f64, f64)], target: f64, rise: f64) -> Result<Shifted, Unshifted> {
    if let Some(temperature) = interpolated(points, target) {
        return Ok(Shifted {
            temperature,
            rise: Some(rise),
            gradient: None,
            is_extrapolated: false,
        });
    }
    let (height, known) = nearest(points, target).map_err(|_| Unshifted::TooFar)?;
    let gradient = gradient_near(points, target).ok_or(Unshifted::NoGradient)?;
    Ok(Shifted {
        temperature: known + gradient * (target - height) / 1000.0,
        rise: Some(rise),
        gradient: Some(gradient),
        is_extrapolated: true,
    })
}
