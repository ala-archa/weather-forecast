//! Observations of the hut that wait for the valley server.
//!
//! An event gets its number when it is durable. The order of numbers is the order of
//! writing, so no change of the clock can disturb it.

use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, ErrorCode, OptionalExtension, Row, Transaction, params};
use thiserror::Error;

pub use self::trust::Trust;
use super::files::{free_bytes, sync_dir};
use crate::domain::{Quality, Suspicion, UtcInstant, UtcSecond};
use crate::wire::{Name, PAGE_SAMPLES, Page, Sample};

#[cfg(test)]
mod tests;
mod trust;

const DIRECTORY: &str = "journal";
const DATABASE: &str = "journal.db";
/// Marks a journal that has to be put aside, although it can be opened.
const CONDEMNED: &str = "damaged";
const DATABASE_VERSION: i64 = 4;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const SECONDS_PER_DAY: i64 = 24 * 3600;
/// The last events are kept whatever the clock and the disk are like, less than a
/// megabyte. Without them the next reading would record the same measurements again.
const ALWAYS_KEPT: i64 = 1000;
/// Unused pages of the file that are enough for new events on a full disk.
const SPARE_PAGES: i64 = 64;
/// The last observations without a number that are kept for diagnostics.
const LOCAL_KEPT: i64 = 10_000;
const PERIODS_KEPT: i64 = 10_000;
/// A measurement may become visible so many seconds after its time.
const LATE_S: i64 = 60;
/// Older measurements are not read any more.
const PERIODS_FOR_TRUST: i64 = 100;

/// Numbers are assigned from `journal.last`: they are not used again after a cleaning
/// and leave no holes after a failed write.
const SCHEMA: &str = "
    CREATE TABLE journal (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        epoch TEXT NOT NULL,
        last INTEGER NOT NULL,
        confirmed INTEGER NOT NULL CHECK (confirmed BETWEEN 0 AND last)
    ) STRICT;
    CREATE TABLE events (
        id INTEGER PRIMARY KEY,
        source TEXT NOT NULL,
        key TEXT NOT NULL,
        unit TEXT NOT NULL,
        observed_at TEXT NOT NULL,
        received_at TEXT NOT NULL,
        received_s INTEGER NOT NULL,
        value REAL,
        qc TEXT NOT NULL
    ) STRICT;
    CREATE INDEX events_by_measurement ON events (source, key, observed_at);
    CREATE TABLE local_only (
        id INTEGER PRIMARY KEY,
        source TEXT NOT NULL,
        key TEXT NOT NULL,
        unit TEXT NOT NULL,
        observed_at TEXT,
        received_at TEXT,
        value REAL,
        qc TEXT NOT NULL
    ) STRICT;
    CREATE INDEX local_by_measurement ON local_only (source, key, observed_at);
    CREATE TABLE losses (
        first INTEGER PRIMARY KEY,
        last INTEGER NOT NULL CHECK (last >= first),
        received_from TEXT NOT NULL,
        received_to TEXT NOT NULL
    ) STRICT;
";

/// Version 2: circumstances of every reading. They stay on this node.
const SCHEMA_PERIODS: &str = "
    CREATE TABLE periods (
        id INTEGER PRIMARY KEY,
        boot TEXT NOT NULL,
        clock TEXT NOT NULL,
        since_boot_from_ms INTEGER NOT NULL,
        since_boot_to_ms INTEGER NOT NULL,
        shown_from TEXT,
        shown_to TEXT,
        first_event INTEGER,
        last_event INTEGER
    ) STRICT;
    ALTER TABLE events ADD COLUMN period INTEGER;
    ALTER TABLE events ADD COLUMN since_boot_ms INTEGER;
    ALTER TABLE local_only ADD COLUMN period INTEGER;
    ALTER TABLE local_only ADD COLUMN since_boot_ms INTEGER;
";

