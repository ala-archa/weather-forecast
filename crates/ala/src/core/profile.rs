use thiserror::Error;

use super::column::TEMPERATURE_M;
use crate::domain::Pressure;

/// Why a level takes no part in the profile.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Unusable {
    #[error("it is under the ground of the model or at it")]
    Underground,
    #[error("{0} is absent")]
    Absent(String),
    #[error("{variable} is rejected: {reason}")]
    Rejected { variable: String, reason: String },
    #[error("a value is not finite")]
    NotFinite,
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum ProfileError {
    #[error("the height of the model surface is not known")]
    NoSurfaceHeight,
    #[error("pressure at the ground: {0}")]
    NoSurfacePressure(Unusable),
    #[error("{0} hPa does not lie above the level before it")]
    Disordered(f64),
}

/// Air at one level of pressure, the height in metres and the temperature in °C.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProfileLevel {
    pub pressure: Pressure,
    pub height: f64,
    pub temperature: f64,
}

/// Free air of one model above one node, for the comparison of the ways to move the
/// temperature to another height.
///
/// It is stricter than [`super::Column`]: nothing is borrowed and every level that was
/// left out has its reason.
#[derive(Debug, Clone, PartialEq)]
pub struct Profile {
    levels: Vec<ProfileLevel>,
    excluded: Vec<(Pressure, Unusable)>,
}

impl Profile {
    /// Takes the ground of the model with its pressure and the height and the
    /// temperature of every level from the bottom up. A wrong order is not repaired.
    pub fn new(
        ground: f64,
        bottom: Pressure,
        levels: impl IntoIterator<Item = (Pressure, Result<(f64, f64), Unusable>)>,
    ) -> Result<Self, ProfileError> {
        if !ground.is_finite() {
            return Err(ProfileError::NoSurfaceHeight);
        }
        let mut profile = Self {
            levels: Vec::new(),
            excluded: Vec::new(),
        };
        for (pressure, values) in levels {
            let usable = values.and_then(|(height, temperature)| {
                if !height.is_finite() || !temperature.is_finite() {
                    Err(Unusable::NotFinite)
                } else if height <= ground + TEMPERATURE_M {
                    Err(Unusable::Underground)
                } else {
                    Ok(ProfileLevel {
                        pressure,
                        height,
                        temperature,
                    })
                }
            });
            match usable {
                _ if pressure >= bottom => {
                    profile.excluded.push((pressure, Unusable::Underground));
                }
                Err(reason) => profile.excluded.push((pressure, reason)),
                Ok(level) => {
                    if profile.levels.last().is_some_and(|below| {
                        level.height <= below.height || level.pressure >= below.pressure
                    }) {
                        return Err(ProfileError::Disordered(pressure.hpa()));
                    }
                    profile.levels.push(level);
                }
            }
        }
        Ok(profile)
    }

    /// Usable levels from the bottom up, all of them above the thermometer of the model.
    pub fn levels(&self) -> &[ProfileLevel] {
        &self.levels
    }

    pub fn excluded(&self) -> &[(Pressure, Unusable)] {
        &self.excluded
    }
}
