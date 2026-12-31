//! Fields of the weather models that the valley server has received.
//!
//! Every revision is kept for good together with the times of its arrival. What was
//! known at a closed cutoff never changes, however late a correction comes.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde::de::DeserializeOwned;
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::{Admission, Arrival, next_ready_at};
use crate::domain::{
    FieldKey, FieldRecord, Geometry, Interval, Mode, Origin, Sha256Digest, SourceId, Statistic,
    TimeError, Timing, UtcHour, UtcInstant, UtcSecond, is_name,
};

const DIRECTORY: &str = "catalog";
const DATABASE: &str = "catalog.db";
const DATABASE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const NAME_MAX_LEN: usize = 80;
/// Fields without members. NULL would be different from itself in the key.
const NO_MEMBER: i64 = -1;

const SCHEMA: &str = "
    CREATE TABLE state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        closed_s INTEGER,
        last_ready TEXT
    ) STRICT;
    INSERT INTO state VALUES (1, NULL, NULL);
    CREATE TABLE geometries (
        id TEXT PRIMARY KEY,
        place TEXT NOT NULL,
        contents TEXT NOT NULL
    ) STRICT;
    CREATE TABLE fields (
        source TEXT NOT NULL,
        run_s INTEGER NOT NULL,
        access TEXT NOT NULL,
        grid TEXT NOT NULL,
        place TEXT NOT NULL,
        member INTEGER NOT NULL,
        variable TEXT NOT NULL,
        level TEXT NOT NULL,
        start_s INTEGER NOT NULL,
        end_s INTEGER NOT NULL,
        statistic TEXT NOT NULL,
        revision INTEGER NOT NULL,
        geometry TEXT NOT NULL,
        unit TEXT NOT NULL,
        model_version TEXT,
        parser TEXT NOT NULL,
        uri TEXT NOT NULL,
        published_at TEXT,
        first_seen TEXT NOT NULL,
        received_at TEXT NOT NULL,
        decoded_at TEXT NOT NULL,
        ready_at TEXT NOT NULL,
        available_s INTEGER NOT NULL,
        sha256 TEXT NOT NULL,
        bytes INTEGER NOT NULL,
        rejection TEXT,
        PRIMARY KEY (source, run_s, access, grid, place, member, variable, level,
            start_s, end_s, statistic, revision)
    ) STRICT, WITHOUT ROWID;
";

