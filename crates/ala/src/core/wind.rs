use crate::domain::{SpeedUnit, WindSpeed};

/// What the gust of a source stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GustKind {
    /// The strongest gust of exactly this hour.
    HourMaximum,
    /// A gust of one moment or the maximum of a longer period.
    Proxy,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gust {
    pub speed: WindSpeed,
    pub kind: GustKind,
}

impl Gust {
    /// Carries the gust to a place with another mean wind.
    /// Only what it adds to the wind near the ground of the model is kept.
    pub fn moved(self, model_wind: WindSpeed, local_wind: WindSpeed) -> Option<Self> {
        let excess = (self.speed.ms() - model_wind.ms()).max(0.0);
        Some(Self {
            speed: speed(local_wind.ms() + excess)?,
            kind: self.kind,
        })
    }
}

/// Joins local gusts of the model families, one of each. Never below the mean wind.
pub fn published_gust(wind: WindSpeed, gusts: &[Gust]) -> Option<Gust> {
    // Maxima of different periods must not be averaged together.
    let has_maximum = gusts.iter().any(|gust| gust.kind == GustKind::HourMaximum);
    let kind = if has_maximum {
        GustKind::HourMaximum
    } else {
        GustKind::Proxy
    };
    let same_kind = gusts.iter().filter(|gust| gust.kind == kind);
    let (sum, count) = same_kind.fold((0.0, 0.0), |(sum, count), gust| {
        (sum + gust.speed.ms(), count + 1.0)
    });
    // Without any gust the division gives no number.
    let mean = speed(sum / count)?;
    Some(Gust {
        speed: if mean > wind { mean } else { wind },
        kind,
    })
}

/// What the air feels like in the wind, in °C. Nothing only for a temperature that is no number.
///
/// Takes the mean wind at 10 m, never a gust. Both formulas are those of Canada, they meet at
/// 5 km/h, and a calm takes nothing away. The weather service of the USA has the first one up
/// to 10 °C. Warmer air feels as warm as it is.
pub fn chill(temperature: f64, wind: WindSpeed) -> Option<f64> {
    let kmh = wind.ms() * 3.6;
    if !temperature.is_finite() {
        return None;
    }
    if temperature > 10.0 {
        return Some(temperature);
    }
    if kmh < 5.0 {
        return Some(temperature + (-1.59 + 0.1345 * temperature) / 5.0 * kmh);
    }
    let power = kmh.powf(0.16);
    Some(13.12 + 0.6215 * temperature - 11.37 * power + 0.3965 * temperature * power)
}

fn speed(ms: f64) -> Option<WindSpeed> {
    WindSpeed::new(ms, SpeedUnit::MetersPerSecond).ok()
}
