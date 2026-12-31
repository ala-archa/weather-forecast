//! Measurements of the station networks that the valley server has received.
//!
//! Every revision is kept for good, as its source has sent it and together with the
//! times of its arrival. What was known at a closed cutoff never changes. Which parts of
//! the time have been asked for is kept as well: silence of a station and a request that
//! was never answered are not the same.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::{Arrival, available_s, next_ready_at};
use crate::domain::{
    Mode, Origin, Quality, Sha256Digest, SourceId, StationSample, StationSeries, TimeError,
    UtcHour, UtcInstant, UtcSecond,
};

const DIRECTORY: &str = "stations";
const DATABASE: &str = "stations.db";
const DATABASE_VERSION: i64 = 2;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

const SCHEMA: &str = "
    CREATE TABLE state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        closed_s INTEGER,
        last_ready TEXT
    ) STRICT;
    INSERT INTO state VALUES (1, NULL, NULL);
    CREATE TABLE series (
        id INTEGER PRIMARY KEY,
        source TEXT NOT NULL,
        station TEXT NOT NULL,
        channel TEXT NOT NULL,
        host TEXT NOT NULL,
        device TEXT NOT NULL,
        field TEXT NOT NULL,
        unit TEXT NOT NULL,
        UNIQUE (source, channel, host, device, field, unit, station)
    ) STRICT;
    CREATE TABLE samples (
        number INTEGER PRIMARY KEY,
        series INTEGER NOT NULL REFERENCES series (id),
        observed_ns INTEGER NOT NULL,
        since_ns INTEGER CHECK (since_ns < observed_ns),
        is_rounded INTEGER NOT NULL,
        value REAL,
        text TEXT,
        message TEXT,
        qc TEXT NOT NULL,
        received_at TEXT NOT NULL,
        ready_at TEXT NOT NULL,
        available_s INTEGER NOT NULL,
        answer TEXT NOT NULL
    ) STRICT;
    CREATE INDEX samples_by_time ON samples (series, observed_ns);
    CREATE TABLE covered (
        source TEXT NOT NULL,
        channel TEXT NOT NULL,
        fields TEXT NOT NULL,
        from_s INTEGER NOT NULL,
        to_s INTEGER NOT NULL CHECK (to_s > from_s),
        PRIMARY KEY (source, channel, fields, from_s)
    ) STRICT;
    CREATE TABLE rereads (
        source TEXT NOT NULL,
        channel TEXT NOT NULL,
        at_s INTEGER NOT NULL,
        PRIMARY KEY (source, channel)
    ) STRICT;
";

