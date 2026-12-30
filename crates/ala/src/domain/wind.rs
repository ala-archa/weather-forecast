use std::str::FromStr;

use thiserror::Error;

/// Below this speed in m/s the wind has no meaningful direction.
const CALM_BELOW_MS: f64 = 0.5;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum WindError {
    #[error("{0:?} is not a supported wind speed unit")]
    UnsupportedUnit(String),
    #[error("{0} is not a physical wind speed")]
    BadSpeed(f64),
    #[error("{0} is not a direction between 0 and 360 degrees")]
    BadDirection(f64),
    #[error("wind components {u}, {v} are not finite")]
    BadComponents { u: f64, v: f64 },
    #[error("wind of {0} m/s has no direction")]
    MissingDirection(f64),
}

/// Unit of a wind speed as named by the data sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeedUnit {
    MetersPerSecond,
}

impl FromStr for SpeedUnit {
    type Err = WindError;

    fn from_str(unit: &str) -> Result<Self, WindError> {
        match unit {
            "m/s" => Ok(Self::MetersPerSecond),
            _ => Err(WindError::UnsupportedUnit(unit.to_owned())),
        }
    }
}

/// Non-negative finite wind speed.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct WindSpeed {
    ms: f64,
}

impl WindSpeed {
    pub fn new(value: f64, unit: SpeedUnit) -> Result<Self, WindError> {
        let ms = match unit {
            SpeedUnit::MetersPerSecond => value,
        };
        if ms.is_finite() && ms >= 0.0 {
            Ok(Self { ms })
        } else {
            Err(WindError::BadSpeed(value))
        }
    }

    pub fn ms(self) -> f64 {
        self.ms
    }
}

/// Direction the wind blows from, clockwise from true north, in `[0, 360)`.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct WindFrom {
    degrees: f64,
}

impl WindFrom {
    /// Accepts 360 as another name for north.
    pub fn from_degrees(degrees: f64) -> Result<Self, WindError> {
        if (0.0..=360.0).contains(&degrees) {
            Ok(Self::normalized(degrees))
        } else {
            Err(WindError::BadDirection(degrees))
        }
    }

    pub fn degrees(self) -> f64 {
        self.degrees
    }

    fn normalized(degrees: f64) -> Self {
        let wrapped = degrees.rem_euclid(360.0);
        // A tiny negative angle wraps to exactly 360.
        let degrees = if wrapped < 360.0 { wrapped } else { 0.0 };
        Self { degrees }
    }
}

/// Horizontal wind in m/s, `u` towards the east and `v` towards the north.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindVector {
    u: f64,
    v: f64,
}

impl WindVector {
    pub fn new(u: f64, v: f64) -> Result<Self, WindError> {
        if u.hypot(v).is_finite() {
            Ok(Self { u, v })
        } else {
            Err(WindError::BadComponents { u, v })
        }
    }

    /// The direction may be unknown only when the speed is zero.
    pub fn from_polar(speed: WindSpeed, from: Option<WindFrom>) -> Result<Self, WindError> {
        match from {
            Some(from) => {
                let (sin, cos) = from.degrees.to_radians().sin_cos();
                Self::new(-speed.ms * sin, -speed.ms * cos)
            }
            None if speed.ms == 0.0 => Ok(Self { u: 0.0, v: 0.0 }),
            None => Err(WindError::MissingDirection(speed.ms)),
        }
    }

    pub fn u(self) -> f64 {
        self.u
    }

    pub fn v(self) -> f64 {
        self.v
    }

    pub fn speed(self) -> WindSpeed {
        WindSpeed {
            ms: self.u.hypot(self.v),
        }
    }

    /// `None` when the wind is calm.
    pub fn direction(self) -> Option<WindFrom> {
        (self.speed().ms >= CALM_BELOW_MS)
            .then(|| WindFrom::normalized((-self.u).atan2(-self.v).to_degrees()))
    }

