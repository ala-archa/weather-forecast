//! Observations that the valley server has received from the hut.
//!
//! An event is kept for good together with the times of its arrival. What was known at
//! a closed cutoff never changes, however late an event comes.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use thiserror::Error;

use super::files::sync_dir;
use crate::domain::{Quality, StreamId, TimeError, UtcHour, UtcInstant};
use crate::wire::{Name, Page, Sample};

const DIRECTORY: &str = "observations";
const DATABASE: &str = "observations.db";
const DATABASE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

const SCHEMA: &str = "
    CREATE TABLE state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        closed_s INTEGER,
        last_ready TEXT
    ) STRICT;
    INSERT INTO state VALUES (1, NULL, NULL);
    CREATE TABLE streams (
        stream TEXT PRIMARY KEY,
        epoch TEXT NOT NULL
    ) STRICT;
    CREATE TABLE epochs (
        id INTEGER PRIMARY KEY,
        stream TEXT NOT NULL,
        epoch TEXT NOT NULL,
        through INTEGER NOT NULL,
        first_seen TEXT NOT NULL,
        UNIQUE (stream, epoch)
    ) STRICT;
    CREATE TABLE events (
        number INTEGER PRIMARY KEY,
        stream TEXT NOT NULL,
        epoch TEXT NOT NULL,
        id INTEGER NOT NULL,
        source TEXT NOT NULL,
        key TEXT NOT NULL,
        unit TEXT NOT NULL,
        observed_at TEXT NOT NULL,
        observed_s INTEGER NOT NULL,
        hut_received_at TEXT NOT NULL,
        value REAL,
        qc TEXT NOT NULL,
        received_at TEXT NOT NULL,
        ready_at TEXT NOT NULL,
        available_s INTEGER NOT NULL,
        is_repeat INTEGER NOT NULL,
        UNIQUE (stream, epoch, id)
    ) STRICT;
    CREATE INDEX events_by_measurement ON events (stream, source, key, observed_at);
    CREATE INDEX events_by_time ON events (stream, observed_s);
    CREATE TABLE losses (
        stream TEXT NOT NULL,
        epoch TEXT NOT NULL,
        first INTEGER NOT NULL,
        last INTEGER NOT NULL CHECK (last >= first),
        found_at TEXT NOT NULL,
        PRIMARY KEY (stream, epoch, first)
    ) STRICT;
    CREATE TABLE conflicts (
        stream TEXT NOT NULL,
        epoch TEXT NOT NULL,
        id INTEGER NOT NULL,
        sample TEXT NOT NULL,
        found_at TEXT NOT NULL,
        PRIMARY KEY (stream, epoch, id, sample)
    ) STRICT;
";