/// Version 3: times that were asked of the sources, and those that still have to be.
const SCHEMA_WINDOWS: &str = "
    CREATE TABLE asked (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        until_s INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE skipped (
        from_s INTEGER PRIMARY KEY,
        to_s INTEGER NOT NULL CHECK (to_s > from_s)
    ) STRICT;
";

/// Version 4: reasons to suspect measurements. A reason may be found after the event was
/// recorded, and events never change.
const SCHEMA_FINDINGS: &str = "
    CREATE TABLE findings (
        source TEXT NOT NULL,
        key TEXT NOT NULL,
        observed_at TEXT NOT NULL,
        reason TEXT NOT NULL,
        found_at TEXT,
        period INTEGER NOT NULL,
        PRIMARY KEY (source, key, observed_at, reason)
    ) STRICT, WITHOUT ROWID;
";

#[derive(Debug, Error)]
pub enum JournalError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("journal database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("journal database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("journal database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("journal database is damaged: {0}")]
    Damaged(String),
    #[error("the journal is {actual} now, not {asked}")]
    OtherEpoch { asked: Name, actual: Name },
    #[error("events after {after} are removed, the oldest one is {oldest}")]
    Gone { after: u64, oldest: u64 },
    #[error("number {asked} has not been given yet, the last one is {last}")]
    Ahead { asked: u64, last: u64 },
}

impl JournalError {
    /// Whether the file itself is broken, so that another attempt is of no use.
    pub fn is_damage(&self) -> bool {
        match self {
            Self::Damaged(_) | Self::DatabaseValue(_) => true,
            Self::Database(error) => matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase)
            ),
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("value does not fit the quality code {0}")]
pub struct MeasuredError(Quality);

/// Value of an observation together with its quality.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    value: Option<f64>,
    qc: Quality,
}

impl Measured {
    /// Something was measured, but it is not a number.
    pub const INVALID: Self = Self {
        value: None,
        qc: Quality::Invalid,
    };

    pub fn value(&self) -> Option<f64> {
        self.value
    }

    pub fn quality(&self) -> Quality {
        self.qc
    }

    pub fn new(value: Option<f64>, qc: Quality) -> Result<Self, MeasuredError> {
        let is_valid = value.is_none_or(f64::is_finite)
            && match qc {
                Quality::Ok | Quality::Suspect => value.is_some(),
                Quality::Missing => value.is_none(),
                Quality::Invalid | Quality::ClockUnknown => true,
            };
        if is_valid {
            Ok(Self { value, qc })
        } else {
            Err(MeasuredError(qc))
        }
    }
}

/// What was known about the wall clock during a reading.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClockState {
    Trusted,
    /// It was set to another time and has not come back.
    Changed,
    /// It shows a time before the release that the node already has.
    Behind,
    Unreadable,
}

impl ClockState {
    const ALL: [Self; 4] = [Self::Trusted, Self::Changed, Self::Behind, Self::Unreadable];
}

impl fmt::Display for ClockState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Trusted => "trusted",
            Self::Changed => "changed",
            Self::Behind => "behind",
            Self::Unreadable => "unreadable",
        })
    }
}

/// Circumstances of one reading of the sources. They say nothing about the time of the
/// measurements: those may be from before the last start of the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadAt {
    /// Name of the current start of the machine.
    pub boot: Name,
    pub clock: ClockState,
    pub since_boot: Duration,
    /// Time of the wall clock, also when it cannot be trusted.
    pub shown: Option<UtcInstant>,
}

/// Uninterrupted recording with one state of the clock. A restart of the program and an
/// opening after a failure begin another one. Nothing was recorded between two periods,
/// the reason is not known unless the boot differs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Period {
    pub boot: Name,
    pub clock: ClockState,
    /// Times since the start of the machine at the first and the last reading.
    pub since_boot: (Duration, Duration),
    /// The same readings by the wall clock.
    pub shown: (Option<UtcInstant>, Option<UtcInstant>),
    /// Numbers of the first and the last event.
    pub events: Option<(u64, u64)>,
}

/// Times of measurements that one question to a source covers, `(from, to]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub from: UtcSecond,
    pub to: UtcSecond,
}

/// Question to a source that has been answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Asked {
    /// The window ends now. The time since the last such question is remembered as
    /// skipped, but not more than the given number of seconds.
    Present { window: Window, history_s: u32 },
    /// The window is a part of the skipped time.
    Past(Window),
}

/// Observation as it was read. The time is absent when it is not known.
#[derive(Debug, Clone, PartialEq)]
pub struct Observation {
    pub source: Name,
    pub key: Name,
    pub unit: Name,
    pub observed_at: Option<UtcInstant>,
    pub measured: Measured,
}

