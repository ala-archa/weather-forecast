//! Sets of calibrations for the mark of rain, and the choice of one for an outing.
//!
//! A set is a file that never changes, the settings name it. A fit serves only the
//! windows that it was made for, nothing near them stands in for a missing one.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::outing::EnsembleId;
use crate::core::{RainFit, Window};
use crate::domain::{Sha256Digest, UtcHour, UtcInstant};

const HOUR_S: i64 = 3600;
/// Of the sums that the water of a member is made of.
const STEP_H: u32 = 3;

/// How the run of the ensemble is chosen for a cutoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunChoice {
    /// Always that of 00 UTC of the same day.
    Fixed,
    /// The last one that is ready.
    Latest,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaterUnit {
    #[serde(rename = "mm")]
    Millimetre,
}

/// What a fit was made for. All of it has to be the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FitKey {
    pub geometry: Sha256Digest,
    pub node: u32,
    pub run: RunChoice,
    /// From the date of the cutoff to that of the outing.
    pub days: u32,
    pub start_utc_hour: u32,
    pub hours: u32,
    pub step_hours: u32,
    pub unit: WaterUnit,
    /// Definition of the mark that is predicted.
    pub mark: String,
}

impl FitKey {
    pub fn new(id: &EnsembleId, run: RunChoice, days: u32, window: Window, mark: &str) -> Self {
        let hours = |seconds: i64| u32::try_from(seconds / HOUR_S).unwrap_or(u32::MAX);
        let window = window.interval();
        Self {
            geometry: id.geometry,
            node: id.node,
            run,
            days,
            start_utc_hour: hours(window.start().unix().rem_euclid(24 * HOUR_S)),
            hours: hours(window.duration_s()),
            step_hours: STEP_H,
            unit: WaterUnit::Millimetre,
            mark: mark.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    pub key: FitKey,
    pub bias: f64,
    pub slope: f64,
    /// The last target of the period that it was made of.
    pub trained_to: UtcInstant,
    pub ready_at: UtcInstant,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    format: Format,
    id: String,
    fits: Vec<Entry>,
}

#[derive(Serialize, Deserialize)]
enum Format {
    #[serde(rename = "ala-rain-fits-1")]
    V1,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FitSet {
    pub id: String,
    /// Of the file.
    pub sha256: Sha256Digest,
    entries: Vec<Entry>,
}

#[derive(Debug, Error)]
pub enum FitSetError {
    #[error("the calibrations cannot be read: {0}")]
    Unreadable(#[from] serde_json::Error),
    #[error("the set calls itself {0}")]
    OtherName(String),
    #[error("a fit was ready before the end of its own period")]
    ReadyTooEarly,
}

/// Why an outing has no calibration. The chances that need none stay valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum NoFit {
    #[error("no_fit")]
    Absent,
    /// Several fits claim to be the one.
    #[error("incompatible")]
    Ambiguous,
    #[error("not_ready")]
    NotReady,
}

/// The fit with what the result has to keep about it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ChosenFit {
    pub fit: RainFit,
    pub set: Sha256Digest,
    /// Of the fit itself with its key and period.
    pub sha256: Sha256Digest,
    pub trained_to: UtcInstant,
    pub ready_at: UtcInstant,
}

impl FitSet {
    /// Contents of a file that [`Self::parse`] accepts under the same name.
    pub fn write(id: &str, fits: Vec<Entry>) -> Result<Vec<u8>, FitSetError> {
        let contents = Contents {
            format: Format::V1,
            id: id.to_owned(),
            fits,
        };
        let text = serde_json::to_vec_pretty(&contents)?;
        Self::parse(id, &text)?;
        Ok(text)
    }

    /// `id` is the name in the settings.
    pub fn parse(id: &str, contents: &[u8]) -> Result<Self, FitSetError> {
        let Contents {
            format: Format::V1,
            id: own,
            fits,
        } = serde_json::from_slice(contents)?;
        if own != id {
            return Err(FitSetError::OtherName(own));
        }
        if fits.iter().any(|one| one.ready_at <= one.trained_to) {
            return Err(FitSetError::ReadyTooEarly);
        }
        Ok(Self {
            id: own,
            sha256: Sha256Digest::of(contents),
            entries: fits,
        })
    }

    pub fn choose(&self, key: &FitKey, cutoff: UtcHour) -> Result<ChosenFit, NoFit> {
        let mut found = self.entries.iter().filter(|one| one.key == *key);
        let entry = found.next().ok_or(NoFit::Absent)?;
        if found.next().is_some() {
            return Err(NoFit::Ambiguous);
        }
        if entry.ready_at > cutoff.start().into() {
            return Err(NoFit::NotReady);
        }
        let text = serde_json::to_vec(entry).map_err(|_| NoFit::Absent)?;
        Ok(ChosenFit {
            fit: RainFit {
                bias: entry.bias,
                slope: entry.slope,
            },
            set: self.sha256,
            sha256: Sha256Digest::of(&text),
            trained_to: entry.trained_to,
            ready_at: entry.ready_at,
        })
    }
}
