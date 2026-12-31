use std::fmt;
use std::str::FromStr;

use thiserror::Error;

/// Why a possible value is not trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Suspicion {
    /// Two different samples in less than a second.
    Collision,
    /// The temperature changes too much within an hour.
    Jump,
    /// The same within a quarter of an hour, to compare with the old archive.
    SharpJump,
    /// The value does not change for an hour.
    Stuck,
    /// Two results of one measurement differ.
    Disagreement,
}

impl Suspicion {
    const ALL: [Self; 5] = [
        Self::Collision,
        Self::Jump,
        Self::SharpJump,
        Self::Stuck,
        Self::Disagreement,
    ];
}

impl fmt::Display for Suspicion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Collision => "collision",
            Self::Jump => "jump",
            Self::SharpJump => "sharp_jump",
            Self::Stuck => "stuck",
            Self::Disagreement => "disagreement",
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} is not a reason to suspect a value")]
pub struct SuspicionError(String);

impl FromStr for Suspicion {
    type Err = SuspicionError;

    fn from_str(text: &str) -> Result<Self, SuspicionError> {
        Self::ALL
            .into_iter()
            .find(|one| one.to_string() == text)
            .ok_or_else(|| SuspicionError(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reasons_are_read_back() {
        for reason in Suspicion::ALL {
            assert_eq!(reason.to_string().parse(), Ok(reason));
        }
        assert!("Jump".parse::<Suspicion>().is_err());
    }
}