/// Reason to suspect a measurement. It stays on this node. An event that is recorded
/// later than the reason is `suspect`, an earlier one does not change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub source: Name,
    pub key: Name,
    pub observed_at: UtcInstant,
    pub reason: Suspicion,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recorded {
    New(u64),
    /// The same measurement is kept already.
    Repeated,
    /// Kept without a number and never sent, because a time is not known.
    LocalOnly,
}

/// Unconfirmed events that were removed, with the times of the first and the last.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Loss {
    pub first: u64,
    pub last: u64,
    pub received_from: UtcInstant,
    pub received_to: UtcInstant,
}

/// The only writer of the journal.
#[derive(Debug)]
pub struct Journal {
    database: Connection,
    dir: PathBuf,
    epoch: Name,
    min_free_bytes: u64,
    /// The period that goes on, absent until the first reading of this process.
    period: Option<(i64, Name, ClockState)>,
}

impl Journal {
    /// Continues the journal in the state directory or starts a new one. A damaged one
    /// is put aside, its new directory is returned too.
    pub fn open(root: &Path, min_free_bytes: u64) -> Result<(Self, Option<PathBuf>), JournalError> {
        let opened = if root.join(DIRECTORY).join(CONDEMNED).exists() {
            Err(JournalError::Damaged("found during its use".to_owned()))
        } else {
            Self::open_existing(root, min_free_bytes)
        };
        match opened {
            Err(error) if error.is_damage() => {
                let dir = root.join(DIRECTORY);
                let aside = root.join(format!("{DIRECTORY}-damaged-{}", new_epoch()?));
                fs::rename(&dir, &aside)
                    .and_then(|()| sync_dir(root))
                    .map_err(|source| JournalError::Io { path: dir, source })?;
                Ok((Self::open_existing(root, min_free_bytes)?, Some(aside)))
            }
            result => Ok((result?, None)),
        }
    }

    /// Closes a journal in which damage was found. The next opening puts it aside: the
    /// check of the file does not see a wrong value in it.
    pub fn condemn(self) -> Result<(), JournalError> {
        let path = self.dir.join(CONDEMNED);
        File::create(&path)
            .and_then(|_| sync_dir(&self.dir))
            .map_err(|source| JournalError::Io { path, source })
    }

    fn open_existing(root: &Path, min_free_bytes: u64) -> Result<Self, JournalError> {
        let dir = root.join(DIRECTORY);
        let failed = |source| JournalError::Io {
            path: dir.clone(),
            source,
        };
        fs::create_dir_all(&dir).map_err(failed)?;
        sync_dir(root).map_err(failed)?;
        let database = open_database(&dir.join(DATABASE))?;
        sync_dir(&dir).map_err(failed)?;
        let epoch: String =
            database.query_row("SELECT epoch FROM journal", [], |row| row.get(0))?;
        Ok(Self {
            epoch: parsed(&epoch)?,
            database,
            dir,
            min_free_bytes,
            period: None,
        })
    }

    pub fn epoch(&self) -> &Name {
        &self.epoch
    }

    /// Number of the period that goes on.
    pub fn period(&self) -> Option<i64> {
        self.period.as_ref().map(|(id, ..)| *id)
    }

    /// Writes all the observations of one reading or none of them. A reading without
    /// observations is worth recording too, it shows that the node was working.
    ///
    /// What was asked of the source is remembered together with the answer.
    pub fn record(
        &mut self,
        observations: &[Observation],
        findings: &[Finding],
        read_at: &ReadAt,
        asked: Option<Asked>,
    ) -> Result<Vec<Recorded>, JournalError> {
        let free = free_bytes(&self.dir).map_err(|source| JournalError::Io {
            path: self.dir.clone(),
            source,
        })?;
        self.record_with(
            observations,
            findings,
            read_at,
            asked,
            free < self.min_free_bytes,
        )
    }

