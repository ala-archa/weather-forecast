use thiserror::Error;

use super::humidity::{Humidity, relative_humidity, saturation, wet_bulb};
use super::snow::Crossing;
use crate::domain::{Flags, Pressure, PressureUnit, WindVector};

/// Heights above the ground at which models give the temperature and the wind.
pub(super) const TEMPERATURE_M: f64 = 2.0;
pub(super) const WIND_M: f64 = 10.0;
/// Farther neighbours say nothing about the air between them.
pub(super) const MAX_GAP_M: f64 = 1800.0;
/// Closer levels do not give a reliable gradient.
const MIN_GRADIENT_M: f64 = 150.0;
/// How far a known value may be carried up or down.
const MAX_REACH_M: f64 = 1200.0;
/// °C per km.
const GRADIENT_LIMITS: (f64, f64) = (-10.0, 5.0);
const DEFAULT_GRADIENT: f64 = -6.5;
/// m/s².
const GRAVITY: f64 = 9.80665;
/// Gas constant of dry air, J/(kg K).
const DRY_AIR: f64 = 287.05;
const ZERO_CELSIUS_K: f64 = 273.15;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum ColumnError {
    #[error("the height of the model surface is not known")]
    NoSurfaceHeight,
    /// The surface alone is still usable.
    #[error("pressure does not fall with height")]
    Disordered,
}

/// Why a column gives no value at some height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Missing {
    /// Also when everything given was unusable.
    #[error("the model does not give it")]
    NotGiven,
    #[error("the nearest known value is too far")]
    TooFar,
    #[error("the temperature needed to carry it is not known")]
    NoTemperature,
    #[error("the pressure needed to carry it is not known")]
    NoPressure,
    #[error("the result is not a physical value")]
    NotPhysical,
}

/// What a model gives near its own ground.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Surface {
    /// Of the ground of the model, not of the real one.
    pub height: f64,
    pub pressure: Option<Pressure>,
    pub temperature: Option<f64>,
    pub humidity: Option<Humidity>,
    pub wind: Option<WindVector>,
}

/// What a model gives at one pressure level.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Level {
    pub height: f64,
    pub pressure: Pressure,
    pub temperature: Option<f64>,
    pub humidity: Option<Humidity>,
    pub wind: Option<WindVector>,
}

/// A value at some height with the remarks about how it was found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Estimate<T> {
    pub value: T,
    pub flags: Flags,
}

impl<T> Estimate<T> {
    pub(super) fn map<U>(self, change: impl FnOnce(T) -> U) -> Estimate<U> {
        Estimate {
            value: change(self.value),
            flags: self.flags,
        }
    }
}

/// Pressure of water vapour in hPa.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Vapour {
    pub hpa: f64,
    /// Carried vapour did not fit into the colder air and was cut.
    pub saturated: bool,
}

/// Air of one node brought to the real ground of a place. Every value stands
/// or is missing by itself, so without humidity there is still a temperature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Local {
    /// At 2 m.
    pub temperature: Result<Estimate<f64>, Missing>,
    /// At 2 m.
    pub vapour: Result<Estimate<Vapour>, Missing>,
    /// At the ground.
    pub pressure: Result<Estimate<Pressure>, Missing>,
    /// At 10 m.
    pub wind: Result<Estimate<WindVector>, Missing>,
}

/// Air above one node of a model at one moment.
#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    ground: f64,
    // Every list goes up strictly and holds only what is known.
    /// Logarithms of hPa.
    pressure: Vec<(f64, f64)>,
    temperature: Vec<(f64, f64)>,
    /// Pressure of the vapour and of the air.
    vapour: Vec<(f64, (f64, Option<Pressure>))>,
    wet_bulb: Vec<(f64, f64)>,
    surface_wind: Option<WindVector>,
    wind: Vec<(f64, WindVector)>,
}

impl Column {
    /// Takes levels from the bottom up. Those under the ground are left out,
    /// and a wrong order of the others is not repaired.
    pub fn new(surface: &Surface, levels: &[Level]) -> Result<Self, ColumnError> {
        let ground = surface.height;
        if !ground.is_finite() {
            return Err(ColumnError::NoSurfaceHeight);
        }
        let mut column = Self {
            ground,
            pressure: Vec::new(),
            temperature: Vec::new(),
            vapour: Vec::new(),
            wet_bulb: Vec::new(),
            surface_wind: surface.wind,
            wind: Vec::new(),
        };
        column.add_air(
            ground + TEMPERATURE_M,
            surface.temperature,
            surface.humidity,
            surface.pressure,
        );
        column
            .wind
            .extend(surface.wind.map(|wind| (ground + WIND_M, wind)));
        // Without its pressure it is not known which levels are under the ground.
        let Some(bottom) = surface.pressure else {
            return Ok(column);
        };
        column.pressure.push((ground, bottom.hpa().ln()));

        let mut below = (ground, bottom);
        for level in levels {
            if !level.height.is_finite() || level.height <= ground || level.pressure >= bottom {
                continue;
            }
            if level.height <= below.0 || level.pressure >= below.1 {
                return Err(ColumnError::Disordered);
            }
            below = (level.height, level.pressure);
            column
                .pressure
                .push((level.height, level.pressure.hpa().ln()));
            if level.height > ground + TEMPERATURE_M {
                column.add_air(
                    level.height,
                    level.temperature,
                    level.humidity,
                    Some(level.pressure),
                );
            }
            if level.height > ground + WIND_M {
                column.wind.extend(level.wind.map(|w| (level.height, w)));
            }
        }
        Ok(column)
    }

