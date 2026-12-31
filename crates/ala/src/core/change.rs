//! What a newer forecast changes in the signal of an older one for the same hours, and
//! whether taking a signal back was right. Nothing here raises the signal in force.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use super::limits::is_signal;
use crate::domain::{Interval, Sha256Digest, UtcHour};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    Raised,
    Held,
    Cleared,
    /// There was no signal and there is none.
    Quiet,
    /// One of the two is absent. That is not a cleared signal.
    Unknown,
}

impl Change {
    pub fn of(old: Option<f64>, new: Option<f64>, cut: f64) -> Self {
        let is_signal = |share: Option<f64>| share.and_then(|share| is_signal(share, cut));
        match (is_signal(old), is_signal(new)) {
            (Some(false), Some(true)) => Self::Raised,
            (Some(true), Some(true)) => Self::Held,
            (Some(true), Some(false)) => Self::Cleared,
            (Some(false), Some(false)) => Self::Quiet,
            (None, _) | (_, None) => Self::Unknown,
        }
    }

    /// Whether the signal of one factor is gone while the common one stays and so does
    /// not show it. `self` is the change of the common one between the same forecasts.
    pub fn hides(self, factor: Self) -> Option<bool> {
        match (self, factor) {
            (Self::Held, Self::Cleared) => Some(true),
            (Self::Unknown, Self::Cleared | Self::Unknown) | (Self::Held, Self::Unknown) => None,
            _ => Some(false),
        }
    }
}

/// A signal that was taken back, against what has happened since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withdrawal {
    /// The signal was not taken back.
    No,
    /// It is not known whether it was.
    Unknown,
    /// It was, and the measurements do not tell whether that was right.
    Unproven,
    Right,
    Wrong,
}

impl Withdrawal {
    /// `fact` is about the very same event: that of the factor for a change of a factor.
    pub fn of(change: Change, fact: Option<bool>) -> Self {
        match (change, fact) {
            (Change::Unknown, _) => Self::Unknown,
            (Change::Cleared, None) => Self::Unproven,
            (Change::Cleared, Some(false)) => Self::Right,
            (Change::Cleared, Some(true)) => Self::Wrong,
            (Change::Raised | Change::Held | Change::Quiet, _) => Self::No,
        }
    }
}

/// The first part of a window with a signal. Nothing when a gap before it may have had
/// one, `Some(None)` when no part has any.
pub fn first_signal(parts: &[Option<f64>], cut: f64) -> Option<Option<usize>> {
    for (number, share) in parts.iter().enumerate() {
        if is_signal((*share)?, cut)? {
            return Some(Some(number));
        }
    }
    Some(None)
}

/// What two forecasts must have in common to be compared.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Target {
    /// Set of the comparison, how its inputs count as available, and its trial.
    pub trial: String,
    pub candidate: String,
    pub area: String,
    pub geometry: Sha256Digest,
    pub window: Interval,
    /// The window itself or a part of it.
    pub part: Interval,
    /// With the version of its definition.
    pub event: String,
}

/// An ordered pair of forecasts. A pair of other hours, of another part or limit has
/// another key, so that nothing is written over.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct PairKey {
    pub target: Target,
    pub old: UtcHour,
    pub new: UtcHour,
    /// Version of the way they are compared.
    pub method: String,
    pub cut_percent: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoShare {
    /// The time to fix the forecast is over and there is none.
    Missing,
    /// Only another node, window or method was there.
    Incompatible,
    /// Not a share.
    Damaged,
}

/// A planned forecast of a target, by its cutoff.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Planned {
    /// It may still come, so it is not a loss yet.
    Open,
    Fixed(f64),
    Lost(NoShare),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transition {
    pub change: Change,
    /// Why the old and the new one cannot be compared.
    pub absent: [Option<NoShare>; 2],
}

/// Changes between every two planned forecasts of a target, the earlier one always first.
/// A pair with a lost forecast stays among them. One that is still open waits.
pub fn transitions(
    target: &Target,
    planned: &BTreeMap<UtcHour, Planned>,
    method: &str,
    cut_percent: u8,
) -> BTreeMap<PairKey, Transition> {
    let cut = f64::from(cut_percent) / 100.0;
    let told = |one: &Planned| match *one {
        Planned::Open => None,
        Planned::Fixed(share) if is_signal(share, cut).is_none() => Some(Err(NoShare::Damaged)),
        Planned::Fixed(share) => Some(Ok(share)),
        Planned::Lost(reason) => Some(Err(reason)),
    };
    let closed: Vec<_> = planned
        .iter()
        .filter_map(|(cutoff, one)| Some((*cutoff, told(one)?)))
        .collect();
    let mut found = BTreeMap::new();
    for (place, (new, after)) in closed.iter().enumerate() {
        for (old, before) in closed.iter().take(place) {
            let key = PairKey {
                target: target.clone(),
                old: *old,
                new: *new,
                method: method.to_owned(),
                cut_percent,
            };
            let transition = Transition {
                change: Change::of(before.ok(), after.ok(), cut),
                absent: [before.err(), after.err()],
            };
            found.insert(key, transition);
        }
    }
    found
}
