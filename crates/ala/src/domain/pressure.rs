use std::str::FromStr;

use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Error)]
pub enum PressureError {
    #[error("{0:?} is not a supported pressure unit")]
    UnsupportedUnit(String),
    #[error("{0} is not a physical pressure")]
    NotPhysical(f64),
}

/// Unit of a pressure value as named by the data sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PressureUnit {
    Pa,
    HPa,
    MmHg,
}

impl PressureUnit {
    fn to_hpa(self, value: f64) -> f64 {
        match self {
            Self::Pa => value / 100.0,
            Self::HPa => value,
            Self::MmHg => value * 1.333_223_874_15,
        }
    }
}

impl FromStr for PressureUnit {
    type Err = PressureError;

    fn from_str(unit: &str) -> Result<Self, PressureError> {
        match unit {
            "Pa" => Ok(Self::Pa),
            "hPa" => Ok(Self::HPa),
            "mmHg" => Ok(Self::MmHg),
            _ => Err(PressureError::UnsupportedUnit(unit.to_owned())),
        }
    }
}

/// Positive finite air pressure.
#[derive(Debug, Clone, Copy, PartialEq, PartialOrd)]
pub struct Pressure {
    hpa: f64,
}

impl Pressure {
    pub fn new(value: f64, unit: PressureUnit) -> Result<Self, PressureError> {
        let hpa = unit.to_hpa(value);
        if hpa.is_finite() && hpa > 0.0 {
            Ok(Self { hpa })
        } else {
            Err(PressureError::NotPhysical(value))
        }
    }

    pub fn hpa(self) -> f64 {
        self.hpa
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn station_units_agree_with_the_spec() {
        let read = |value, unit: &str| Pressure::new(value, unit.parse().unwrap()).unwrap();
        assert!((read(66_950.0, "Pa").hpa() - 669.5).abs() < 1e-9);
        assert_eq!(read(669.5, "hPa").hpa(), 669.5);
        assert!((read(502.3, "mmHg").hpa() - 669.678_35).abs() < 0.001);
    }

    #[test]
    fn foreign_units_are_rejected() {
        for unit in ["degC", "K", "m", "m/s", "%", "hpa", "HPA", " Pa", ""] {
            assert_eq!(
                unit.parse::<PressureUnit>(),
                Err(PressureError::UnsupportedUnit(unit.to_owned()))
            );
        }
    }

    #[test]
    fn non_physical_values_are_rejected() {
        for value in [0.0, -0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            for unit in [PressureUnit::Pa, PressureUnit::HPa, PressureUnit::MmHg] {
                assert!(Pressure::new(value, unit).is_err(), "{value} {unit:?}");
            }
        }
        // Finite before the conversion, but not after it.
        assert!(Pressure::new(f64::MAX, PressureUnit::MmHg).is_err());
        assert!(Pressure::new(f64::from_bits(1), PressureUnit::Pa).is_err());
    }
}