#[derive(Debug, Error)]
pub enum CatalogError {
    #[error("catalog: {0}")]
    Io(#[from] io::Error),
    #[error("catalog database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("catalog database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("catalog database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("{0} mode does not accept {1} data")]
    WrongOrigin(Mode, Origin),
    #[error("description of a field is wrong: {0}")]
    Field(&'static str),
    #[error("geometry {0} is not in the catalog")]
    UnknownGeometry(Sha256Digest),
    #[error("cutoff {0} is not closed yet, its fields may still come")]
    CutoffOpen(UtcHour),
    #[error("the time is not known")]
    Clock,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Revision of a field that was available at a cutoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Available {
    pub record: FieldRecord,
    pub revision: u32,
    pub ready_at: UtcInstant,
}

/// Every thread that needs it opens its own one.
#[derive(Debug)]
pub struct Catalog {
    database: Connection,
    mode: Mode,
}

impl Catalog {
    pub fn open(root: &Path, mode: Mode) -> Result<Self, CatalogError> {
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
            _ => return Err(CatalogError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database, mode })
    }

    /// Keeps a geometry, fields may refer to it from now on.
    pub fn put_geometry(&self, geometry: &Geometry) -> Result<Sha256Digest, CatalogError> {
        let id = geometry.id();
        self.database.execute(
            "INSERT INTO geometries VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            params![
                id.to_string(),
                geometry.place().to_string(),
                coded(geometry)?
            ],
        )?;
        Ok(id)
    }

    pub fn geometry(&self, id: Sha256Digest) -> Result<Geometry, CatalogError> {
        let contents: Option<String> = self
            .database
            .query_row(
                "SELECT contents FROM geometries WHERE id = ?1",
                [id.to_string()],
                |row| row.get(0),
            )
            .optional()?;
        let contents = contents.ok_or(CatalogError::UnknownGeometry(id))?;
        let geometry: Geometry = decoded(&contents)?;
        if geometry.id() == id {
            Ok(geometry)
        } else {
            Err(CatalogError::DatabaseValue(format!("geometry {id}")))
        }
    }

    /// Geometry of the latest run whose fields the same code has read on this grid.
    /// Another version of the grid never gives one.
    pub fn last_geometry(
        &self,
        source: &SourceId,
        grid: &str,
        parser: &str,
    ) -> Result<Option<Geometry>, CatalogError> {
        let id: Option<String> = self
            .database
            .query_row(
                "SELECT geometry FROM fields
                 WHERE source = ?1 AND grid = ?2 AND parser = ?3
                 ORDER BY run_s DESC LIMIT 1",
                [&source.to_string(), grid, parser],
                |row| row.get(0),
            )
            .optional()?;
        id.map(|id| self.geometry(parsed(&id)?)).transpose()
    }

    /// Registers fields whose bytes are already stored, all of them or none.
    ///
    /// Other contents under a known key become its next revision. Contents that any
    /// revision has had are a late repeat, they change neither the order nor the times.
    ///
    /// The clock is asked when nobody else can write: a cutoff is closed either before
    /// the fields get their time or after they are kept.
    pub fn admit(
        &mut self,
        origin: Origin,
        records: &[FieldRecord],
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Vec<Admission>, CatalogError> {
        if !self.mode.accepts(origin) {
            return Err(CatalogError::WrongOrigin(self.mode, origin));
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now().ok_or(CatalogError::Clock)?;
        let mut admissions = Vec::with_capacity(records.len());
        for record in records {
            check(record, now)?;
            check_geometry(&transaction, record)?;
            admissions.push(admit_one(&transaction, record, now)?);
        }
        transaction.commit()?;
        Ok(admissions)
    }

    /// Closes a cutoff: nothing admitted later becomes available before its end.
    pub fn close(&self, cutoff: UtcHour) -> Result<(), CatalogError> {
        self.database.execute(
            "UPDATE state SET closed_s = ?1 WHERE closed_s IS NULL OR closed_s < ?1",
            [cutoff.start().unix()],
        )?;
        Ok(())
    }

    /// Fields of the runs that were available at a closed cutoff, in the order of the
    /// key. It is the last revision of each even when that one is rejected, an earlier
    /// one is not used in its place. The answer is always the same.
    pub fn known_at(
        &self,
        cutoff: UtcHour,
        source: &SourceId,
        (first_run, last_run): (UtcSecond, UtcSecond),
    ) -> Result<Vec<Available>, CatalogError> {
        let limit = cutoff.start().unix();
        let closed: Option<i64> =
            self.database
                .query_row("SELECT closed_s FROM state", [], |row| row.get(0))?;
        if closed < Some(limit) {
            return Err(CatalogError::CutoffOpen(cutoff));
        }
        self.last_revisions(source, (first_run, last_run), limit)
    }

    /// Fields of a run that are here by now, in their last revisions. Only for a loader
    /// that has to know what is left to load: the next moment the answer is another one.
    pub fn loaded(
        &self,
        source: &SourceId,
        run: UtcSecond,
    ) -> Result<Vec<Available>, CatalogError> {
        self.last_revisions(source, (run, run), i64::MAX)
    }

    fn last_revisions(
        &self,
        source: &SourceId,
        (first_run, last_run): (UtcSecond, UtcSecond),
        limit: i64,
    ) -> Result<Vec<Available>, CatalogError> {
        let mut query = self.database.prepare(
            "SELECT * FROM fields
             WHERE source = ?1 AND run_s BETWEEN ?2 AND ?3 AND available_s <= ?4
             ORDER BY source, run_s, access, grid, place, member, variable, level,
                 start_s, end_s, statistic, revision",
        )?;
        let mut rows = query.query(params![
            source.to_string(),
            first_run.unix(),
            last_run.unix(),
            limit
        ])?;
        let mut found: Vec<Available> = Vec::new();
        while let Some(row) = rows.next()? {
            let one = available(row)?;
            match found.last_mut() {
                Some(last) if last.record.key == one.record.key => *last = one,
                _ => found.push(one),
            }
        }
        Ok(found)
    }
}

/// Refuses what no source can have sent.
fn check(record: &FieldRecord, now: UtcInstant) -> Result<(), CatalogError> {
    let key = &record.key;
    let start = match key.timing {
        Timing::Instant(time) => time,
        Timing::Over(interval, _) => interval.start(),
    };
    let is_named = |text: &str| is_name(text, NAME_MAX_LEN, b"_.-:");
    let problem = if ![&key.grid, &key.variable, &record.parser]
        .into_iter()
        .all(|text| is_named(text))
    {
        "a name is not valid"
    } else if UtcInstant::from(key.run) > record.received_at {
        "the run is in the future"
    } else if start < key.run {
        "the time is before the run"
    } else if record.first_seen > record.received_at
        || record.received_at > record.decoded_at
        || record.decoded_at > now
    {
        "times of the arrival are out of order"
    } else {
        return Ok(());
    };
    Err(CatalogError::Field(problem))
}

fn check_geometry(transaction: &Transaction<'_>, record: &FieldRecord) -> Result<(), CatalogError> {
    let place: Option<String> = transaction
        .prepare("SELECT place FROM geometries WHERE id = ?1")?
        .query_row([record.geometry.to_string()], |row| row.get(0))
        .optional()?;
    match place {
        None => Err(CatalogError::UnknownGeometry(record.geometry)),
        Some(place) if place == record.key.place.to_string() => Ok(()),
        Some(_) => Err(CatalogError::Field("the geometry has other nodes")),
    }
}

fn admit_one(
    transaction: &Transaction<'_>,
    record: &FieldRecord,
    now: UtcInstant,
) -> Result<Admission, CatalogError> {
    let known = revisions(transaction, &record.key)?;
    if let Some(same) = known.iter().find(|one| holds(&one.record, record)) {
        return Ok(Admission::Repeated(same.revision));
    }
    let revision = known.last().map_or(0, |last| last.revision) + 1;
    let (closed, last): (Option<i64>, Option<String>) =
        transaction.query_row("SELECT closed_s, last_ready FROM state", [], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    let arrival = Arrival {
        received_at: record.received_at,
        stored_at: now,
    };
    let closed = closed
        .map(|unix| UtcSecond::from_unix(unix).and_then(UtcHour::try_from))
        .transpose()?;
    let last = last.as_deref().map(parsed).transpose()?;
    let ready_at = next_ready_at(arrival, last, closed)?;
    insert(transaction, record, revision, ready_at)?;
    transaction.execute("UPDATE state SET last_ready = ?1", [ready_at.to_string()])?;
    Ok(Admission::New(revision))
}

/// Whether both mean the same, however and whenever they came.
fn holds(kept: &FieldRecord, record: &FieldRecord) -> bool {
    kept.sha256 == record.sha256
        && kept.geometry == record.geometry
        && kept.unit == record.unit
        && kept.model_version == record.model_version
        && kept.parser == record.parser
        && kept.rejection == record.rejection
}

fn revisions(
    transaction: &Transaction<'_>,
    key: &FieldKey,
) -> Result<Vec<Available>, CatalogError> {
    let (start, end, statistic) = times(key.timing);
    let mut query = transaction.prepare(
        "SELECT * FROM fields
         WHERE source = ?1 AND run_s = ?2 AND access = ?3 AND grid = ?4 AND place = ?5
             AND member = ?6 AND variable = ?7 AND level = ?8 AND start_s = ?9
             AND end_s = ?10 AND statistic = ?11
         ORDER BY revision",
    )?;
    let mut rows = query.query(params![
        key.source.to_string(),
        key.run.unix(),
        coded(&key.access)?,
        key.grid,
        key.place.to_string(),
        key.member.map_or(NO_MEMBER, i64::from),
        key.variable,
        coded(&key.level)?,
        start.unix(),
        end.unix(),
        coded(&statistic)?,
    ])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        found.push(available(row)?);
    }
    Ok(found)
}

fn insert(
    transaction: &Transaction<'_>,
    record: &FieldRecord,
    revision: u32,
    ready_at: UtcInstant,
) -> Result<(), CatalogError> {
    let key = &record.key;
    let (start, end, statistic) = times(key.timing);
    let ready = ready_at.second();
    // Compared only with whole hours.
    let available_s = ready.unix() + i64::from(ready_at > ready.into());
    let bytes =
        i64::try_from(record.bytes).map_err(|_| CatalogError::Field("the size is too large"))?;
    transaction
        .prepare(
            "INSERT INTO fields VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                 ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26)",
        )?
        .execute(params![
            key.source.to_string(),
            key.run.unix(),
            coded(&key.access)?,
            key.grid,
            key.place.to_string(),
            key.member.map_or(NO_MEMBER, i64::from),
            key.variable,
            coded(&key.level)?,
            start.unix(),
            end.unix(),
            coded(&statistic)?,
            revision,
            record.geometry.to_string(),
            record.unit.to_string(),
            record.model_version,
            record.parser,
            record.uri,
            record.published_at.map(|time| time.to_string()),
            record.first_seen.to_string(),
            record.received_at.to_string(),
            record.decoded_at.to_string(),
            ready_at.to_string(),
            available_s,
            record.sha256.to_string(),
            bytes,
            record.rejection,
        ])?;
    Ok(())
}

/// A momentary value ends when it starts and has no statistic.
fn times(timing: Timing) -> (UtcSecond, UtcSecond, Option<Statistic>) {
    match timing {
        Timing::Instant(time) => (time, time, None),
        Timing::Over(interval, statistic) => (interval.start(), interval.end(), Some(statistic)),
    }
}

fn available(row: &Row<'_>) -> Result<Available, CatalogError> {
    let second = |column: &str| -> Result<UtcSecond, CatalogError> {
        Ok(UtcSecond::from_unix(row.get(column)?)?)
    };
    let (start, end) = (second("start_s")?, second("end_s")?);
    let member: i64 = row.get("member")?;
    let published_at: Option<String> = row.get("published_at")?;
    let key = FieldKey {
        source: text(row, "source")?,
        access: json(row, "access")?,
        grid: row.get("grid")?,
        place: text(row, "place")?,
        run: second("run_s")?,
        member: (member != NO_MEMBER)
            .then(|| u16::try_from(member))
            .transpose()
            .map_err(|_| CatalogError::DatabaseValue(member.to_string()))?,
        variable: row.get("variable")?,
        level: json(row, "level")?,
        timing: match json(row, "statistic")? {
            None => Timing::Instant(start),
            Some(statistic) => Timing::Over(Interval::new(start, end)?, statistic),
        },
    };
    let record = FieldRecord {
        key,
        geometry: text(row, "geometry")?,
        unit: text(row, "unit")?,
        model_version: row.get("model_version")?,
        parser: row.get("parser")?,
        uri: row.get("uri")?,
        published_at: published_at.as_deref().map(parsed).transpose()?,
        first_seen: text(row, "first_seen")?,
        received_at: text(row, "received_at")?,
        decoded_at: text(row, "decoded_at")?,
        sha256: text(row, "sha256")?,
        bytes: u64::try_from(row.get::<_, i64>("bytes")?)
            .map_err(|_| CatalogError::DatabaseValue("negative size".to_owned()))?,
        rejection: row.get("rejection")?,
    };
    Ok(Available {
        record,
        revision: row.get("revision")?,
        ready_at: text(row, "ready_at")?,
    })
}

fn text<T: std::str::FromStr>(row: &Row<'_>, column: &str) -> Result<T, CatalogError> {
    parsed(&row.get::<_, String>(column)?)
}

fn parsed<T: std::str::FromStr>(text: &str) -> Result<T, CatalogError> {
    text.parse()
        .map_err(|_| CatalogError::DatabaseValue(text.to_owned()))
}

fn json<T: DeserializeOwned>(row: &Row<'_>, column: &str) -> Result<T, CatalogError> {
    decoded(&row.get::<_, String>(column)?)
}

fn decoded<T: DeserializeOwned>(text: &str) -> Result<T, CatalogError> {
    serde_json::from_str(text).map_err(|_| CatalogError::DatabaseValue(text.to_owned()))
}

fn coded<T: Serialize>(value: &T) -> Result<String, CatalogError> {
    serde_json::to_string(value).map_err(|error| CatalogError::DatabaseValue(error.to_string()))
}

#[cfg(test)]
mod tests;
