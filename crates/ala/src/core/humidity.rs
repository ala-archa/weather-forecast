use crate::domain::Pressure;

/// Pressure in hPa of vapour that is saturated over liquid water, also in frost.
pub fn saturation(temperature: f64) -> f64 {
    6.108 * (17.27 * temperature / (237.3 + temperature)).exp()
}

/// Humidity in the form in which a source gives it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Humidity {
    /// In °C.
    DewPoint(f64),
    /// In percent over liquid water. Humidity over ice must be converted before.
    Relative(f64),
    /// In kg of vapour per kg of moist air.
    Specific(f64),
    /// In hPa of vapour, what is left after the interpolation in time.
    Vapour(f64),
}

impl Humidity {
    /// Pressure of the vapour in hPa, absent when it cannot be computed.
    pub fn vapour(self, temperature: Option<f64>, pressure: Option<Pressure>) -> Option<f64> {
        let vapour = match self {
            Self::DewPoint(dew_point) => saturation(dew_point),
            Self::Relative(percent) if (0.0..=100.0).contains(&percent) => {
                percent * saturation(temperature?) / 100.0
            }
            Self::Specific(q) if (0.0..=1.0).contains(&q) => {
                pressure?.hpa() * q / (0.622 + 0.378 * q)
            }
            Self::Vapour(hpa) if hpa >= 0.0 => hpa,
            Self::Relative(_) | Self::Specific(_) | Self::Vapour(_) => return None,
        };
        vapour.is_finite().then_some(vapour)
    }

    /// The inverse of [`Self::vapour`] for the specific humidity.
    pub(super) fn specific(vapour: f64, pressure: Pressure) -> Self {
        Self::Specific(0.622 * vapour / (pressure.hpa() - 0.378 * vapour))
    }
}

/// Percent over liquid water. Vapour above saturation counts as 100.
pub fn relative_humidity(temperature: f64, vapour: f64) -> Option<f64> {
    let percent = 100.0 * vapour / saturation(temperature);
    (percent.is_finite() && percent >= 0.0).then(|| percent.min(100.0))
}

/// Temperature of a wet thermometer, absent outside the range of the formula.
pub fn wet_bulb(temperature: f64, humidity_percent: f64, pressure: Pressure) -> Option<f64> {
    let pressure = pressure.hpa();
    if !(-50.0..=45.0).contains(&temperature)
        || !(1.0..=100.0).contains(&humidity_percent)
        || !(300.0..=1050.0).contains(&pressure)
    {
        return None;
    }
    let vapour = saturation(temperature) * humidity_percent / 100.0;
    // Within the range above the root always lies between these two.
    let (mut low, mut high) = (-80.0, temperature);
    for _ in 0..40 {
        let middle = f64::midpoint(low, high);
        if saturation(middle) - 0.000_662 * pressure * (temperature - middle) > vapour {
            high = middle;
        } else {
            low = middle;
        }
    }
    Some(f64::midpoint(low, high))
}
