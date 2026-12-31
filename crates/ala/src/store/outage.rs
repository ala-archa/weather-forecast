//! What the hut could show after a loss of the connection, out of the events and the
//! manifests. Nothing is delivered or published here.

use thiserror::Error;

use super::events::{Event, Registered};
use crate::domain::{Interval, Seq, Sha256Digest, StreamId, UtcInstant, UtcSecond};
use crate::wire::{Freshness, Manifest, Moment, ReleaseState, Window};

/// The hut whose events are read.
#[derive(Debug, Clone, Copy)]
pub struct Hut<'a> {
    pub stream: &'a StreamId,
    pub recipient: &'a str,
    pub freshness: Freshness,
}

/// A release on the node with its age and the hours that may still be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shown {
    pub seq: Option<Seq>,
    pub state: ReleaseState,
    hours: Option<(UtcSecond, UtcSecond)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum OutageError {
    #[error("release {0} was confirmed, but nothing tells of its making")]
    NeverReleased(Seq),
    #[error("no manifest of release {0}")]
    NoManifest(Seq),
    #[error("the manifest of release {0} is another one")]
    OtherManifest(Seq),
    #[error("release {0} has hours beyond the calendar")]
    Calendar(Seq),
}

impl Hut<'_> {
    /// The release with the greatest number among those that the node had confirmed by
    /// `now`. Confirmations during the `outage` are taken as never made, and such a
    /// release does not come later by itself: only the next confirmed one ends the gap.
    /// So a hut that has power may have been better off than this, but not worse.
    pub fn shown(
        &self,
        events: &[Registered],
        manifests: &[Manifest],
        outage: Option<Interval>,
        (now, is_clock_ok): (UtcInstant, bool),
    ) -> Result<Shown, OutageError> {
        let is_lost = |time: UtcInstant| {
            outage.is_some_and(|one| {
                (UtcInstant::from(one.start())..UtcInstant::from(one.end())).contains(&time)
            })
        };
        let confirmed = events.iter().filter_map(|one| match &one.event {
            Event::Confirmed {
                stream,
                seq,
                recipient,
            } if stream == self.stream && recipient == self.recipient => {
                (one.happened_at <= now && !is_lost(one.happened_at)).then_some(*seq)
            }
            _ => None,
        });
        let active = confirmed.max();
        let manifest = active
            .map(|seq| self.manifest(events, manifests, seq))
            .transpose()?;
        let moment = if is_clock_ok {
            Moment::Trusted(now)
        } else {
            Moment::Untrusted(now)
        };
        let (state, window) = self.freshness.judge(manifest, moment);
        let hours = match manifest {
            Some(manifest) if window.count > 0 => {
                Some(hours(manifest, window).ok_or(OutageError::Calendar(manifest.release().seq))?)
            }
            _ => None,
        };
        Ok(Shown {
            seq: active,
            state,
            hours,
        })
    }

    /// The manifest that the server had made, checked by its hash.
    fn manifest<'a>(
        &self,
        events: &[Registered],
        manifests: &'a [Manifest],
        wanted: Seq,
    ) -> Result<&'a Manifest, OutageError> {
        let made: Option<Sha256Digest> = events.iter().find_map(|one| match &one.event {
            Event::Released {
                stream,
                seq,
                manifest,
                ..
            } if stream == self.stream && *seq == wanted => Some(*manifest),
            _ => None,
        });
        let made = made.ok_or(OutageError::NeverReleased(wanted))?;
        let is_ours =
            |one: &&Manifest| one.release().seq == wanted && one.release().stream == *self.stream;
        let manifest = manifests
            .iter()
            .find(is_ours)
            .ok_or(OutageError::NoManifest(wanted))?;
        if manifest.sha256() != made {
            return Err(OutageError::OtherManifest(wanted));
        }
        Ok(manifest)
    }
}

fn hours(manifest: &Manifest, window: Window) -> Option<(UtcSecond, UtcSecond)> {
    let anchor = manifest.release().anchor.start();
    let at = |hours: u32| anchor.checked_add(i64::from(hours) * 3600).ok();
    Some((
        at(window.first)?,
        at(window.first.checked_add(window.count)?)?,
    ))
}

impl Shown {
    /// Whether all these hours are shown. A research forecast does not fill the gap.
    pub fn covers(&self, target: Interval) -> bool {
        let is_inside = |(start, end)| start <= target.start() && target.end() <= end;
        self.hours.is_some_and(is_inside)
    }
}
