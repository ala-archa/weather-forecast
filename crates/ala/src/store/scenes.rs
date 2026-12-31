//! Satellite pictures that the valley server has received.
//!
//! Every version is kept for good together with the times of its arrival. What was
//! known at a closed cutoff never changes, however late another version comes.

use std::marker::PhantomData;
use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, TransactionBehavior, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::{Admission, Arrival, available_s, next_ready_at};
use super::schema;
use crate::domain::{
    Mode, Origin, Sha256Digest, TimeError, UtcHour, UtcInstant, UtcSecond, last_versions,
};
use crate::geo::Frame;

const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

const SCHEMA: &str = "
    CREATE TABLE state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        closed_s INTEGER,
        last_ready TEXT
    ) STRICT;
    INSERT INTO state VALUES (1, NULL, NULL);
    CREATE TABLE scenes (
        number INTEGER PRIMARY KEY,
        tile TEXT NOT NULL,
        datatake TEXT NOT NULL,
        acquired_s INTEGER NOT NULL,
        record TEXT NOT NULL,
        ready_at TEXT NOT NULL,
        available_s INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX scenes_by_time ON scenes (acquired_s);
    CREATE INDEX scenes_by_picture ON scenes (tile, datatake);
";

#[derive(Debug, Error)]
pub enum SceneError {
    #[error("scenes: {0}")]
    Io(#[from] io::Error),
    #[error("scene database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("scene database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("scene database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("{0} mode does not accept {1} data")]
    WrongOrigin(Mode, Origin),
    #[error("description of a scene is wrong: {0}")]
    Scene(&'static str),
    #[error("cutoff {0} is not closed yet, its scenes may still come")]
    CutoffOpen(UtcHour),
    #[error("the time is not known")]
    Clock,
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// What a satellite has sent, in the version of the provider. Every kind has a journal of
/// its own, the rules of time are the same.
pub trait Picture: Serialize + DeserializeOwned {
    /// Name of the journal.
    const JOURNAL: &'static str;

    /// Both are the same for all versions of one picture.
    fn identity(&self) -> (String, String);
    fn acquired_at(&self) -> UtcInstant;
    /// When the provider has made this version.
    fn generated_at(&self) -> UtcInstant;
    fn received_at(&self) -> UtcInstant;
    /// Whether both mean the same, however and whenever they came.
    fn holds(&self, other: &Self) -> bool;
    fn check(&self, now: UtcInstant) -> Result<(), SceneError>;
}

/// Version of a picture, its pixels are an object with the digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    /// Square of the satellite grid.
    pub tile: String,
    /// The same for all versions of one flight over.
    pub datatake: String,
    /// When the sensing of this strip of the flight began, in the words of the provider.
    /// Two strips may share a tile and each shows its own part. The first records do not
    /// have it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip: Option<String>,
    /// Name of this version in the catalog of the provider.
    pub id: String,
    pub platform: String,
    pub baseline: String,
    pub acquired_at: UtcInstant,
    /// When the provider has made this version.
    pub generated_at: UtcInstant,
    /// Last change in the catalog of the provider. It does not tell that the file is ready.
    pub updated_at: UtcInstant,
    pub uri: String,
    pub etag: Option<String>,
    /// Place of the kept pixels.
    pub frame: Frame,
    pub parser: String,
    pub first_seen: UtcInstant,
    pub received_at: UtcInstant,
    pub decoded_at: UtcInstant,
    pub sha256: Sha256Digest,
    /// Why it must not be used.
    pub rejection: Option<String>,
}

impl Picture for Scene {
    const JOURNAL: &'static str = "scenes";

    fn identity(&self) -> (String, String) {
        let flight = match &self.strip {
            Some(strip) => format!("{} {strip}", self.datatake),
            None => self.datatake.clone(),
        };
        (self.tile.clone(), flight)
    }

    fn acquired_at(&self) -> UtcInstant {
        self.acquired_at
    }

    fn generated_at(&self) -> UtcInstant {
        self.generated_at
    }

    fn received_at(&self) -> UtcInstant {
        self.received_at
    }

    fn holds(&self, other: &Self) -> bool {
        self.id == other.id
            && self.acquired_at == other.acquired_at
            && self.generated_at == other.generated_at
            && self.updated_at == other.updated_at
            && self.baseline == other.baseline
            && self.frame == other.frame
            && self.parser == other.parser
            && self.sha256 == other.sha256
            && self.rejection == other.rejection
    }

    fn check(&self, now: UtcInstant) -> Result<(), SceneError> {
        let problem = if self.tile.is_empty() || self.datatake.is_empty() || self.id.is_empty() {
            "a name is empty"
        } else {
            return check_times(
                [self.acquired_at, self.received_at],
                [self.first_seen, self.received_at, self.decoded_at, now],
            );
        };
        Err(SceneError::Scene(problem))
    }
}

fn check_times(taken: [UtcInstant; 2], arrival: [UtcInstant; 4]) -> Result<(), SceneError> {
    if !taken.is_sorted() {
        return Err(SceneError::Scene("it is from the future"));
    }
    if !arrival.is_sorted() {
        let problem = "times of the arrival are out of order";
        return Err(SceneError::Scene(problem));
    }
    Ok(())
}

/// Version of one product of one granule, what is kept of it is an object with the digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Granule {
    pub platform: String,
    pub product: String,
    /// Name of the file of the provider.
    pub id: String,
    pub scan_start: UtcInstant,
    /// Stands for the time of every pixel.
    pub scan_end: UtcInstant,
    pub generated_at: UtcInstant,
    /// Last change in the archive of the provider. It does not tell when it was available.
    pub updated_at: UtcInstant,
    pub uri: String,
    pub etag: String,
    pub size: u64,
    pub parser: String,
    pub first_seen: UtcInstant,
    pub received_at: UtcInstant,
    pub decoded_at: UtcInstant,
    pub sha256: Sha256Digest,
    /// Why it must not be used.
    pub rejection: Option<String>,
}

impl Picture for Granule {
    const JOURNAL: &'static str = "granules";

    fn identity(&self) -> (String, String) {
        let place = format!("{} {}", self.platform, self.product);
        (place, self.scan_start.to_string())
    }

    fn acquired_at(&self) -> UtcInstant {
        self.scan_end
    }

    fn generated_at(&self) -> UtcInstant {
        self.generated_at
    }

    fn received_at(&self) -> UtcInstant {
        self.received_at
    }

    fn holds(&self, other: &Self) -> bool {
        self.id == other.id
            && self.etag == other.etag
            && self.size == other.size
            && self.parser == other.parser
            && self.sha256 == other.sha256
            && self.rejection == other.rejection
    }

    fn check(&self, now: UtcInstant) -> Result<(), SceneError> {
        if self.platform.is_empty() || self.product.is_empty() || self.id.is_empty() {
            return Err(SceneError::Scene("a name is empty"));
        }
        if self.scan_start > self.scan_end {
            return Err(SceneError::Scene("the scan ends before it starts"));
        }
        check_times(
            [self.scan_end, self.received_at],
            [self.first_seen, self.received_at, self.decoded_at, now],
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownScene<T = Scene> {
    pub scene: T,
    pub ready_at: UtcInstant,
}

#[derive(Debug)]
pub struct Scenes<T = Scene> {
    database: Connection,
    mode: Mode,
    kind: PhantomData<T>,
}

impl<T: Picture> Scenes<T> {
    pub fn open(root: &Path, mode: Mode) -> Result<Self, SceneError> {
        let dir = root.join(T::JOURNAL);
        fs::create_dir_all(&dir)?;
        sync_dir(root)?;
        let mut database = Connection::open(dir.join(format!("{}.db", T::JOURNAL)))?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        database.pragma_update(None, "synchronous", "FULL")?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(other) = schema::update(&transaction, &[SCHEMA])? {
            return Err(SceneError::DatabaseVersion(other));
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self {
            database,
            mode,
            kind: PhantomData,
        })
    }

    /// Registers a scene whose pixels are already stored. What any version has already
    /// said is a late repeat, it changes neither the order nor the times.
    ///
    /// The clock is asked when nobody else can write: a cutoff is closed either before
    /// the scene gets its time or after it is kept.
    pub fn admit(
        &mut self,
        origin: Origin,
        scene: &T,
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Admission, SceneError> {
        if !self.mode.accepts(origin) {
            return Err(SceneError::WrongOrigin(self.mode, origin));
        }
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now().ok_or(SceneError::Clock)?;
        scene.check(now)?;
        let (tile, datatake) = scene.identity();
        let mut known = 0;
        {
            let mut query = transaction.prepare(
                "SELECT record FROM scenes WHERE tile = ?1 AND datatake = ?2 ORDER BY number",
            )?;
            let mut rows = query.query([&tile, &datatake])?;
            while let Some(row) = rows.next()? {
                known += 1;
                if decoded::<T>(&row.get::<_, String>(0)?)?.holds(scene) {
                    return Ok(Admission::Repeated(known));
                }
            }
        }
        let (closed, last): (Option<i64>, Option<String>) =
            transaction.query_row("SELECT closed_s, last_ready FROM state", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        let arrival = Arrival {
            received_at: scene.received_at(),
            stored_at: now,
        };
        let closed = closed
            .map(|unix| UtcSecond::from_unix(unix).and_then(UtcHour::try_from))
            .transpose()?;
        let last = last.as_deref().map(instant).transpose()?;
        let ready_at = next_ready_at(arrival, last, closed)?;
        let record = serde_json::to_string(scene)
            .map_err(|error| SceneError::DatabaseValue(error.to_string()))?;
        transaction.execute(
            "INSERT INTO scenes VALUES (NULL, ?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                tile,
                datatake,
                scene.acquired_at().second().unix(),
                record,
                ready_at.to_string(),
                available_s(ready_at)
            ],
        )?;
        transaction.execute("UPDATE state SET last_ready = ?1", [ready_at.to_string()])?;
        transaction.commit()?;
        Ok(Admission::New(known + 1))
    }

    /// Closes a cutoff: nothing admitted later becomes available before its end.
    pub fn close(&self, cutoff: UtcHour) -> Result<(), SceneError> {
        self.database.execute(
            "UPDATE state SET closed_s = ?1 WHERE closed_s IS NULL OR closed_s < ?1",
            [cutoff.start().unix()],
        )?;
        Ok(())
    }

    /// Pictures taken from a time on that were available at a closed cutoff, from the
    /// oldest one. It is the last version of each even when that one is rejected, an
    /// earlier one is not used in its place. The answer is always the same.
    pub fn known_at(
        &self,
        cutoff: UtcHour,
        from: UtcSecond,
    ) -> Result<Vec<KnownScene<T>>, SceneError> {
        let mut found = self.arrived(cutoff, from)?;
        let limit = cutoff.start();
        found.retain(|one| one.scene.acquired_at() <= limit.into());
        Ok(last_pictures(found))
    }

    /// All versions that had come by a closed cutoff, in the order of their arrival, also
    /// those that were replaced later. Only with them can an earlier moment be repeated.
    pub fn arrived(
        &self,
        cutoff: UtcHour,
        from: UtcSecond,
    ) -> Result<Vec<KnownScene<T>>, SceneError> {
        let limit = cutoff.start();
        let closed: Option<i64> =
            self.database
                .query_row("SELECT closed_s FROM state", [], |row| row.get(0))?;
        if closed < Some(limit.unix()) {
            return Err(SceneError::CutoffOpen(cutoff));
        }
        self.versions(from, limit.unix())
    }

    /// Pictures taken from a time on that are here by now, in their last versions.
    /// The next moment the answer is another one.
    pub fn latest(&self, from: UtcSecond) -> Result<Vec<KnownScene<T>>, SceneError> {
        Ok(last_pictures(self.versions(from, i64::MAX)?))
    }

    /// All versions that are here, only for a loader that has to know what is left to load.
    pub fn loaded(&self, from: UtcSecond) -> Result<Vec<T>, SceneError> {
        let found = self.versions(from, i64::MAX)?;
        Ok(found.into_iter().map(|one| one.scene).collect())
    }

    fn versions(&self, from: UtcSecond, limit: i64) -> Result<Vec<KnownScene<T>>, SceneError> {
        let mut query = self.database.prepare(
            "SELECT record, ready_at FROM scenes
             WHERE acquired_s >= ?1 AND available_s <= ?2 ORDER BY number",
        )?;
        let mut rows = query.query([from.unix(), limit])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            found.push(KnownScene {
                scene: decoded(&row.get::<_, String>(0)?)?,
                ready_at: instant(&row.get::<_, String>(1)?)?,
            });
        }
        Ok(found)
    }
}

fn last_pictures<T: Picture>(found: Vec<KnownScene<T>>) -> Vec<KnownScene<T>> {
    let of = |one: &KnownScene<T>| (one.scene.identity(), one.scene.generated_at());
    let mut last = last_versions(found, of);
    last.sort_by_key(|one| one.scene.acquired_at());
    last
}

fn instant(text: &str) -> Result<UtcInstant, SceneError> {
    text.parse()
        .map_err(|_| SceneError::DatabaseValue(text.to_owned()))
}

fn decoded<T: Picture>(text: &str) -> Result<T, SceneError> {
    serde_json::from_str(text).map_err(|error| SceneError::DatabaseValue(error.to_string()))
}

#[cfg(test)]
mod tests;
