use std::collections::BTreeMap;
use std::time::Duration;

use thiserror::Error;

use crate::domain::{
    Excluded, Exclusion, Input, Mode, Origin, Quality, Record, RecordKey, SNAPSHOT_SCHEMA,
    Sha256Digest, Snapshot, SnapshotContext, SourceId, TimeError, UtcHour, UtcInstant,
};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LedgerError {
    #[error("cutoff {0} is not closed yet, its inputs may still change")]
    CutoffOpen(UtcHour),
    #[error("{0} mode does not accept {1} data")]
    WrongOrigin(Mode, Origin),
    #[error("the snapshot context is not of the {0} mode")]
    WrongMode(Mode),
    #[error("too many revisions of one record")]
    TooManyRevisions,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// What happened to an offered record, with its revision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    New(u32),
    /// Known already, nothing was changed.
    Repeated(u32),
    /// Contradicts a known revision with the same version, nothing was changed.
    Conflict,
}

/// When a record came to this node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arrival {
    pub received_at: UtcInstant,
    /// Checked and written to the disk.
    pub stored_at: UtcInstant,
}

/// History of received records.
///
/// The only place that decides when a record became available. Once a cutoff is
/// closed, nothing admitted later can appear in its snapshot, however the clock moves.
#[derive(Debug)]
pub struct Ledger {
    mode: Mode,
    records: BTreeMap<(SourceId, RecordKey), Vec<Revision>>,
    last_ready: Option<UtcInstant>,
    closed: Option<UtcHour>,
}

#[derive(Debug)]
struct Revision {
    version: Option<u64>,
    observed_at: Option<UtcInstant>,
    quality: Quality,
    received_at: UtcInstant,
    ready_at: UtcInstant,
    sha256: Sha256Digest,
    bytes: u64,
}

impl Revision {
    fn holds(&self, record: &Record) -> bool {
        self.sha256 == record.sha256
            && self.observed_at == record.observed_at
            && self.quality == record.quality
    }

    /// An unreliable time cannot hide the record that says so.
    fn is_observed_after(&self, limit: UtcInstant) -> bool {
        self.quality != Quality::ClockUnknown && self.observed_at.is_some_and(|time| time > limit)
    }
}

impl Ledger {
    pub fn new(mode: Mode) -> Self {
        Self {
            mode,
            records: BTreeMap::new(),
            last_ready: None,
            closed: None,
        }
    }

    /// Registers a record whose bytes are already stored.
    pub fn admit(&mut self, record: Record, arrival: Arrival) -> Result<Admission, LedgerError> {
        if !self.mode.accepts(record.origin) {
            return Err(LedgerError::WrongOrigin(self.mode, record.origin));
        }
        let ready_at = next_ready_at(arrival, self.last_ready, self.closed)?;
        let revisions = self
            .records
            .entry((record.source.clone(), record.key.clone()))
            .or_default();
        // Versions cannot be compared with their absence.
        if revisions
            .first()
            .is_some_and(|first| first.version.is_some() != record.version.is_some())
        {
            return Ok(Admission::Conflict);
        }
        let known = (1..).zip(revisions.iter()).find(|(_, revision)| {
            revision.version == record.version
                && (record.version.is_some() || revision.holds(&record))
        });
        if let Some((number, revision)) = known {
            return Ok(if revision.holds(&record) {
                Admission::Repeated(number)
            } else {
                Admission::Conflict
            });
        }
        let number = u32::try_from(revisions.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .ok_or(LedgerError::TooManyRevisions)?;
        revisions.push(Revision {
            version: record.version,
            observed_at: record.observed_at,
            quality: record.quality,
            received_at: arrival.received_at,
            ready_at,
            sha256: record.sha256,
            bytes: record.bytes,
        });
        self.last_ready = Some(ready_at);
        Ok(Admission::New(number))
    }

    /// Closes the current hour, if that has not been done yet.
    ///
    /// Hours missed while the node was off are skipped.
    pub fn advance(&mut self, now: UtcInstant) -> Option<UtcHour> {
        let hour = UtcHour::floor(now.second());
        if self.closed >= Some(hour) {
            return None;
        }
        self.closed = Some(hour);
        Some(hour)
    }

    /// Remembers a cutoff that was closed before a restart.
    pub fn restore_cutoff(&mut self, hour: UtcHour) {
        self.closed = self.closed.max(Some(hour));
    }

    /// Records available at a closed cutoff, always the same for the same history.
    pub fn snapshot(
        &self,
        cutoff: UtcHour,
        context: SnapshotContext,
    ) -> Result<Snapshot, LedgerError> {
        if self.closed < Some(cutoff) {
            return Err(LedgerError::CutoffOpen(cutoff));
        }
        if context.mode != self.mode {
            return Err(LedgerError::WrongMode(self.mode));
        }
        let limit = UtcInstant::from(cutoff.start());
        let mut inputs = Vec::new();
        let mut excluded = Vec::new();
        for ((source, key), revisions) in &self.records {
            let visible = || {
                (1..)
                    .zip(revisions)
                    .filter(|(_, revision)| revision.ready_at <= limit)
            };
            // The latest is chosen before looking at the quality, so a withdrawn
            // measurement does not give way to its earlier value.
            let latest = visible()
                .filter(|(_, revision)| !revision.is_observed_after(limit))
                .map(|(number, revision)| (revision.version, number))
                .max();
            for (number, revision) in visible() {
                let reason = if revision.is_observed_after(limit) {
                    Exclusion::ObservedAfterCutoff
                } else if latest != Some((revision.version, number)) {
                    Exclusion::Superseded
                } else if revision.quality != Quality::Ok {
                    Exclusion::Quality(revision.quality)
                } else {
                    inputs.push(Input {
                        source: source.clone(),
                        key: key.clone(),
                        revision: number,
                        version: revision.version,
                        observed_at: revision.observed_at,
                        received_at: revision.received_at,
                        ready_at: revision.ready_at,
                        sha256: revision.sha256,
                        bytes: revision.bytes,
                    });
                    continue;
                };
                excluded.push(Excluded {
                    source: source.clone(),
                    key: key.clone(),
                    revision: number,
                    reason,
                });
            }
        }
        Ok(Snapshot {
            schema: SNAPSHOT_SCHEMA,
            cutoff,
            context,
            inputs,
            excluded,
        })
    }
}

/// Never decreases, is not before the arrival and always later than the closed cutoff.
pub(super) fn next_ready_at(
    arrival: Arrival,
    last_ready: Option<UtcInstant>,
    closed: Option<UtcHour>,
) -> Result<UtcInstant, TimeError> {
    let after_cutoff = closed
        .map(|hour| UtcInstant::from(hour.start()).checked_add(Duration::from_nanos(1)))
        .transpose()?;
    Ok([Some(arrival.received_at), last_ready, after_cutoff]
        .into_iter()
        .flatten()
        .fold(arrival.stored_at, Ord::max))
}

/// First whole second at which something ready is available. Compared only with whole
/// hours.
pub(super) fn available_s(ready_at: UtcInstant) -> i64 {
    let ready = ready_at.second();
    ready.unix() + i64::from(ready_at > ready.into())
}