#[derive(Debug, Error)]
pub enum ArchiveError {
    #[error("observations: {0}")]
    Io(#[from] io::Error),
    #[error("observations database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("observations database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("observations database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("page of observations is wrong: {0}")]
    Page(&'static str),
    #[error("event {id} of journal {epoch} has other contents than before")]
    Conflict { epoch: Name, id: u64 },
    #[error("cutoff {0} is not closed yet, its observations may still come")]
    CutoffOpen(UtcHour),
    #[error("the time is not known")]
    Clock,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Last event of the journal that is kept here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cursor {
    pub epoch: Name,
    pub through: u64,
}

/// What a page has brought.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Accepted {
    pub events: usize,
    pub is_new_epoch: bool,
    /// Numbers that the hut has removed before they were sent.
    pub lost: Option<(u64, u64)>,
}

/// Event with the times of its arrival in the valley.
#[derive(Debug, Clone, PartialEq)]
pub struct Received {
    pub epoch: Name,
    pub sample: Sample,
    pub received_at: UtcInstant,
    pub ready_at: UtcInstant,
}

/// Both threads of the server open their own one.
#[derive(Debug)]
pub struct Archive {
    database: Connection,
    stream: StreamId,
}

impl Archive {
    pub fn open(root: &Path, stream: StreamId) -> Result<Self, ArchiveError> {
        let dir = root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        sync_dir(root)?;
        let mut database = Connection::open(dir.join(DATABASE))?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        database.pragma_update(None, "synchronous", "FULL")?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => {
                transaction.execute_batch(SCHEMA)?;
                transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
            }
            DATABASE_VERSION => {}
            _ => return Err(ArchiveError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database, stream })
    }

    /// Where the reading of the journal goes on, absent before the first page.
    pub fn cursor(&self) -> Result<Option<Cursor>, ArchiveError> {
        let found: Option<(String, i64)> = self
            .database
            .query_row(
                "SELECT epoch, through FROM streams JOIN epochs USING (stream, epoch)
                 WHERE stream = ?1",
                [self.stream.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found
            .map(|(epoch, through)| {
                Ok(Cursor {
                    epoch: parsed(&epoch)?,
                    through: unsigned(through)?,
                })
            })
            .transpose()
    }

    /// Keeps the events of a page and moves the cursor, both or nothing. Events that are
    /// kept already do not change, their times neither.
    ///
    /// The clock is asked when nobody else can write: a cutoff is closed either before
    /// the events get their time or after they are kept.
    pub fn accept(
        &mut self,
        page: &Page,
        received_at: UtcInstant,
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Accepted, ArchiveError> {
        check(page)?;
        let stream = self.stream.to_string();
        let epoch = page.epoch.to_string();
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let known: Option<i64> = transaction
            .query_row(
                "SELECT through FROM epochs WHERE stream = ?1 AND epoch = ?2",
                [&stream, &epoch],
                |row| row.get(0),
            )
            .optional()?;
        let through = unsigned(known.unwrap_or(0))?;
        let ready_at = ready_at(&transaction, now().ok_or(ArchiveError::Clock)?, received_at)?;
        let current: Option<String> = transaction
            .query_row(
                "SELECT epoch FROM streams WHERE stream = ?1",
                [&stream],
                |row| row.get(0),
            )
            .optional()?;
        let is_current = current.as_ref() == Some(&epoch);
        if known.is_none() {
            transaction.execute(
                "INSERT INTO epochs VALUES (NULL, ?1, ?2, 0, ?3)",
                [&stream, &epoch, &received_at.to_string()],
            )?;
        }
        transaction.execute(
            "INSERT INTO streams VALUES (?1, ?2) ON CONFLICT DO UPDATE SET epoch = ?2",
            [&stream, &epoch],
        )?;
        let first = page.samples.first().map_or(page.oldest, |one| one.id);
        let lost = (first > through + 1).then(|| (through + 1, first - 1));
        if let Some((first, last)) = lost {
            transaction.execute(
                "INSERT INTO losses VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT DO UPDATE SET last = max(last, ?4)",
                params![
                    stream,
                    epoch,
                    signed(first)?,
                    signed(last)?,
                    received_at.to_string()
                ],
            )?;
        }
        let mut events = 0;
        for one in &page.samples {
            match find(&transaction, &stream, &epoch, one.id)? {
                None => {
                    insert(&transaction, &stream, &epoch, one, received_at, ready_at)?;
                    events += 1;
                }
                Some(kept) if kept == *one => {}
                Some(_) => {
                    drop(transaction);
                    self.set_aside(&epoch, one, received_at)?;
                    return Err(ArchiveError::Conflict {
                        epoch: page.epoch.clone(),
                        id: one.id,
                    });
                }
            }
        }
        if events == 0 && lost.is_none() && is_current {
            // Nothing is new, the disk stays untouched.
            return Ok(Accepted::default());
        }
        if events > 0 {
            transaction.execute("UPDATE state SET last_ready = ?1", [ready_at.to_string()])?;
        }
        let end = page.next_after.max(first - 1);
        transaction.execute(
            "UPDATE epochs SET through = max(through, ?3) WHERE stream = ?1 AND epoch = ?2",
            params![stream, epoch, signed(end)?],
        )?;
        transaction.commit()?;
        Ok(Accepted {
            events,
            is_new_epoch: known.is_none(),
            lost,
        })
    }

    /// Keeps the other contents for the operator.
    fn set_aside(&self, epoch: &str, one: &Sample, at: UtcInstant) -> Result<(), ArchiveError> {
        let sample = serde_json::to_string(one)
            .map_err(|error| ArchiveError::DatabaseValue(error.to_string()))?;
        self.database.execute(
            "INSERT INTO conflicts VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT DO NOTHING",
            params![
                self.stream.to_string(),
                epoch,
                signed(one.id)?,
                sample,
                at.to_string()
            ],
        )?;
        Ok(())
    }

    /// Closes a cutoff: nothing accepted later becomes available before its end.
    pub fn close(&self, cutoff: UtcHour) -> Result<(), ArchiveError> {
        self.database.execute(
            "UPDATE state SET closed_s = ?1 WHERE closed_s IS NULL OR closed_s < ?1",
            [cutoff.start().unix()],
        )?;
        Ok(())
    }

    /// Measurements of the given time that were available at a closed cutoff, the last
    /// revision of each whatever its quality. The answer is always the same.
    pub fn known_at(
        &self,
        cutoff: UtcHour,
        (from, to): (UtcInstant, UtcInstant),
    ) -> Result<Vec<Received>, ArchiveError> {
        let limit = cutoff.start();
        let closed: Option<i64> =
            self.database
                .query_row("SELECT closed_s FROM state", [], |row| row.get(0))?;
        if closed < Some(limit.unix()) {
            return Err(ArchiveError::CutoffOpen(cutoff));
        }
        let mut query = self.database.prepare(
            "SELECT id, source, key, unit, observed_at, hut_received_at, value, qc,
                    epoch, received_at, ready_at
             FROM events WHERE stream = ?1 AND observed_s BETWEEN ?2 AND ?3
                 AND available_s <= ?4 AND is_repeat = 0
             ORDER BY number",
        )?;
        let mut rows = query.query(params![
            self.stream.to_string(),
            from.second().unix(),
            to.second().unix(),
            limit.unix()
        ])?;
        let mut last = BTreeMap::new();
        while let Some(row) = rows.next()? {
            let one = Received {
                sample: sample(row)?,
                epoch: text(row, 8)?,
                received_at: text(row, 9)?,
                ready_at: text(row, 10)?,
            };
            let time = one.sample.observed_at;
            // An unreliable time cannot hide the event that says so.
            let is_observed = time <= limit.into() || one.sample.qc == Quality::ClockUnknown;
            if (from..=to).contains(&time) && is_observed {
                let key = (one.sample.source.clone(), one.sample.key.clone(), time);
                last.insert(key, one);
            }
        }
        Ok(last.into_values().collect())
    }
}

/// Checks what the schema of the contract cannot express.
fn check(page: &Page) -> Result<(), ArchiveError> {
    let is_consecutive = |pair: &[Sample]| pair[0].id.checked_add(1) == Some(pair[1].id);
    let last = page.samples.last().map(|one| one.id);
    let problem = if page.oldest == 0 {
        "events are numbered from 1"
    } else if !page.samples.windows(2).all(is_consecutive) {
        "numbers do not follow each other"
    } else if page.samples.first().is_some_and(|one| one.id < page.oldest) {
        "an event is older than the oldest one"
    } else if last.is_some_and(|last| last != page.next_after) {
        "the next number does not follow the last event"
    } else if page.samples.iter().any(|one| !fits(one)) {
        "a value does not fit its quality"
    } else {
        return Ok(());
    };
    Err(ArchiveError::Page(problem))
}

fn fits(one: &Sample) -> bool {
    match one.qc {
        Quality::Ok | Quality::Suspect => one.value.is_some(),
        Quality::Missing => one.value.is_none(),
        Quality::Invalid | Quality::ClockUnknown => true,
    }
}

/// Never decreases, is not before the arrival and always later than the closed cutoff.
fn ready_at(
    transaction: &Transaction<'_>,
    now: UtcInstant,
    received_at: UtcInstant,
) -> Result<UtcInstant, ArchiveError> {
    let (closed, last): (Option<i64>, Option<String>) =
        transaction.query_row("SELECT closed_s, last_ready FROM state", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let after_cutoff = closed
        .map(|unix| UtcInstant::from_unix(unix, 1))
        .transpose()?;
    let last = last.as_deref().map(parsed).transpose()?;
    Ok([Some(received_at), after_cutoff, last]
        .into_iter()
        .flatten()
        .fold(now, Ord::max))
}

fn find(
    transaction: &Transaction<'_>,
    stream: &str,
    epoch: &str,
    id: u64,
) -> Result<Option<Sample>, ArchiveError> {
    let mut query = transaction.prepare(
        "SELECT id, source, key, unit, observed_at, hut_received_at, value, qc
         FROM events WHERE stream = ?1 AND epoch = ?2 AND id = ?3",
    )?;
    let mut rows = query.query(params![stream, epoch, signed(id)?])?;
    rows.next()?.map(sample).transpose()
}

fn insert(
    transaction: &Transaction<'_>,
    stream: &str,
    epoch: &str,
    one: &Sample,
    received_at: UtcInstant,
    ready_at: UtcInstant,
) -> Result<(), ArchiveError> {
    let (source, key, unit) = (
        one.source.to_string(),
        one.key.to_string(),
        one.unit.to_string(),
    );
    let (observed_at, qc) = (one.observed_at.to_string(), one.qc.to_string());
    let measurement = params![stream, source, key, observed_at];
    let last: Option<(String, Option<f64>, String)> = transaction
        .query_row(
            "SELECT unit, value, qc FROM events
             WHERE stream = ?1 AND source = ?2 AND key = ?3 AND observed_at = ?4
                 AND is_repeat = 0
             ORDER BY number DESC LIMIT 1",
            measurement,
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let is_known_here = transaction
        .prepare(
            "SELECT 1 FROM events WHERE stream = ?1 AND source = ?2 AND key = ?3
                 AND observed_at = ?4 AND epoch = ?5 LIMIT 1",
        )?
        .exists(params![stream, source, key, observed_at, epoch])?;
    // A journal that was lost starts with the same measurements again. It does not know
    // whether the clock was good then, so its first quality corrects nothing.
    let is_repeat = last.is_some_and(|(last_unit, last_value, last_qc)| {
        last_unit == unit && last_value == one.value && (last_qc == qc || !is_known_here)
    });
    let ready = ready_at.second();
    // Compared only with whole hours.
    let available_s = ready.unix() + i64::from(ready_at > ready.into());
    transaction.execute(
        "INSERT INTO events VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
             ?13, ?14, ?15)",
        params![
            stream,
            epoch,
            signed(one.id)?,
            source,
            key,
            unit,
            observed_at,
            one.observed_at.second().unix(),
            one.received_at.to_string(),
            one.value,
            qc,
            received_at.to_string(),
            ready_at.to_string(),
            available_s,
            is_repeat
        ],
    )?;
    Ok(())
}

fn sample(row: &Row<'_>) -> Result<Sample, ArchiveError> {
    Ok(Sample {
        id: unsigned(row.get(0)?)?,
        source: text(row, 1)?,
        key: text(row, 2)?,
        unit: text(row, 3)?,
        observed_at: text(row, 4)?,
        received_at: text(row, 5)?,
        value: row.get(6)?,
        qc: text(row, 7)?,
    })
}

fn text<T: std::str::FromStr>(row: &Row<'_>, column: usize) -> Result<T, ArchiveError> {
    parsed(&row.get::<_, String>(column)?)
}

fn parsed<T: std::str::FromStr>(text: &str) -> Result<T, ArchiveError> {
    text.parse()
        .map_err(|_| ArchiveError::DatabaseValue(text.to_owned()))
}

fn unsigned(number: i64) -> Result<u64, ArchiveError> {
    u64::try_from(number).map_err(|_| ArchiveError::DatabaseValue(number.to_string()))
}

fn signed(number: u64) -> Result<i64, ArchiveError> {
    i64::try_from(number).map_err(|_| ArchiveError::Page("a number is too large"))
}

#[cfg(test)]
mod tests;