    /// Mean by components, `None` for an empty set.
    pub fn mean(winds: &[Self]) -> Option<Self> {
        if winds.is_empty() {
            return None;
        }
        let count = winds.len() as f64;
        let zero = Self { u: 0.0, v: 0.0 };
        Some(winds.iter().fold(zero, |sum, wind| Self {
            u: sum.u + wind.u / count,
            v: sum.v + wind.v / count,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speed(ms: f64) -> WindSpeed {
        WindSpeed::new(ms, SpeedUnit::MetersPerSecond).unwrap()
    }

    fn polar(ms: f64, degrees: f64) -> WindVector {
        WindVector::from_polar(speed(ms), Some(WindFrom::from_degrees(degrees).unwrap())).unwrap()
    }

    #[test]
    fn cardinal_directions() {
        for (u, v, degrees) in [
            (0.0, -5.0, 0.0),
            (-5.0, 0.0, 90.0),
            (0.0, 5.0, 180.0),
            (5.0, 0.0, 270.0),
        ] {
            let wind = WindVector::new(u, v).unwrap();
            assert_eq!(wind.direction().unwrap().degrees(), degrees);
            let back = polar(5.0, degrees);
            assert!((back.u() - u).abs() < 1e-12 && (back.v() - v).abs() < 1e-12);
        }
    }

    #[test]
    fn mean_around_north_is_north() {
        let mean = WindVector::mean(&[polar(5.0, 359.0), polar(5.0, 1.0)]).unwrap();
        let degrees = mean.direction().unwrap().degrees();
        assert!(degrees.min(360.0 - degrees) < 1e-9, "{degrees}");
        assert!((mean.speed().ms() - 5.0).abs() < 0.001);
        assert_eq!(WindVector::mean(&[]), None);
    }

    #[test]
    fn polar_round_trip() {
        for degrees in 0..360 {
            let degrees = f64::from(degrees);
            let wind = polar(7.5, degrees);
            let back = wind.direction().unwrap().degrees();
            let error = (back - degrees).abs();
            assert!(error.min(360.0 - error) < 1e-9, "{degrees} became {back}");
            assert!((wind.speed().ms() - 7.5).abs() < 1e-12);
        }
    }

    #[test]
    fn calm_has_no_direction() {
        assert_eq!(WindVector::new(0.0, 0.0).unwrap().direction(), None);
        assert_eq!(WindVector::new(0.0, 0.499).unwrap().direction(), None);
        assert!(WindVector::new(0.0, 0.5).unwrap().direction().is_some());
        let calm = WindVector::from_polar(speed(0.0), None).unwrap();
        assert_eq!(calm.speed().ms(), 0.0);
        assert_eq!(
            WindVector::from_polar(speed(0.1), None),
            Err(WindError::MissingDirection(0.1))
        );
    }

    #[test]
    fn north_has_one_representation() {
        for degrees in [0.0, -0.0, 360.0] {
            assert_eq!(WindFrom::from_degrees(degrees).unwrap().degrees(), 0.0);
        }
        // A wind just west of north must not become 360.
        let wind = WindVector::new(1e-17, -5.0).unwrap();
        assert_eq!(wind.direction().unwrap().degrees(), 0.0);
    }

    #[test]
    fn invalid_values_are_rejected() {
        for unit in ["km/h", "kn", "hPa", "M/S", ""] {
            assert_eq!(
                unit.parse::<SpeedUnit>(),
                Err(WindError::UnsupportedUnit(unit.to_owned()))
            );
        }
        for value in [-0.1, f64::NAN, f64::INFINITY] {
            assert!(WindSpeed::new(value, "m/s".parse().unwrap()).is_err());
        }
        for value in [-1.0, 360.1, f64::NAN, f64::INFINITY] {
            assert!(WindFrom::from_degrees(value).is_err());
        }
        for (u, v) in [(f64::NAN, 1.0), (1.0, f64::INFINITY), (f64::MAX, f64::MAX)] {
            assert!(WindVector::new(u, v).is_err());
        }
    }
}