    fn add_air(
        &mut self,
        height: f64,
        temperature: Option<f64>,
        humidity: Option<Humidity>,
        pressure: Option<Pressure>,
    ) {
        let temperature = temperature.filter(|t| t.is_finite());
        self.temperature.extend(temperature.map(|t| (height, t)));
        let vapour = humidity.and_then(|humidity| humidity.vapour(temperature, pressure));
        self.vapour
            .extend(vapour.map(|vapour| (height, (vapour, pressure))));
        if let (Some(t), Some(vapour), Some(pressure)) = (temperature, vapour, pressure) {
            let wet = relative_humidity(t, vapour).and_then(|rh| wet_bulb(t, rh, pressure));
            self.wet_bulb.extend(wet.map(|wet| (height, wet)));
        }
    }

    /// Everything above the ground of a place, `ground` is its own height
    /// and not that of the model.
    pub fn local(&self, ground: f64, borrowed_gradient: Option<f64>) -> Local {
        Local {
            temperature: self.temperature(ground + TEMPERATURE_M, borrowed_gradient),
            vapour: self.vapour(ground + TEMPERATURE_M, borrowed_gradient),
            pressure: self.pressure(ground, borrowed_gradient),
            wind: self.wind(ground + WIND_M),
        }
    }

    /// Change of the temperature near a height in °C per km, within the limits
    /// that are allowed for carrying it. `None` without two suitable points.
    pub fn gradient(&self, height: f64) -> Option<f64> {
        gradient_near(&self.temperature, height)
    }

    /// Temperature in °C. The gradient of other sources is used only
    /// when this column has none.
    pub fn temperature(
        &self,
        height: f64,
        borrowed_gradient: Option<f64>,
    ) -> Result<Estimate<f64>, Missing> {
        if let Some(value) = interpolated(&self.temperature, height) {
            return Ok(Estimate {
                value,
                flags: Flags::NONE,
            });
        }
        let (known_at, known) = nearest(&self.temperature, height)?;
        let borrowed_gradient = borrowed_gradient.filter(|gradient| gradient.is_finite());
        let (gradient, flags) = match (self.gradient(height), borrowed_gradient) {
            (Some(own), _) => (own, Flags::EXTRAPOLATED),
            (None, Some(other)) => (other, Flags::EXTRAPOLATED | Flags::BORROWED),
            (None, None) => (DEFAULT_GRADIENT, Flags::EXTRAPOLATED),
        };
        Ok(Estimate {
            value: known + gradient * (height - known_at) / 1000.0,
            flags,
        })
    }

    /// Pressure of the air at a height of ground.
    pub fn pressure(
        &self,
        height: f64,
        borrowed_gradient: Option<f64>,
    ) -> Result<Estimate<Pressure>, Missing> {
        if let Some(logarithm) = interpolated(&self.pressure, height) {
            return Ok(Estimate {
                value: hpa(logarithm.exp())?,
                flags: Flags::NONE,
            });
        }
        let &(ground, logarithm) = self.pressure.first().ok_or(Missing::NotGiven)?;
        let rise = height - ground;
        if !is_within_reach(rise) {
            return Err(Missing::TooFar);
        }
        // Both ends at 2 m, so that the reach of the temperature is the same.
        let air = |ground| {
            let air = self.temperature(ground + TEMPERATURE_M, borrowed_gradient);
            air.map_err(|_| Missing::NoTemperature)
        };
        let (here, there) = (air(ground)?, air(height)?);
        let mean = f64::midpoint(here.value, there.value) + ZERO_CELSIUS_K;
        Ok(Estimate {
            value: hpa((logarithm - GRAVITY * rise / (DRY_AIR * mean)).exp())?,
            flags: here.flags | there.flags | Flags::EXTRAPOLATED,
        })
    }

    pub fn vapour(
        &self,
        height: f64,
        borrowed_gradient: Option<f64>,
    ) -> Result<Estimate<Vapour>, Missing> {
        if let Some((below, above, share)) = around(&self.vapour, height) {
            let hpa = between(below.0, above.0, share);
            return Ok(Estimate {
                value: Vapour {
                    hpa,
                    saturated: false,
                },
                flags: Flags::NONE,
            });
        }
        // The share of vapour in the air stays the same, its pressure does not.
        let (_, (known, known_pressure)) = nearest(&self.vapour, height)?;
        let share = Humidity::specific(known, known_pressure.ok_or(Missing::NoPressure)?);
        let temperature = self
            .temperature(height, borrowed_gradient)
            .map_err(|_| Missing::NoTemperature)?;
        // Air at 2 m has the pressure of the ground, as in the source.
        let pressure = self
            .pressure(height - TEMPERATURE_M, borrowed_gradient)
            .map_err(|_| Missing::NoPressure)?;
        let carried = share
            .vapour(None, Some(pressure.value))
            .ok_or(Missing::NotPhysical)?;
        let limit = saturation(temperature.value);
        Ok(Estimate {
            value: Vapour {
                hpa: carried.min(limit),
                saturated: carried >= limit,
            },
            flags: temperature.flags | pressure.flags | Flags::EXTRAPOLATED,
        })
    }