    fn record_with(
        &mut self,
        observations: &[Observation],
        findings: &[Finding],
        read_at: &ReadAt,
        asked: Option<Asked>,
        is_disk_full: bool,
    ) -> Result<Vec<Recorded>, JournalError> {
        let continued = self.continued(read_at);
        let transaction = self.database.transaction()?;
        let period = record_period(&transaction, continued, read_at)?;
        let trust = Trust::new(&select_periods(&transaction, PERIODS_FOR_TRUST)?);
        let is_trusted = read_at.clock == ClockState::Trusted;
        let found_at = read_at.shown.filter(|_| is_trusted);
        let found_at = found_at.map(|time| time.to_string());
        for finding in findings {
            transaction.execute(
                "INSERT INTO findings VALUES (?1, ?2, ?3, ?4, ?5, ?6) ON CONFLICT DO NOTHING",
                params![
                    finding.source.to_string(),
                    finding.key.to_string(),
                    finding.observed_at.to_string(),
                    finding.reason.to_string(),
                    found_at,
                    period,
                ],
            )?;
        }
        let (before, _) = numbers(&transaction)?;
        let mut last = before;
        let mut recorded = Vec::with_capacity(observations.len());
        for observation in observations {
            let one = record_one(&transaction, observation, &trust, read_at, period, last + 1)?;
            if let Recorded::New(_) = one {
                last += 1;
            }
            recorded.push(one);
        }
        transaction.execute("UPDATE journal SET last = ?1", [last])?;
        if let Some(asked) = asked {
            note_window(&transaction, asked)?;
        }
        if last > before {
            transaction.execute(
                "UPDATE periods SET first_event = ifnull(first_event, ?1), last_event = ?2
                 WHERE id = ?3",
                [before + 1, last, period],
            )?;
        }
        transaction.execute(
            "DELETE FROM local_only WHERE id <= (SELECT max(id) FROM local_only) - ?1",
            [LOCAL_KEPT],
        )?;
        let spare: i64 =
            transaction.pragma_query_value(None, "freelist_count", |row| row.get(0))?;
        if is_disk_full && spare < SPARE_PAGES {
            make_room(&transaction, last - before)?;
        }
        transaction.commit()?;
        self.period = Some((period, read_at.boot.clone(), read_at.clock));
        Ok(recorded)
    }

    /// Events after the given number. The number 0 means the beginning, whatever has
    /// been removed there.
    pub fn page(&mut self, epoch: Option<&Name>, after: u64) -> Result<Page, JournalError> {
        self.check_cursor(epoch, after)?;
        // All answers have to describe one moment.
        let transaction = self.database.transaction()?;
        let (last, _) = numbers(&transaction)?;
        let oldest = oldest(&transaction, last)?;
        let oldest = unsigned(oldest)?;
        if after != 0 && after + 1 < oldest {
            return Err(JournalError::Gone { after, oldest });
        }
        let mut samples = Vec::new();
        {
            let mut query = transaction.prepare(
                "SELECT id, source, key, unit, observed_at, received_at, value, qc
                 FROM events WHERE id > ?1 ORDER BY id LIMIT ?2",
            )?;
            let mut rows = query.query(params![signed(after)?, PAGE_SAMPLES as i64])?;
            while let Some(row) = rows.next()? {
                samples.push(sample(row)?);
            }
        }
        Ok(Page {
            epoch: self.epoch.clone(),
            oldest,
            next_after: samples.last().map_or(after, |sample| sample.id),
            samples,
            frames: Vec::new(),
        })
    }

    /// Remembers that the valley server has saved everything up to the number.
    /// Repeated and late confirmations change nothing.
    pub fn confirm(&mut self, epoch: &Name, through: u64) -> Result<(), JournalError> {
        self.check_cursor(Some(epoch), through)?;
        let transaction = self.database.transaction()?;
        transaction.execute(
            "UPDATE journal SET confirmed = ?1 WHERE confirmed < ?1",
            [signed(through)?],
        )?;
        transaction.commit()?;
        Ok(())
    }

    /// Removes confirmed events that are older than the given number of days. Others
    /// may be the only copy and stay. Needs a time that can be trusted.
    pub fn clean(&mut self, now: UtcInstant, days: u32) -> Result<usize, JournalError> {
        self.clean_with(now, days, ALWAYS_KEPT)
    }

