use std::fmt::Debug;

use crate::domain::{Flags, Phase, SnowState};

/// Values that may be stored in a plane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Allowed {
    /// Inclusive bounds of the stored number.
    Range(i16, i16),
    Phase,
    SnowState,
    Flags,
}

/// The smallest number is taken by the missing value.
const ANY: Allowed = Allowed::Range(-i16::MAX, i16::MAX);
const NOT_NEGATIVE: Allowed = Allowed::Range(0, i16::MAX);
const PERCENT: Allowed = Allowed::Range(0, 100);

impl Allowed {
    pub(super) fn contains(self, stored: i16) -> bool {
        match self {
            Self::Range(min, max) => (min..=max).contains(&stored),
            Self::Phase => Phase::try_from(stored).is_ok(),
            Self::SnowState => SnowState::try_from(stored).is_ok(),
            Self::Flags => Flags::try_from(stored).is_ok(),
        }
    }

    /// Codes are never rounded to a neighbour.
    pub(super) fn is_code(self) -> bool {
        !matches!(self, Self::Range(..))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FieldSpec {
    pub id: &'static str,
    pub unit: &'static str,
    /// The stored number is the value multiplied by this.
    pub scale: u16,
    pub allowed: Allowed,
}

impl FieldSpec {
    /// Turns a stored number into the unit of the field.
    pub(super) fn physical(&self, stored: i16) -> f64 {
        // Division gives the number closest to the decimal fraction.
        f64::from(stored) / f64::from(self.scale)
    }
}

const fn spec(id: &'static str, unit: &'static str, scale: u16, allowed: Allowed) -> FieldSpec {
    FieldSpec {
        id,
        unit,
        scale,
        allowed,
    }
}

/// Fields of one object in the order of its planes.
pub trait PlaneField: Copy + Debug + 'static {
    const ALL: &'static [Self];

    /// Number of the plane.
    fn index(self) -> usize;

    fn spec(self) -> FieldSpec;
}

/// Which part of its hour a value describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimeOfValue {
    Start,
    Interval,
}

/// Planes of an hour, the same as in `contracts/fields.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HourField {
    T2,
    U10,
    V10,
    Gust,
    Rh2,
    Ps,
    Precip,
    Phase,
    Snowline,
    Freezing,
    Cloud,
    PWet,
    PGust,
    Chill,
    TP10,
    TP90,
    SnowState,
    Flags,
}

impl HourField {
    /// Finds a field by its name in the contract.
    pub fn named(id: &str) -> Option<Self> {
        Self::ALL
            .iter()
            .copied()
            .find(|field| field.spec().id == id)
    }

    pub fn time(self) -> TimeOfValue {
        match self {
            Self::Gust
            | Self::Precip
            | Self::Phase
            | Self::Snowline
            | Self::PWet
            | Self::PGust
            | Self::SnowState => TimeOfValue::Interval,
            _ => TimeOfValue::Start,
        }
    }
}

impl PlaneField for HourField {
    const ALL: &'static [Self] = &[
        Self::T2,
        Self::U10,
        Self::V10,
        Self::Gust,
        Self::Rh2,
        Self::Ps,
        Self::Precip,
        Self::Phase,
        Self::Snowline,
        Self::Freezing,
        Self::Cloud,
        Self::PWet,
        Self::PGust,
        Self::Chill,
        Self::TP10,
        Self::TP90,
        Self::SnowState,
        Self::Flags,
    ];

    fn index(self) -> usize {
        self as usize
    }

    fn spec(self) -> FieldSpec {
        match self {
            Self::T2 => spec("t2", "degC", 10, ANY),
            Self::U10 => spec("u10", "m/s", 10, ANY),
            Self::V10 => spec("v10", "m/s", 10, ANY),
            Self::Gust => spec("gust", "m/s", 10, NOT_NEGATIVE),
            Self::Rh2 => spec("rh2", "%", 1, PERCENT),
            Self::Ps => spec("ps", "hPa", 10, NOT_NEGATIVE),
            Self::Precip => spec("precip", "mm", 100, NOT_NEGATIVE),
            Self::Phase => spec("phase", "code", 1, Allowed::Phase),
            Self::Snowline => spec("snowline", "m", 1, ANY),
            Self::Freezing => spec("freezing", "m", 1, ANY),
            Self::Cloud => spec("cloud", "%", 1, PERCENT),
            Self::PWet => spec("p_wet", "%", 1, PERCENT),
            Self::PGust => spec("p_gust", "%", 1, PERCENT),
            Self::Chill => spec("chill", "degC", 10, ANY),
            Self::TP10 => spec("t_p10", "degC", 10, ANY),
            Self::TP90 => spec("t_p90", "degC", 10, ANY),
            Self::SnowState => spec("snow_state", "code", 1, Allowed::SnowState),
            Self::Flags => spec("flags", "bits", 1, Allowed::Flags),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StaticField {
    /// Metres above EGM2008.
    Height,
    /// Part of the cell covered by a glacier of the inventory.
    Ice,
}

impl PlaneField for StaticField {
    const ALL: &'static [Self] = &[Self::Height, Self::Ice];

    fn index(self) -> usize {
        self as usize
    }

    fn spec(self) -> FieldSpec {
        match self {
            Self::Height => spec("height", "m", 1, ANY),
            Self::Ice => spec("ice", "%", 1, PERCENT),
        }
    }
}
