//! Satellite pictures that the valley server has received.
//!
//! Every version is kept for good together with the times of its arrival. What was
//! known at a closed cutoff never changes, however late another version comes.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::{Admission, Arrival, available_s, next_ready_at};
use crate::domain::{Mode, Origin, Sha256Digest, TimeError, UtcHour, UtcInstant, UtcSecond};
use crate::geo::Frame;

const DIRECTORY: &str = "scenes";
const DATABASE: &str = "scenes.db";
const DATABASE_VERSION: i64 = 1;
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

/// Version of a picture, its pixels are an object with the digest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Scene {
    /// Square of the satellite grid.
    pub tile: String,
    /// The same for all versions of one flight over.
    pub datatake: String,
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

impl Scene {
    /// Whether both mean the same, however and whenever they came.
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
        } else if self.acquired_at > self.received_at {
            "it is from the future"
        } else if self.first_seen > self.received_at
            || self.received_at > self.decoded_at
            || self.decoded_at > now
        {
            "times of the arrival are out of order"
        } else {
            return Ok(());
        };
        Err(SceneError::Scene(problem))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KnownScene {
    pub scene: Scene,
    pub ready_at: UtcInstant,
}

#[derive(Debug)]
pub struct Scenes {
    database: Connection,
    mode: Mode,
}

impl Scenes {
    pub fn open(root: &Path, mode: Mode) -> Result<Self, SceneError> {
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
            _ => return Err(SceneError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database, mode })
    }

    /// Registers a scene whose pixels are already stored. What any version has already
    /// said is a late repeat, it changes neither the order nor the times.
    ///
    /// The clock is asked when nobody else can write: a cutoff is closed either before
    /// the scene gets its time or after it is kept.
    pub fn admit(
        &mut self,
        origin: Origin,
        scene: &Scene,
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
        let mut known = 0;
        {
            let mut query = transaction.prepare(
                "SELECT record FROM scenes WHERE tile = ?1 AND datatake = ?2 ORDER BY number",
            )?;
            let mut rows = query.query([&scene.tile, &scene.datatake])?;
            while let Some(row) = rows.next()? {
                known += 1;
                if decoded(&row.get::<_, String>(0)?)?.holds(scene) {
                    return Ok(Admission::Repeated(known));
                }
            }
        }
        let (closed, last): (Option<i64>, Option<String>) =
            transaction.query_row("SELECT closed_s, last_ready FROM state", [], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?;
        let arrival = Arrival {
            received_at: scene.received_at,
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
                scene.tile,
                scene.datatake,
                scene.acquired_at.second().unix(),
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
    ) -> Result<Vec<KnownScene>, SceneError> {
        let limit = cutoff.start();
        let closed: Option<i64> =
            self.database
                .query_row("SELECT closed_s FROM state", [], |row| row.get(0))?;
        if closed < Some(limit.unix()) {
            return Err(SceneError::CutoffOpen(cutoff));
        }
        let mut found = self.versions(from, limit.unix())?;
        found.retain(|one| one.scene.acquired_at <= limit.into());
        Ok(last_versions(found))
    }

    /// Pictures taken from a time on that are here by now, in their last versions.
    /// The next moment the answer is another one.
    pub fn latest(&self, from: UtcSecond) -> Result<Vec<KnownScene>, SceneError> {
        Ok(last_versions(self.versions(from, i64::MAX)?))
    }

    /// All versions that are here, only for a loader that has to know what is left to load.
    pub fn loaded(&self, from: UtcSecond) -> Result<Vec<Scene>, SceneError> {
        let found = self.versions(from, i64::MAX)?;
        Ok(found.into_iter().map(|one| one.scene).collect())
    }

    fn versions(&self, from: UtcSecond, limit: i64) -> Result<Vec<KnownScene>, SceneError> {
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

/// Takes the versions in the order of their arrival. An old one that comes late does not
/// replace a newer one.
fn last_versions(found: Vec<KnownScene>) -> Vec<KnownScene> {
    let mut last: Vec<KnownScene> = Vec::new();
    for one in found {
        let same = last.iter_mut().find(|other| {
            other.scene.tile == one.scene.tile && other.scene.datatake == one.scene.datatake
        });
        match same {
            Some(other) if other.scene.generated_at <= one.scene.generated_at => *other = one,
            Some(_) => {}
            None => last.push(one),
        }
    }
    last.sort_by_key(|one| one.scene.acquired_at);
    last
}

fn instant(text: &str) -> Result<UtcInstant, SceneError> {
    text.parse()
        .map_err(|_| SceneError::DatabaseValue(text.to_owned()))
}

fn decoded(text: &str) -> Result<Scene, SceneError> {
    serde_json::from_str(text).map_err(|error| SceneError::DatabaseValue(error.to_string()))
}

#[cfg(test)]
mod tests;