    fn clean_with(
        &mut self,
        now: UtcInstant,
        days: u32,
        always_kept: i64,
    ) -> Result<usize, JournalError> {
        let since = now.second().unix() - i64::from(days) * SECONDS_PER_DAY;
        let transaction = self.database.transaction()?;
        let (last, confirmed) = numbers(&transaction)?;
        let removable = confirmed.min(last - always_kept);
        // Only a beginning of the journal can be removed. An event with a time in the
        // future was written with a wrong clock, it does not protect older ones.
        let removed = transaction.execute(
            "DELETE FROM events WHERE id <= (
                SELECT max(id) FROM events
                WHERE received_s < ?1 AND id <= ?3 AND id < ifnull((
                    SELECT min(id) FROM events WHERE received_s BETWEEN ?1 AND ?2
                ), ?3 + 1)
            )",
            params![since, now.second().unix(), removable],
        )?;
        transaction.execute(
            "DELETE FROM findings WHERE observed_at < ?1 AND NOT EXISTS (
                SELECT 1 FROM events WHERE events.source = findings.source
                    AND events.key = findings.key
                    AND events.observed_at = findings.observed_at
            )",
            [second(since)?.to_string()],
        )?;
        transaction.commit()?;
        Ok(removed)
    }

    /// Tells which times are reliable as of a reading, before it is recorded.
    pub fn trust(&mut self, read_at: &ReadAt) -> Result<Trust, JournalError> {
        let continued = self.continued(read_at);
        // Never committed, the reading is recorded together with its events.
        let transaction = self.database.transaction()?;
        record_period(&transaction, continued, read_at)?;
        Ok(Trust::new(&select_periods(
            &transaction,
            PERIODS_FOR_TRUST,
        )?))
    }

    /// The period that a reading belongs to, if it goes on.
    fn continued(&self, read_at: &ReadAt) -> Option<i64> {
        let (id, boot, clock) = self.period.as_ref()?;
        (*boot == read_at.boot && *clock == read_at.clock).then_some(*id)
    }

    /// The beginning of the latest skipped time, not longer than the given one.
    pub fn skipped(&self, seconds: u32) -> Result<Option<Window>, JournalError> {
        let found: Option<(i64, i64)> = self
            .database
            .query_row(
                "SELECT from_s, to_s FROM skipped ORDER BY from_s DESC LIMIT 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found
            .map(|(from, to)| {
                Ok(Window {
                    from: second(from)?,
                    to: second(to.min(from.saturating_add(seconds.into())))?,
                })
            })
            .transpose()
    }

    /// Reasons to suspect the measurements of a series and the times when they were first
    /// found. The time is absent when the clock could not be trusted.
    pub fn findings(
        &self,
        source: &Name,
        key: &Name,
    ) -> Result<Vec<(Finding, Option<UtcInstant>)>, JournalError> {
        let mut query = self.database.prepare(
            "SELECT observed_at, reason, found_at FROM findings WHERE source = ?1 AND key = ?2",
        )?;
        let mut rows = query.query([source.to_string(), key.to_string()])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let finding = Finding {
                source: source.clone(),
                key: key.clone(),
                observed_at: parsed(&row.get::<_, String>(0)?)?,
                reason: parsed(&row.get::<_, String>(1)?)?,
            };
            let found_at: Option<String> = row.get(2)?;
            found.push((finding, found_at.as_deref().map(parsed).transpose()?));
        }
        Ok(found)
    }

    /// All periods in the order of time. An interruption lies between two of them.
    pub fn periods(&self) -> Result<Vec<Period>, JournalError> {
        select_periods(&self.database, -1)
    }

    /// Everything that was removed before the valley server got it.
    pub fn losses(&self) -> Result<Vec<Loss>, JournalError> {
        let mut query = self
            .database
            .prepare("SELECT first, last, received_from, received_to FROM losses ORDER BY first")?;
        let mut rows = query.query([])?;
        let mut losses = Vec::new();
        while let Some(row) = rows.next()? {
            losses.push(Loss {
                first: unsigned(row.get(0)?)?,
                last: unsigned(row.get(1)?)?,
                received_from: parsed(&row.get::<_, String>(2)?)?,
                received_to: parsed(&row.get::<_, String>(3)?)?,
            });
        }
        Ok(losses)
    }

    /// A number of this journal that it does not know proves that the disk went back to
    /// an earlier state. Numbers would be used twice then, so the epoch has to change.
    fn check_cursor(&mut self, epoch: Option<&Name>, number: u64) -> Result<(), JournalError> {
        if epoch.is_some_and(|asked| *asked != self.epoch) {
            return Err(self.other_epoch(epoch));
        }
        let transaction = self.database.transaction()?;
        let last = unsigned(numbers(&transaction)?.0)?;
        if number <= last {
            return Ok(());
        }
        if epoch.is_none() {
            return Err(JournalError::Ahead {
                asked: number,
                last,
            });
        }
        let next = new_epoch()?;
        transaction.execute("UPDATE journal SET epoch = ?1, confirmed = 0", [&next])?;
        transaction.commit()?;
        self.epoch = parsed(&next)?;
        Err(self.other_epoch(epoch))
    }

    fn other_epoch(&self, asked: Option<&Name>) -> JournalError {
        JournalError::OtherEpoch {
            asked: asked.unwrap_or(&self.epoch).clone(),
            actual: self.epoch.clone(),
        }
    }
}

