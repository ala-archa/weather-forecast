use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::{Interval, Reading, UtcSecond};

/// One field of a numerical model at one moment or over one period.
///
/// Values keep the unit of the source, they are converted later.
#[derive(Debug, Clone, PartialEq)]
pub struct Message {
    /// Start of the model run.
    pub run: UtcSecond,
    pub timing: Timing,
    /// Short name of the source, for example `2t` or `tp`.
    pub variable: String,
    pub unit: SourceUnit,
    pub level: Level,
    /// Member of an ensemble, zero is the control one.
    pub member: Option<u16>,
    pub nodes: Vec<GridNode>,
}

/// A momentary value has no duration, so it cannot be mistaken for a sum.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Timing {
    Instant(UtcSecond),
    Over(Interval, Statistic),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Statistic {
    Sum,
    Mean,
    Max,
    Min,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Level {
    Surface,
    /// Metres above ground.
    AboveGroundM(u16),
    PressureHpa(u16),
    /// The whole column as one layer.
    Atmosphere,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} is not a supported unit")]
pub struct SourceUnitError(String);

/// Unit in the notation of `ecCodes`, or of the source when that does not know it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceUnit {
    Kelvin,
    Pascal,
    Metre,
    MetrePerSecond,
    KilogramPerKilogram,
    KilogramPerSquareMetre,
    JoulePerKilogram,
    WattPerSquareMetre,
    Percent,
    Celsius,
    Hectopascal,
    /// Depth of water, the same number as `kg m**-2`.
    Millimetre,
    Degree,
    SquareMetrePerSquareSecond,
    /// Depth of water, that of snow as if it had melted.
    MetreOfWater,
    JoulePerSquareMetre,
    /// From 0 to 1.
    Fraction,
}

impl SourceUnit {
    fn code(self) -> &'static str {
        match self {
            Self::Kelvin => "K",
            Self::Pascal => "Pa",
            Self::Metre => "m",
            Self::MetrePerSecond => "m s**-1",
            Self::KilogramPerKilogram => "kg kg**-1",
            Self::KilogramPerSquareMetre => "kg m**-2",
            Self::JoulePerKilogram => "J kg**-1",
            Self::WattPerSquareMetre => "W m**-2",
            Self::Percent => "%",
            Self::Celsius => "degC",
            Self::Hectopascal => "hPa",
            Self::Millimetre => "mm",
            Self::Degree => "degree",
            Self::SquareMetrePerSquareSecond => "m**2 s**-2",
            Self::MetreOfWater => "m of water equivalent",
            Self::JoulePerSquareMetre => "J m**-2",
            Self::Fraction => "(0 - 1)",
        }
    }
}

impl fmt::Display for SourceUnit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl FromStr for SourceUnit {
    type Err = SourceUnitError;

    fn from_str(text: &str) -> Result<Self, SourceUnitError> {
        [
            Self::Kelvin,
            Self::Pascal,
            Self::Metre,
            Self::MetrePerSecond,
            Self::KilogramPerKilogram,
            Self::KilogramPerSquareMetre,
            Self::JoulePerKilogram,
            Self::WattPerSquareMetre,
            Self::Percent,
            Self::Celsius,
            Self::Hectopascal,
            Self::Millimetre,
            Self::Degree,
            Self::SquareMetrePerSquareSecond,
            Self::MetreOfWater,
            Self::JoulePerSquareMetre,
            Self::Fraction,
        ]
        .into_iter()
        .find(|unit| unit.code() == text)
        .ok_or_else(|| SourceUnitError(text.to_owned()))
    }
}

/// Value at a node of the native grid of the model.
#[derive(Debug, Clone, PartialEq)]
pub struct GridNode {
    pub index: u32,
    pub lat: f64,
    pub lon: f64,
    pub value: Reading<f64>,
}
