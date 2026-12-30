use std::collections::BTreeMap;

use thiserror::Error;

use crate::domain::{
    Excluded, Exclusion, Input, Mode, Origin, Record, RecordKey, SNAPSHOT_SCHEMA, Sha256Digest,
    Snapshot, SnapshotContext, SourceId, TimeError, UtcHour, UtcSecond,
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
    /// Same content as the latest revision, nothing was changed.
    Repeated(u32),
}

/// History of received records.
///
/// The only place that decides when a record became available. Once a cutoff is
/// closed, nothing admitted later can appear in its snapshot, however the clock moves.
#[derive(Debug)]
pub struct Ledger {
    mode: Mode,
    records: BTreeMap<(SourceId, RecordKey), Vec<Revision>>,
    last_ready: Option<UtcSecond>,
    closed: Option<UtcHour>,
}

#[derive(Debug)]
struct Revision {
    observed_at: Option<UtcSecond>,
    ready_at: UtcSecond,
    sha256: Sha256Digest,
    bytes: u64,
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
    pub fn admit(&mut self, record: Record, now: UtcSecond) -> Result<Admission, LedgerError> {
        if !self.mode.accepts(record.origin) {
            return Err(LedgerError::WrongOrigin(self.mode, record.origin));
        }
        let ready_at = self.next_ready_at(now)?;
        let revisions = self.records.entry((record.source, record.key)).or_default();
        let count = u32::try_from(revisions.len()).map_err(|_| LedgerError::TooManyRevisions)?;
        if let Some(latest) = revisions.last()
            && latest.sha256 == record.sha256
            && latest.observed_at == record.observed_at
        {
            return Ok(Admission::Repeated(count));
        }
        let revision = count.checked_add(1).ok_or(LedgerError::TooManyRevisions)?;
        revisions.push(Revision {
            observed_at: record.observed_at,
            ready_at,
            sha256: record.sha256,
            bytes: record.bytes,
        });
        self.last_ready = Some(ready_at);
        Ok(Admission::New(revision))
    }

    /// Never decreases and is always later than the closed cutoff.
    fn next_ready_at(&self, now: UtcSecond) -> Result<UtcSecond, TimeError> {
        let after_cutoff = self
            .closed
            .map(|hour| hour.start().checked_add(1))
            .transpose()?;
        Ok([self.last_ready, after_cutoff]
            .into_iter()
            .flatten()
            .fold(now, Ord::max))
    }

    /// Closes the current hour, if that has not been done yet.
    ///
    /// Hours missed while the node was off are skipped.
    pub fn advance(&mut self, now: UtcSecond) -> Option<UtcHour> {
        let hour = UtcHour::floor(now);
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
        let limit = cutoff.start();
        let mut inputs = Vec::new();
        let mut excluded = Vec::new();
        for ((source, key), revisions) in &self.records {
            let numbered: Vec<(u32, &Revision)> = (1..).zip(revisions).collect();
            let mut chosen = None;
            // Newest first, so the first suitable revision is the one to use.
            let mut unused = Vec::new();
            for (number, revision) in numbered.iter().rev().copied() {
                if revision.ready_at > limit {
                    continue;
                }
                let reason = if revision.observed_at.is_some_and(|time| time > limit) {
                    Exclusion::ObservedAfterCutoff
                } else if chosen.is_some() {
                    Exclusion::Superseded
                } else {
                    chosen = Some(Input {
                        source: source.clone(),
                        key: key.clone(),
                        revision: number,
                        observed_at: revision.observed_at,
                        ready_at: revision.ready_at,
                        sha256: revision.sha256,
                        bytes: revision.bytes,
                    });
                    continue;
                };
                unused.push(Excluded {
                    source: source.clone(),
                    key: key.clone(),
                    revision: number,
                    reason,
                });
            }
            inputs.extend(chosen);
            excluded.extend(unused.into_iter().rev());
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