fn open_database(path: &Path) -> Result<Connection, JournalError> {
    let mut database = Connection::open(path)?;
    database.busy_timeout(BUSY_TIMEOUT)?;
    database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    database.pragma_update(None, "synchronous", "FULL")?;
    let version: i64 = database.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if !(0..=DATABASE_VERSION).contains(&version) {
        return Err(JournalError::DatabaseVersion(version));
    }
    if version < DATABASE_VERSION {
        let transaction = database.transaction()?;
        if version == 0 {
            transaction.execute_batch(SCHEMA)?;
            transaction.execute("INSERT INTO journal VALUES (1, ?1, 0, 0)", [new_epoch()?])?;
        }
        if version < 2 {
            transaction.execute_batch(SCHEMA_PERIODS)?;
        }
        if version < 3 {
            transaction.execute_batch(SCHEMA_WINDOWS)?;
        }
        transaction.execute_batch(SCHEMA_FINDINGS)?;
        transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
        transaction.commit()?;
    }
    // Otherwise the damage is found when the valley server asks for a broken page.
    let found: String = database.query_row("PRAGMA quick_check(1)", [], |row| row.get(0))?;
    if found != "ok" {
        return Err(JournalError::Damaged(found));
    }
    Ok(database)
}

const RANDOM: &str = "/dev/urandom";

/// Must differ from all earlier ones, also when the clock is wrong.
fn new_epoch() -> Result<String, JournalError> {
    let mut bytes = [0; 16];
    File::open(RANDOM)
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|source| JournalError::Io {
            path: RANDOM.into(),
            source,
        })?;
    Ok(format!("{:032x}", u128::from_be_bytes(bytes)))
}