    /// Wind at a height above sea level. A rough estimate on a slope.
    /// Where there is nothing to interpolate, the wind near the ground stays as it is.
    pub fn wind(&self, height: f64) -> Result<Estimate<WindVector>, Missing> {
        if let Some((below, above, share)) = around(&self.wind, height) {
            let u = between(below.u(), above.u(), share);
            let v = between(below.v(), above.v(), share);
            return Ok(Estimate {
                value: WindVector::new(u, v).map_err(|_| Missing::NotPhysical)?,
                flags: Flags::NONE,
            });
        }
        let value = self.surface_wind.ok_or(Missing::NotGiven)?;
        if !is_within_reach(height - (self.ground + WIND_M)) {
            return Err(Missing::TooFar);
        }
        Ok(Estimate {
            value,
            flags: Flags::EXTRAPOLATED,
        })
    }

    /// Wind high above the ground, only between two heights where it is known.
    pub(super) fn free_wind(&self, height: f64) -> Result<Estimate<WindVector>, Missing> {
        let wind = self.wind(height)?;
        if wind.flags.contains(Flags::EXTRAPOLATED) {
            // It would be the wind near the ground.
            return Err(Missing::TooFar);
        }
        Ok(wind)
    }

    /// Where the air of 0 °C is.
    pub fn freezing(&self) -> Crossing {
        Crossing::find(&self.temperature, 0.0)
    }

    /// Where falling snow melts, regardless of whether anything falls.
    pub fn snowline(&self) -> Crossing {
        Crossing::find(&self.wet_bulb, 1.0)
    }
}

/// Height in metres of a geopotential in m²/s².
pub fn geopotential_height(geopotential: f64) -> f64 {
    geopotential / GRAVITY
}

fn hpa(value: f64) -> Result<Pressure, Missing> {
    Pressure::new(value, PressureUnit::HPa).map_err(|_| Missing::NotPhysical)
}

pub(super) fn is_within_reach(distance: f64) -> bool {
    distance.abs() <= MAX_REACH_M
}

/// Neighbours of a height and how close it is to the upper one, from 0 to 1.
fn around<T: Copy>(points: &[(f64, T)], height: f64) -> Option<(T, T, f64)> {
    let upper = points.partition_point(|point| point.0 < height);
    let &(top, above) = points.get(upper)?;
    if top == height {
        return Some((above, above, 0.0));
    }
    let &(bottom, below) = points.get(upper.checked_sub(1)?)?;
    let gap = top - bottom;
    (gap <= MAX_GAP_M).then(|| (below, above, (height - bottom) / gap))
}

pub(super) fn between(below: f64, above: f64, share: f64) -> f64 {
    below + (above - below) * share
}

pub(super) fn interpolated(points: &[(f64, f64)], height: f64) -> Option<f64> {
    around(points, height).map(|(below, above, share)| between(below, above, share))
}

/// Change per km of what the points hold near a height, limited to what is usual for
/// the temperature. Points go from the bottom up.
pub(super) fn gradient_near(points: &[(f64, f64)], height: f64) -> Option<f64> {
    let pairs = points.iter().enumerate().flat_map(|(number, &low)| {
        let higher = points.iter().skip(number + 1);
        higher.map(move |&high| (low, high))
    });
    let distance =
        |(low, high): ((f64, f64), (f64, f64))| (low.0 - height).abs() + (high.0 - height).abs();
    // The lowest pair comes first and wins among equals.
    let (low, high) = pairs
        .filter(|(low, high)| (MIN_GRADIENT_M..=MAX_GAP_M).contains(&(high.0 - low.0)))
        .min_by(|&one, &other| distance(one).total_cmp(&distance(other)))?;
    let gradient = 1000.0 * (high.1 - low.1) / (high.0 - low.0);
    Some(gradient.clamp(GRADIENT_LIMITS.0, GRADIENT_LIMITS.1))
}

/// The closest point that is not too far, the lower one among equals.
pub(super) fn nearest<T: Copy>(points: &[(f64, T)], height: f64) -> Result<(f64, T), Missing> {
    let distance = |point: &(f64, T)| (point.0 - height).abs();
    let closest = points
        .iter()
        .copied()
        .min_by(|one, other| distance(one).total_cmp(&distance(other)))
        .ok_or(Missing::NotGiven)?;
    if is_within_reach(closest.0 - height) {
        Ok(closest)
    } else {
        Err(Missing::TooFar)
    }
}