#[derive(Debug, Error)]
pub enum StationsError {
    #[error("stations: {0}")]
    Io(#[from] io::Error),
    #[error("stations database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("stations database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("stations database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("{0} mode does not accept {1} data")]
    WrongOrigin(Mode, Origin),
    #[error("answer of a station network is wrong: {0}")]
    Answer(&'static str),
    #[error("{0} measurements that were there before are missing in the answer")]
    Vanished(usize),
    #[error("cutoff {0} is not closed yet, its measurements may still come")]
    CutoffOpen(UtcHour),
    #[error("the time is not known")]
    Clock,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Time `[from, to)`.
pub type Window = (UtcSecond, UtcSecond);

/// Everything that a network has about some fields of a channel within a window.
#[derive(Debug, Clone, PartialEq)]
pub struct StationAnswer {
    pub source: SourceId,
    pub channel: String,
    /// All that were asked for, those without any measurement too. Empty if the network
    /// always gives everything that the channel has.
    pub fields: BTreeSet<String>,
    pub window: Window,
    /// Later measurements of the window may still be on their way, so that part of it
    /// stays a hole.
    pub settled_until: UtcSecond,
    pub series: BTreeMap<StationSeries, Vec<StationSample>>,
    /// The bytes as they came, they have to be stored before.
    pub sha256: Sha256Digest,
    pub received_at: UtcInstant,
}

impl StationAnswer {
    fn asks(&self, field: &str) -> bool {
        self.fields.is_empty() || self.fields.contains(field)
    }
}

/// What an answer has brought.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Taken {
    pub new: usize,
    /// Other contents of a known measurement.
    pub revised: usize,
    /// The network does not have them any more.
    pub withdrawn: usize,
    pub known: usize,
}

/// The last revision of a measurement.
#[derive(Debug, Clone, PartialEq)]
pub struct KnownSample {
    pub sample: StationSample,
    /// Grows with every change that was kept, of any series.
    pub revision: i64,
    /// The bytes in which it has come.
    pub answer: Sha256Digest,
    pub received_at: UtcInstant,
    pub ready_at: UtcInstant,
}

/// In the order of time.
pub type KnownSeries = BTreeMap<StationSeries, Vec<KnownSample>>;

/// Tells the measurements of a series apart: one report may have sums of different
/// lengths that end together.
type Key = (UtcInstant, Option<UtcInstant>);

/// Known measurements that an answer lacks.
pub type Gone = BTreeSet<(StationSeries, Key)>;

/// Every thread that needs it opens its own one.
#[derive(Debug)]
pub struct Stations {
    database: Connection,
    mode: Mode,
}

impl Stations {
    pub fn open(root: &Path, mode: Mode) -> Result<Self, StationsError> {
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
            _ => return Err(StationsError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database, mode })
    }

    /// Whether an answer differs from what is kept, so that its bytes are worth storing.
    pub fn is_news(&self, answer: &StationAnswer) -> Result<bool, StationsError> {
        let changes = Changes::find(&self.database, answer)?;
        Ok(!changes.samples.is_empty() || !changes.vanished.is_empty())
    }

    /// Known measurements that the answer lacks, to be compared with another answer.
    pub fn missing_in(&self, answer: &StationAnswer) -> Result<Gone, StationsError> {
        Ok(Changes::find(&self.database, answer)?.gone())
    }

    /// Keeps the measurements of an answer and marks its window as covered, both or
    /// nothing. A repeated measurement keeps its times.
    ///
    /// Known measurements that the answer lacks make it incomplete, unless another
    /// answer lacked each of them as well. Then they are withdrawn.
    ///
    /// The clock is asked when nobody else can write: a cutoff is closed either before
    /// the measurements get their time or after they are kept.
    pub fn accept(
        &mut self,
        origin: Origin,
        answer: &StationAnswer,
        lacked_before: &Gone,
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Taken, StationsError> {
        if !self.mode.accepts(origin) {
            return Err(StationsError::WrongOrigin(self.mode, origin));
        }
        check(answer)?;
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let ready_at = ready_at(
            &transaction,
            now().ok_or(StationsError::Clock)?,
            answer.received_at,
        )?;
        let changes = Changes::find(&transaction, answer)?;
        let unconfirmed = changes.gone().difference(lacked_before).count();
        if unconfirmed > 0 {
            return Err(StationsError::Vanished(unconfirmed));
        }
        let mut taken = Taken {
            withdrawn: changes.vanished.len(),
            known: changes.known,
            ..Taken::default()
        };
        for (series, sample, is_revision) in &changes.samples {
            insert(&transaction, series, sample, answer, ready_at)?;
            if *is_revision {
                taken.revised += 1;
            } else {
                taken.new += 1;
            }
        }
        for (series, sample) in &changes.vanished {
            insert(&transaction, series, sample, answer, ready_at)?;
        }
        if !changes.samples.is_empty() || !changes.vanished.is_empty() {
            transaction.execute("UPDATE state SET last_ready = ?1", [ready_at.to_string()])?;
        }
        cover(&transaction, answer)?;
        transaction.commit()?;
        Ok(taken)
    }

    /// Closes a cutoff: nothing accepted later becomes available before its end.
    pub fn close(&self, cutoff: UtcHour) -> Result<(), StationsError> {
        self.database.execute(
            "UPDATE state SET closed_s = ?1 WHERE closed_s IS NULL OR closed_s < ?1",
            [cutoff.start().unix()],
        )?;
        Ok(())
    }

    /// Measurements made from `from` to `to`, both included, that were available at a
    /// closed cutoff: the last revision of each whatever its quality. The answer is
    /// always the same. None was made after the cutoff, an answer is received only when
    /// its window is over.
    pub fn known_at(
        &self,
        cutoff: UtcHour,
        source: &SourceId,
        (from, to): (UtcInstant, UtcInstant),
    ) -> Result<KnownSeries, StationsError> {
        let limit = cutoff.start();
        let closed: Option<i64> =
            self.database
                .query_row("SELECT closed_s FROM state", [], |row| row.get(0))?;
        if closed < Some(limit.unix()) {
            return Err(StationsError::CutoffOpen(cutoff));
        }
        let times = (from.unix_nanos()?, to.unix_nanos()?);
        last_revisions(&self.database, source, None, times, limit.unix())
    }

    /// Measurements that are here by now. Only for a loader that has to show what it has
    /// got: the next moment the answer is another one.
    pub fn loaded(&self, source: &SourceId, window: Window) -> Result<KnownSeries, StationsError> {
        last_revisions(&self.database, source, None, bounds(window)?, i64::MAX)
    }

    /// Parts of a window that no complete answer has covered yet, in the order of time.
    pub fn holes(
        &self,
        source: &SourceId,
        channel: &str,
        fields: &BTreeSet<String>,
        (from, to): Window,
    ) -> Result<Vec<Window>, StationsError> {
        let mut query = self.database.prepare(
            "SELECT from_s, to_s FROM covered
             WHERE source = ?1 AND channel = ?2 AND fields = ?3 AND to_s > ?4 AND from_s < ?5
             ORDER BY from_s",
        )?;
        let mut rows = query.query(params![
            source.to_string(),
            channel,
            joined(fields),
            from.unix(),
            to.unix()
        ])?;
        let mut holes = Vec::new();
        let mut next = from;
        while let Some(row) = rows.next()? {
            let start = UtcSecond::from_unix(row.get(0)?)?;
            if start > next {
                holes.push((next, start));
            }
            next = UtcSecond::from_unix(row.get(1)?)?;
        }
        if next < to {
            holes.push((next, to));
        }
        Ok(holes)
    }

    /// When a channel was last read again much further back than usual.
    pub fn reread_at(
        &self,
        source: &SourceId,
        channel: &str,
    ) -> Result<Option<UtcSecond>, StationsError> {
        let at: Option<i64> = self
            .database
            .query_row(
                "SELECT at_s FROM rereads WHERE source = ?1 AND channel = ?2",
                params![source.to_string(), channel],
                |row| row.get(0),
            )
            .optional()?;
        Ok(at.map(UtcSecond::from_unix).transpose()?)
    }

    pub fn note_reread(
        &self,
        source: &SourceId,
        channel: &str,
        at: UtcSecond,
    ) -> Result<(), StationsError> {
        self.database.execute(
            "INSERT OR REPLACE INTO rereads VALUES (?1, ?2, ?3)",
            params![source.to_string(), channel, at.unix()],
        )?;
        Ok(())
    }

    /// Where the covered time begins.
    pub fn covered_from(
        &self,
        source: &SourceId,
        channel: &str,
        fields: &BTreeSet<String>,
    ) -> Result<Option<UtcSecond>, StationsError> {
        let first: Option<i64> = self.database.query_row(
            "SELECT min(from_s) FROM covered WHERE source = ?1 AND channel = ?2 AND fields = ?3",
            params![source.to_string(), channel, joined(fields)],
            |row| row.get(0),
        )?;
        Ok(first.map(UtcSecond::from_unix).transpose()?)
    }
}

/// How an answer differs from the last revisions.
#[derive(Default)]
struct Changes {
    /// With whether the measurement was known.
    samples: Vec<(StationSeries, StationSample, bool)>,
    /// Gaps in place of the measurements that are gone.
    vanished: Vec<(StationSeries, StationSample)>,
    known: usize,
}

impl Changes {
    fn find(database: &Connection, answer: &StationAnswer) -> Result<Self, StationsError> {
        let mut kept = last_revisions(
            database,
            &answer.source,
            Some(&answer.channel),
            bounds(answer.window)?,
            i64::MAX,
        )?;
        let mut changes = Self::default();
        for (series, samples) in &answer.series {
            let kept = kept.remove(series).unwrap_or_default();
            let mut left: BTreeMap<_, _> = kept
                .into_iter()
                .map(|one| (key(&one.sample), one.sample))
                .collect();
            for sample in samples {
                match left.remove(&key(sample)) {
                    Some(old) if is_same(&old, sample) => {
                        changes.known += 1;
                    }
                    old => {
                        let change = (series.clone(), sample.clone(), old.is_some());
                        changes.samples.push(change);
                    }
                }
            }
            changes.withdraw(series, left.into_values());
        }
        for (series, samples) in kept {
            if answer.asks(&series.field) {
                changes.withdraw(&series, samples.into_iter().map(|one| one.sample));
            }
        }
        // Exact times cannot be found among rounded ones.
        if answer.series.values().flatten().any(|one| one.is_rounded) {
            changes.vanished.clear();
        }
        Ok(changes)
    }

    fn gone(&self) -> Gone {
        let vanished = self.vanished.iter();
        vanished
            .map(|(series, gap)| (series.clone(), key(gap)))
            .collect()
    }

    fn withdraw(&mut self, series: &StationSeries, left: impl Iterator<Item = StationSample>) {
        for sample in left.filter(|one| one.qc != Quality::Missing) {
            let gap = StationSample {
                value: None,
                text: None,
                qc: Quality::Missing,
                ..sample
            };
            self.vanished.push((series.clone(), gap));
        }
    }
}

fn key(sample: &StationSample) -> Key {
    (sample.observed_at, sample.since)
}

/// The name of the message does not count: a corrected report numbers its parts anew.
fn is_same(old: &StationSample, new: &StationSample) -> bool {
    (old.value, &old.text, old.qc) == (new.value, &new.text, new.qc)
}

/// Refuses what would spoil the history.
fn check(answer: &StationAnswer) -> Result<(), StationsError> {
    let (from, to) = answer.window;
    let inside = UtcInstant::from(from)..UtcInstant::from(to);
    let fits = |one: &StationSample| match one.qc {
        Quality::Ok => {
            one.value.is_none_or(f64::is_finite) && (one.value.is_some() || one.text.is_some())
        }
        Quality::Missing | Quality::Invalid => one.value.is_none() && one.text.is_none(),
        Quality::Suspect | Quality::ClockUnknown => false,
    };
    let has_length = |one: &StationSample| one.since.is_none_or(|since| since < one.observed_at);
    let is_foreign = |series: &StationSeries| {
        series.source != answer.source
            || series.channel != answer.channel
            || !answer.asks(&series.field)
    };
    let problem = if from >= to {
        "the window is empty"
    } else if UtcInstant::from(to) > answer.received_at {
        "the window was not over yet"
    } else if answer.series.keys().any(is_foreign) {
        "a series was not asked for"
    } else if answer
        .series
        .values()
        .any(|samples| !samples.is_sorted_by(|one, next| key(one) < key(next)))
    {
        "times are repeated or out of order"
    } else if !answer.series.values().flatten().all(fits) {
        "a value does not fit its quality"
    } else if !answer.series.values().flatten().all(has_length) {
        "a measurement ends before it begins"
    } else if !answer
        .series
        .values()
        .flatten()
        .all(|one| inside.contains(&one.observed_at))
    {
        "a time is outside of the window"
    } else {
        return Ok(());
    };
    Err(StationsError::Answer(problem))
}

fn ready_at(
    transaction: &Transaction<'_>,
    now: UtcInstant,
    received_at: UtcInstant,
) -> Result<UtcInstant, StationsError> {
    let (closed, last): (Option<i64>, Option<String>) =
        transaction.query_row("SELECT closed_s, last_ready FROM state", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let closed = closed
        .map(|unix| UtcSecond::from_unix(unix).and_then(UtcHour::try_from))
        .transpose()?;
    let last = last.as_deref().map(parsed).transpose()?;
    let arrival = Arrival {
        received_at,
        stored_at: now,
    };
    Ok(next_ready_at(arrival, last, closed)?)
}

/// The first and the last nanosecond.
fn bounds((from, to): Window) -> Result<(i64, i64), StationsError> {
    let from = UtcInstant::from(from).unix_nanos()?;
    Ok((from, UtcInstant::from(to).unix_nanos()? - 1))
}

fn last_revisions(
    database: &Connection,
    source: &SourceId,
    channel: Option<&str>,
    (first_ns, last_ns): (i64, i64),
    limit_s: i64,
) -> Result<KnownSeries, StationsError> {
    let mut found = KnownSeries::new();
    let mut all_series = database.prepare(
        "SELECT * FROM series WHERE source = ?1 AND (?2 IS NULL OR channel = ?2) ORDER BY id",
    )?;
    let mut samples = database.prepare(
        "SELECT * FROM samples
         WHERE series = ?1 AND observed_ns BETWEEN ?2 AND ?3 AND available_s <= ?4
         ORDER BY observed_ns, since_ns, number",
    )?;
    let mut series_rows = all_series.query(params![source.to_string(), channel])?;
    while let Some(row) = series_rows.next()? {
        let series = StationSeries {
            source: source.clone(),
            station: row.get("station")?,
            channel: row.get("channel")?,
            host: row.get("host")?,
            device: row.get("device")?,
            field: row.get("field")?,
            unit: row.get("unit")?,
        };
        let id: i64 = row.get("id")?;
        let mut rows = samples.query(params![id, first_ns, last_ns, limit_s])?;
        let mut last: Vec<KnownSample> = Vec::new();
        while let Some(row) = rows.next()? {
            let one = known_sample(row)?;
            match last.last_mut() {
                Some(kept) if key(&kept.sample) == key(&one.sample) => *kept = one,
                _ => last.push(one),
            }
        }
        if !last.is_empty() {
            found.insert(series, last);
        }
    }
    Ok(found)
}

fn known_sample(row: &Row<'_>) -> Result<KnownSample, StationsError> {
    let text = |column: &str| row.get::<_, String>(column);
    let since: Option<i64> = row.get("since_ns")?;
    Ok(KnownSample {
        sample: StationSample {
            observed_at: UtcInstant::from_unix_nanos(row.get("observed_ns")?)?,
            since: since.map(UtcInstant::from_unix_nanos).transpose()?,
            is_rounded: row.get("is_rounded")?,
            value: row.get("value")?,
            text: row.get("text")?,
            message: row.get("message")?,
            qc: parsed(&text("qc")?)?,
        },
        revision: row.get("number")?,
        answer: parsed(&text("answer")?)?,
        received_at: parsed(&text("received_at")?)?,
        ready_at: parsed(&text("ready_at")?)?,
    })
}

fn insert(
    transaction: &Transaction<'_>,
    series: &StationSeries,
    sample: &StationSample,
    answer: &StationAnswer,
    ready_at: UtcInstant,
) -> Result<(), StationsError> {
    transaction
        .prepare(
            "INSERT INTO samples
             VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        )?
        .execute(params![
            series_id(transaction, series)?,
            sample.observed_at.unix_nanos()?,
            sample.since.map(UtcInstant::unix_nanos).transpose()?,
            sample.is_rounded,
            sample.value,
            sample.text,
            sample.message,
            sample.qc.to_string(),
            answer.received_at.to_string(),
            ready_at.to_string(),
            available_s(ready_at),
            answer.sha256.to_string()
        ])?;
    Ok(())
}

fn series_id(transaction: &Transaction<'_>, series: &StationSeries) -> Result<i64, StationsError> {
    let source = series.source.to_string();
    let key = params![
        source,
        series.station,
        series.channel,
        series.host,
        series.device,
        series.field,
        series.unit
    ];
    let known = transaction
        .prepare(
            "SELECT id FROM series WHERE source = ?1 AND station = ?2 AND channel = ?3
                 AND host = ?4 AND device = ?5 AND field = ?6 AND unit = ?7",
        )?
        .query_row(key, |row| row.get(0))
        .optional()?;
    if let Some(id) = known {
        return Ok(id);
    }
    transaction.execute(
        "INSERT INTO series VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        key,
    )?;
    Ok(transaction.last_insert_rowid())
}

/// Joins the settled part of the window with the covered ones that it touches.
fn cover(transaction: &Transaction<'_>, answer: &StationAnswer) -> Result<(), StationsError> {
    let source = answer.source.to_string();
    let fields = joined(&answer.fields);
    let from = answer.window.0.unix();
    let to = answer.window.1.min(answer.settled_until).unix();
    if to <= from {
        return Ok(());
    }
    let (first, last): (Option<i64>, Option<i64>) = transaction.query_row(
        "SELECT min(from_s), max(to_s) FROM covered
         WHERE source = ?1 AND channel = ?2 AND fields = ?3 AND to_s >= ?4 AND from_s <= ?5",
        params![source, answer.channel, fields, from, to],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    transaction.execute(
        "DELETE FROM covered
         WHERE source = ?1 AND channel = ?2 AND fields = ?3 AND to_s >= ?4 AND from_s <= ?5",
        params![source, answer.channel, fields, from, to],
    )?;
    transaction.execute(
        "INSERT INTO covered VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            source,
            answer.channel,
            fields,
            first.map_or(from, |first| first.min(from)),
            last.map_or(to, |last| last.max(to))
        ],
    )?;
    Ok(())
}

/// The same fields always give the same text.
fn joined(fields: &BTreeSet<String>) -> String {
    let fields: Vec<_> = fields.iter().map(String::as_str).collect();
    fields.join(",")
}

fn parsed<T: std::str::FromStr>(text: &str) -> Result<T, StationsError> {
    text.parse()
        .map_err(|_| StationsError::DatabaseValue(text.to_owned()))
}

#[cfg(test)]
mod tests;