/// The last given and the last confirmed number.
fn numbers(transaction: &Transaction<'_>) -> Result<(i64, i64), JournalError> {
    Ok(
        transaction.query_row("SELECT last, confirmed FROM journal", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?,
    )
}

fn oldest(transaction: &Transaction<'_>, last: i64) -> Result<i64, JournalError> {
    let first: Option<i64> =
        transaction.query_row("SELECT min(id) FROM events", [], |row| row.get(0))?;
    Ok(first.unwrap_or(last + 1))
}

/// Notes that a window was asked, and for the present also what was not asked before it.
fn note_window(transaction: &Transaction<'_>, asked: Asked) -> Result<(), JournalError> {
    let (Asked::Present { window, .. } | Asked::Past(window)) = asked;
    let (from, to) = (window.from.unix(), window.to.unix());
    if let Asked::Present { history_s, .. } = asked {
        let oldest = to - i64::from(history_s);
        let until: Option<i64> = transaction
            .query_row("SELECT until_s FROM asked", [], |row| row.get(0))
            .optional()?;
        let since = match until {
            None => from,
            // An earlier question came from a clock that was ahead. The holes known since
            // may be wrong or lost, so everything is asked again.
            Some(until) if until > to + (to - from) => {
                transaction.execute("DELETE FROM skipped", [])?;
                oldest
            }
            Some(until) => (until - LATE_S).max(oldest),
        };
        if since < from {
            add_skipped(transaction, since, from)?;
        }
        transaction.execute("DELETE FROM skipped WHERE to_s <= ?1", [oldest])?;
        transaction.execute("INSERT OR REPLACE INTO asked VALUES (1, ?1)", [to])?;
    }
    let rest: Option<i64> = transaction.query_row(
        "SELECT max(to_s) FROM skipped WHERE from_s >= ?1 AND from_s < ?2",
        [from, to],
        |row| row.get(0),
    )?;
    transaction.execute(
        "DELETE FROM skipped WHERE from_s >= ?1 AND from_s < ?2",
        [from, to],
    )?;
    match rest {
        Some(end) if end > to => add_skipped(transaction, to, end),
        _ => Ok(()),
    }
}

fn add_skipped(transaction: &Transaction<'_>, from: i64, to: i64) -> Result<(), JournalError> {
    transaction.execute(
        "INSERT INTO skipped VALUES (?1, ?2) ON CONFLICT DO UPDATE SET to_s = max(to_s, ?2)",
        [from, to],
    )?;
    Ok(())
}

fn second(unix: i64) -> Result<UtcSecond, JournalError> {
    UtcSecond::from_unix(unix).map_err(|_| JournalError::DatabaseValue(unix.to_string()))
}

/// The latest periods in the order of time, a negative number means all of them.
fn select_periods(database: &Connection, count: i64) -> Result<Vec<Period>, JournalError> {
    let mut query = database.prepare(
        "SELECT boot, clock, since_boot_from_ms, since_boot_to_ms, shown_from, shown_to,
                first_event, last_event
         FROM periods ORDER BY id DESC LIMIT ?1",
    )?;
    let mut rows = query.query([count])?;
    let mut periods = Vec::new();
    while let Some(row) = rows.next()? {
        let clock: String = row.get(1)?;
        let since_boot =
            |column| Ok::<_, JournalError>(Duration::from_millis(unsigned(row.get(column)?)?));
        let shown = |column| {
            let text: Option<String> = row.get(column)?;
            text.as_deref().map(parsed).transpose()
        };
        let events: (Option<i64>, Option<i64>) = (row.get(6)?, row.get(7)?);
        periods.push(Period {
            boot: parsed(&row.get::<_, String>(0)?)?,
            clock: ClockState::ALL
                .into_iter()
                .find(|state| state.to_string() == clock)
                .ok_or(JournalError::DatabaseValue(clock))?,
            since_boot: (since_boot(2)?, since_boot(3)?),
            shown: (shown(4)?, shown(5)?),
            events: match events {
                (Some(first), Some(last)) => Some((unsigned(first)?, unsigned(last)?)),
                _ => None,
            },
        });
    }
    periods.reverse();
    Ok(periods)
}

/// Continues the given period or begins a new one.
fn record_period(
    transaction: &Transaction<'_>,
    continued: Option<i64>,
    read_at: &ReadAt,
) -> Result<i64, JournalError> {
    let since_boot = milliseconds(read_at.since_boot);
    let shown = read_at.shown.map(|time| time.to_string());
    if let Some(id) = continued {
        transaction.execute(
            "UPDATE periods SET since_boot_to_ms = ?1, shown_to = ?2 WHERE id = ?3",
            params![since_boot, shown, id],
        )?;
        return Ok(id);
    }
    transaction.execute(
        "INSERT INTO periods VALUES (NULL, ?1, ?2, ?3, ?3, ?4, ?4, NULL, NULL)",
        params![
            read_at.boot.to_string(),
            read_at.clock.to_string(),
            since_boot,
            shown
        ],
    )?;
    let id = transaction.last_insert_rowid();
    transaction.execute("DELETE FROM periods WHERE id <= ?1", [id - PERIODS_KEPT])?;
    Ok(id)
}

fn milliseconds(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

fn record_one(
    transaction: &Transaction<'_>,
    observation: &Observation,
    trust: &Trust,
    read_at: &ReadAt,
    period: i64,
    id: i64,
) -> Result<Recorded, JournalError> {
    let Measured { value, mut qc } = observation.measured;
    let is_time_known = read_at.clock == ClockState::Trusted
        && observation
            .observed_at
            .is_some_and(|time| trust.covers(time));
    if !is_time_known && matches!(qc, Quality::Ok | Quality::Suspect) {
        qc = Quality::ClockUnknown;
    }
    let since_boot = milliseconds(read_at.since_boot);
    let (source, key, unit) = (
        observation.source.to_string(),
        observation.key.to_string(),
        observation.unit.to_string(),
    );
    let observed_at = observation.observed_at.map(|time| time.to_string());
    if qc == Quality::Ok {
        // The reason may come from a question that was answered before this one.
        let is_suspected = transaction
            .prepare(
                "SELECT 1 FROM findings WHERE source = ?1 AND key = ?2 AND observed_at = ?3
                 LIMIT 1",
            )?
            .exists(params![source, key, observed_at])?;
        if is_suspected {
            qc = Quality::Suspect;
        }
    }
    let table = match (observation.observed_at, read_at.shown) {
        (Some(_), Some(_)) => "events",
        _ => "local_only",
    };
    // The quality is what was known at the first reading, it makes no new measurement.
    let is_known = transaction
        .prepare(&format!(
            "SELECT 1 FROM {table} WHERE source = ?1 AND key = ?2 AND observed_at IS ?3
             AND unit = ?4 AND value IS ?5 LIMIT 1"
        ))?
        .query_row(params![source, key, observed_at, unit, value], |_| Ok(()))
        .optional()?
        .is_some();
    // Without its time a measurement cannot be told from an equal one.
    if is_known && observed_at.is_some() {
        return Ok(Recorded::Repeated);
    }
    let received_at = read_at.shown.map(|time| time.to_string());
    let (Some(_), Some(received)) = (observation.observed_at, read_at.shown) else {
        transaction
            .prepare("INSERT INTO local_only VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?
            .execute(params![
                source,
                key,
                unit,
                observed_at,
                received_at,
                value,
                qc.to_string(),
                period,
                since_boot
            ])?;
        return Ok(Recorded::LocalOnly);
    };
    transaction
        .prepare("INSERT INTO events VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)")?
        .execute(params![
            id,
            source,
            key,
            unit,
            observed_at,
            received_at,
            received.second().unix(),
            value,
            qc.to_string(),
            period,
            since_boot
        ])?;
    Ok(Recorded::New(unsigned(id)?))
}

/// Removes as many of the oldest events as were added, so the file does not grow. What
/// was not confirmed is noted as a loss.
fn make_room(transaction: &Transaction<'_>, added: i64) -> Result<(), JournalError> {
    let (last, confirmed) = numbers(transaction)?;
    let first = oldest(transaction, last)?;
    let end = (first + added).min(last + 1 - ALWAYS_KEPT);
    if end <= first {
        return Ok(());
    }
    let lost = first.max(confirmed + 1);
    if lost < end {
        let received = |id: i64| {
            transaction.query_row(
                "SELECT received_at FROM events WHERE id = ?1",
                [id],
                |row| row.get::<_, String>(0),
            )
        };
        let (from, to) = (received(lost)?, received(end - 1)?);
        let continued = transaction.execute(
            "UPDATE losses SET last = ?1, received_to = ?2 WHERE last = ?3",
            params![end - 1, to, lost - 1],
        )?;
        if continued == 0 {
            transaction.execute(
                "INSERT INTO losses VALUES (?1, ?2, ?3, ?4)",
                params![lost, end - 1, from, to],
            )?;
        }
    }
    transaction.execute("DELETE FROM events WHERE id < ?1", [end])?;
    Ok(())
}

fn sample(row: &Row<'_>) -> Result<Sample, JournalError> {
    let text = |column| row.get::<_, String>(column);
    Ok(Sample {
        id: unsigned(row.get(0)?)?,
        source: parsed(&text(1)?)?,
        key: parsed(&text(2)?)?,
        unit: parsed(&text(3)?)?,
        observed_at: parsed(&text(4)?)?,
        received_at: parsed(&text(5)?)?,
        value: row.get(6)?,
        qc: parsed(&text(7)?)?,
    })
}

fn parsed<T: std::str::FromStr>(text: &str) -> Result<T, JournalError> {
    text.parse()
        .map_err(|_| JournalError::DatabaseValue(text.to_owned()))
}

fn unsigned(number: i64) -> Result<u64, JournalError> {
    u64::try_from(number).map_err(|_| JournalError::DatabaseValue(number.to_string()))
}

/// A number from a request may be larger than any that the database can hold.
fn signed(number: u64) -> Result<i64, JournalError> {
    Ok(i64::try_from(number).unwrap_or(i64::MAX))
}
