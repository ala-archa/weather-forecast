use serde::{Deserialize, Serialize};

use super::{MIN_HOURS, Manifest};
use crate::domain::{Seq, StreamId, UtcInstant, UtcSecond};

const NANOS_PER_SECOND: i128 = 1_000_000_000;
const NANOS_PER_HOUR: i128 = 3600 * NANOS_PER_SECOND;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReleaseState {
    Empty,
    Fresh,
    Aging,
    Stale,
    Expired,
    ClockUnknown,
}

/// Hours of a release that may be shown, counted from its anchor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub first: u32,
    pub count: u32,
}

impl Window {
    /// Whether all the requested hours may be shown, at least one is required.
    pub fn contains(self, first: u32, count: u32) -> bool {
        let end = |first: u32, count: u32| u64::from(first) + u64::from(count);
        count > 0 && first >= self.first && end(first, count) <= end(self.first, self.count)
    }
}

/// Ages at which a release changes its state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Freshness {
    pub aging_after_h: u32,
    pub stale_after_h: u32,
    pub clock_error_s: u32,
}

/// What the clock of this node shows and whether it can be trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Moment {
    Trusted(UtcInstant),
    Untrusted(UtcInstant),
}

impl Freshness {
    /// Judges a release at the given moment. The boundary of two states belongs to
    /// the older one.
    pub fn judge(&self, release: Option<&Manifest>, moment: Moment) -> (ReleaseState, Window) {
        let nothing = Window { first: 0, count: 0 };
        let Moment::Trusted(now) = moment else {
            return (ReleaseState::ClockUnknown, nothing);
        };
        let Some(manifest) = release else {
            return (ReleaseState::Empty, nothing);
        };
        let release = manifest.release();
        // It was accepted at a later time than this, so the clock is wrong. A clock
        // without a battery may start in the past, and no jump is seen then.
        let ahead = release.generated.nanos_since(now);
        if ahead > i128::from(self.clock_error_s) * NANOS_PER_SECOND {
            return (ReleaseState::ClockUnknown, nothing);
        }

        let hours = u32::try_from(manifest.hours()).unwrap_or(u32::MAX);
        let passed = now.nanos_since(release.anchor.start().into()) / NANOS_PER_HOUR;
        let age = u32::try_from(passed.max(0)).unwrap_or(u32::MAX);
        let first = age.min(hours);
        let window = Window {
            first,
            count: (hours - first).min(MIN_HOURS),
        };
        let state = if age >= hours {
            ReleaseState::Expired
        } else if age >= self.stale_after_h {
            ReleaseState::Stale
        } else if age >= self.aging_after_h {
            ReleaseState::Aging
        } else {
            ReleaseState::Fresh
        };
        (state, window)
    }
}

/// Answer of the public status request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PublicStatus {
    pub stream: StreamId,
    pub state: ReleaseState,
    pub seq: Option<Seq>,
    pub first_offset: u32,
    pub usable_hours: u32,
    /// Time of the node, wrong when the state is `clock_unknown`.
    pub now: UtcSecond,
}

impl PublicStatus {
    pub fn new(
        stream: StreamId,
        release: Option<&Manifest>,
        moment: Moment,
        freshness: &Freshness,
    ) -> Self {
        let (state, window) = freshness.judge(release, moment);
        let (Moment::Trusted(now) | Moment::Untrusted(now)) = moment;
        Self {
            stream,
            state,
            seq: release.map(|manifest| manifest.release().seq),
            first_offset: window.first,
            usable_hours: window.count,
            now: now.second(),
        }
    }
}

/// Answer of the private status request, numbers are 0 when there is no release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncStatus {
    pub stream: StreamId,
    /// The largest number ever accepted.
    pub high_water: u64,
    pub active: u64,
    pub pending: u64,
    pub free_bytes: u64,
    /// Releases can be published only while it is true.
    pub clock_ok: bool,
}
