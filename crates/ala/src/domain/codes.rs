use std::ops::{BitOr, BitOrAssign};

use thiserror::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("{0} is not a known code")]
pub struct CodeError(i16);

/// What falls during an hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i16)]
pub enum Phase {
    Dry = 0,
    Rain = 1,
    Mixed = 2,
    Snow = 3,
    Unknown = 4,
}

impl Phase {
    pub const ALL: [Self; 5] = [
        Self::Dry,
        Self::Rain,
        Self::Mixed,
        Self::Snow,
        Self::Unknown,
    ];

    pub fn code(self) -> i16 {
        self as i16
    }
}

impl TryFrom<i16> for Phase {
    type Error = CodeError;

    fn try_from(code: i16) -> Result<Self, CodeError> {
        Self::ALL
            .into_iter()
            .find(|phase| phase.code() == code)
            .ok_or(CodeError(code))
    }
}

/// What is known about the lowest height with snowfall.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(i16)]
pub enum SnowState {
    Unknown = 0,
    /// The only state that comes with a height.
    Found = 1,
    BelowProfile = 2,
    AboveProfile = 3,
    /// Several transitions, no single height exists.
    Complex = 4,
    Dry = 5,
}

impl SnowState {
    pub const ALL: [Self; 6] = [
        Self::Unknown,
        Self::Found,
        Self::BelowProfile,
        Self::AboveProfile,
        Self::Complex,
        Self::Dry,
    ];

    pub fn code(self) -> i16 {
        self as i16
    }
}

impl TryFrom<i16> for SnowState {
    type Error = CodeError;

    fn try_from(code: i16) -> Result<Self, CodeError> {
        Self::ALL
            .into_iter()
            .find(|state| state.code() == code)
            .ok_or(CodeError(code))
    }
}

/// Remarks about the values of one cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Flags(i16);

impl Flags {
    pub const NONE: Self = Self(0);
    pub const DEGRADED: Self = Self(1);
    pub const EXTRAPOLATED: Self = Self(2);
    pub const BORROWED: Self = Self(4);
    pub const DISAGGREGATED: Self = Self(8);
    pub const PROXY: Self = Self(16);
    pub const UNCALIBRATED: Self = Self(32);
    pub const SYNTHETIC: Self = Self(64);
    pub const MISSING_INPUT: Self = Self(128);
    pub const PHASE_UNCERTAIN: Self = Self(256);
    pub const FALLBACK_DEM: Self = Self(512);
    /// The wind does not know the shape of the ground, or not fully, though it is used in
    /// other cells or hours of the release.
    pub const WITHOUT_RELIEF: Self = Self(1024);
    const KNOWN: i16 = 2047;

    pub fn code(self) -> i16 {
        self.0
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Flags {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitOrAssign for Flags {
    fn bitor_assign(&mut self, other: Self) {
        *self = *self | other;
    }
}

impl TryFrom<i16> for Flags {
    type Error = CodeError;

    fn try_from(code: i16) -> Result<Self, CodeError> {
        if (0..=Self::KNOWN).contains(&code) {
            Ok(Self(code))
        } else {
            Err(CodeError(code))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_codes_are_refused() {
        for (code, phase, state) in [
            (0, Some(Phase::Dry), Some(SnowState::Unknown)),
            (1, Some(Phase::Rain), Some(SnowState::Found)),
            (2, Some(Phase::Mixed), Some(SnowState::BelowProfile)),
            (3, Some(Phase::Snow), Some(SnowState::AboveProfile)),
            (4, Some(Phase::Unknown), Some(SnowState::Complex)),
            (5, None, Some(SnowState::Dry)),
            (6, None, None),
            (-1, None, None),
            (i16::MIN, None, None),
        ] {
            assert_eq!(Phase::try_from(code).ok(), phase);
            assert_eq!(SnowState::try_from(code).ok(), state);
        }
    }

    #[test]
    fn flags_are_combined_and_unknown_bits_refused() {
        let all = [
            Flags::DEGRADED,
            Flags::EXTRAPOLATED,
            Flags::BORROWED,
            Flags::DISAGGREGATED,
            Flags::PROXY,
            Flags::UNCALIBRATED,
            Flags::SYNTHETIC,
            Flags::MISSING_INPUT,
            Flags::PHASE_UNCERTAIN,
            Flags::FALLBACK_DEM,
            Flags::WITHOUT_RELIEF,
        ];
        let mut union = Flags::NONE;
        for (bit, flag) in all.into_iter().enumerate() {
            assert_eq!(flag.code(), 1 << bit);
            assert!(!union.contains(flag));
            union |= flag;
            assert!(union.contains(flag));
        }
        assert_eq!(Flags::try_from(union.code()), Ok(union));
        for code in [-1, 2048, i16::MAX, i16::MIN] {
            assert_eq!(Flags::try_from(code), Err(CodeError(code)));
        }
    }
}
