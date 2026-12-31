//! Whole releases on disk and the pointer to the active one.
//!
//! A release is an immutable directory named by its number. It becomes visible to
//! readers in one database transaction, after all its files are durable.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use super::files::{TEMPORARY_PREFIX, read_bounded, sync_dir, write_atomic};
use crate::domain::{Seq, Sha256Digest, UtcHour, UtcInstant};
use crate::wire::{
    AdmissionError, Expected, MANIFEST_MAX_BYTES, Manifest, Object, ObjectEntry, ObjectId,
    VerifiedRelease, VerifyError,
};

#[cfg(test)]
mod tests;

const DATABASE: &str = "state.db";
const RELEASES: &str = "releases";
const MANIFEST: &str = "manifest.json";
const DATABASE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Attempts to read a manifest while new releases replace each other.
const READ_ATTEMPTS: u32 = 5;

const SCHEMA: &str = "
    CREATE TABLE releases (
        seq INTEGER PRIMARY KEY,
        manifest_sha256 TEXT NOT NULL,
        anchor TEXT NOT NULL
    ) STRICT;
    CREATE TABLE state (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        active INTEGER REFERENCES releases (seq),
        high_water INTEGER NOT NULL
    ) STRICT;
    INSERT INTO state VALUES (1, NULL, 0);
";

#[derive(Debug, Error)]
pub enum ReleaseError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("release database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("release database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("release database is lost, but {} still holds releases", .0.display())]
    DatabaseLost(PathBuf),
    #[error("release database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error(transparent)]
    NotAdmitted(#[from] AdmissionError),
    #[error("release {0} is already active with other contents")]
    Conflict(Seq),
    #[error("release {seq} is not newer than the last accepted number {high_water}")]
    OldNumber { seq: Seq, high_water: u64 },
    #[error("release starts at {anchor}, earlier than the active one at {active}")]
    OldAnchor { anchor: UtcHour, active: UtcHour },
    #[error("release is not valid: {0}")]
    Invalid(#[from] VerifyError),
    #[error("release {seq} is damaged: {reason}")]
    Damaged { seq: Seq, reason: String },
    #[error("release {0} has been removed")]
    Gone(Seq),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Installed {
    New,
    /// The very same release was active already.
    Unchanged,
}

/// Points where a stopped process leaves different traces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    ObjectWritten,
    Synced,
    Renamed,
    BeforeCommit,
    Committed,
    Removing,
}

/// The only writer of releases, its owner holds the lock of the node.
#[derive(Debug)]
pub struct ReleaseStore {
    releases: PathBuf,
    expected: Expected,
    clock_error_s: u32,
    keep: u32,
    database: Connection,
}

/// What the database knows about a release.
struct Row {
    seq: Seq,
    manifest_sha256: Sha256Digest,
    anchor: UtcHour,
}

impl ReleaseStore {
    /// Opens the store below the root of a node and removes unfinished writes.
    ///
    /// Keeps the given number of releases, the active one included.
    pub fn open(
        root: &Path,
        expected: Expected,
        clock_error_s: u32,
        keep: u32,
    ) -> Result<Self, ReleaseError> {
        let releases = root.join(RELEASES);
        fs::create_dir_all(&releases).map_err(at(&releases))?;
        sync_dir(root).map_err(at(root))?;
        let database = open_database(&root.join(DATABASE), &releases)?;
        let store = Self {
            releases,
            expected,
            clock_error_s,
            keep: keep.max(1),
            database,
        };
        store.remove_unknown()?;
        Ok(store)
    }

    /// Makes a release durable and then active. After any error the previous one stays.
    ///
    /// The caller must trust its clock. `read` gives the compressed objects, it has to
    /// limit their size.
    pub fn install(
        &mut self,
        manifest: Manifest,
        now: UtcInstant,
        read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
    ) -> Result<Installed, ReleaseError> {
        self.install_with(manifest, now, read, |_| {})
    }

    fn install_with(
        &mut self,
        manifest: Manifest,
        now: UtcInstant,
        read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
        mut on_step: impl FnMut(Step),
    ) -> Result<Installed, ReleaseError> {
        let seq = manifest.release().seq;
        if let Some(active) = active_row(&self.database)? {
            if active.seq == seq {
                return if active.manifest_sha256 == manifest.sha256() {
                    Ok(Installed::Unchanged)
                } else {
                    Err(ReleaseError::Conflict(seq))
                };
            }
            let anchor = manifest.release().anchor;
            if anchor < active.anchor {
                let active = active.anchor;
                return Err(ReleaseError::OldAnchor { anchor, active });
            }
        }
        let high_water = self.high_water()?;
        if seq.get() <= high_water {
            return Err(ReleaseError::OldNumber { seq, high_water });
        }
        manifest.admit(&self.expected, now, self.clock_error_s)?;

        let staging = self.staging_dir(seq);
        let verified = match self.stage(&staging, manifest, read, &mut on_step) {
            Ok(verified) => verified,
            Err(error) => {
                // The first error matters more, the next start removes what is left.
                let _ = remove_dir(&staging);
                return Err(error);
            }
        };

        let target = release_dir(&self.releases, seq);
        // Can be left by a failed transaction, the database does not know it.
        remove_dir(&target).map_err(at(&target))?;
        fs::rename(&staging, &target).map_err(at(&target))?;
        sync_dir(&self.releases).map_err(at(&self.releases))?;
        on_step(Step::Renamed);

        let removed = self.activate(verified.manifest(), &mut on_step)?;
        on_step(Step::Committed);
        for old in removed {
            // The release is active already, the next start repeats a failed removal.
            let _ = self.remove(old, &mut on_step);
        }
        Ok(Installed::New)
    }

    /// Writes every file and then checks what has been written.
    fn stage(
        &self,
        staging: &Path,
        manifest: Manifest,
        mut read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
        on_step: &mut impl FnMut(Step),
    ) -> Result<VerifiedRelease, ReleaseError> {
        remove_dir(staging).map_err(at(staging))?;
        fs::create_dir(staging).map_err(at(staging))?;
        for entry in manifest.objects() {
            let id = entry.id;
            let bytes = read(entry).map_err(|source| match source.kind() {
                io::ErrorKind::NotFound => VerifyError::Missing(id),
                _ => VerifyError::Read { id, source },
            })?;
            write_atomic(staging, &object_name(id), &bytes).map_err(at(staging))?;
            on_step(Step::ObjectWritten);
        }
        write_atomic(staging, MANIFEST, manifest.body()).map_err(at(staging))?;
        on_step(Step::Synced);
        let written = |entry: &ObjectEntry| read_object(staging, entry);
        Ok(VerifiedRelease::check(manifest, written)?)
    }

    /// Moves the pointer in one transaction. Returns the releases that are not kept.
    fn activate(
        &mut self,
        manifest: &Manifest,
        on_step: &mut impl FnMut(Step),
    ) -> Result<Vec<Seq>, ReleaseError> {
        let release = manifest.release();
        let seq = to_sql(release.seq)?;
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        transaction.execute(
            "INSERT INTO releases (seq, manifest_sha256, anchor) VALUES (?1, ?2, ?3)",
            params![
                seq,
                manifest.sha256().to_string(),
                release.anchor.to_string()
            ],
        )?;
        transaction.execute("UPDATE state SET active = ?1, high_water = ?1", [seq])?;
        let removed = {
            let mut query = transaction
                .prepare("SELECT seq FROM releases ORDER BY seq DESC LIMIT -1 OFFSET ?1")?;
            let rows = query.query_map([self.keep], |row| row.get::<_, i64>(0))?;
            rows.map(|seq| from_sql(seq?))
                .collect::<Result<Vec<_>, _>>()?
        };
        for &old in &removed {
            transaction.execute("DELETE FROM releases WHERE seq = ?1", [to_sql(old)?])?;
        }
        on_step(Step::BeforeCommit);
        transaction.commit()?;
        Ok(removed)
    }

    /// Number of the active release, known even when its files are damaged.
    pub fn active(&self) -> Result<Option<Seq>, ReleaseError> {
        Ok(active_row(&self.database)?.map(|row| row.seq))
    }

    /// The largest number ever accepted, 0 before the first one.
    pub fn high_water(&self) -> Result<u64, ReleaseError> {
        let number: i64 = self
            .database
            .query_row("SELECT high_water FROM state", [], |row| row.get(0))?;
        u64::try_from(number).map_err(|_| ReleaseError::DatabaseValue(number.to_string()))
    }

    /// Takes a release out of sight at once, so that readers do not see a part of it.
    fn remove(&self, seq: Seq, on_step: &mut impl FnMut(Step)) -> io::Result<()> {
        let hidden = self.staging_dir(seq);
        fs::rename(release_dir(&self.releases, seq), &hidden)?;
        on_step(Step::Removing);
        remove_dir(&hidden)
    }

    /// Removes directories of releases that the database does not know.
    fn remove_unknown(&self) -> Result<(), ReleaseError> {
        for (path, name) in stored_names(&self.releases)? {
            let known = match name {
                Name::Unfinished => false,
                Name::Release(seq) => self
                    .database
                    .query_row(
                        "SELECT 1 FROM releases WHERE seq = ?1",
                        [to_sql(seq)?],
                        |_| Ok(()),
                    )
                    .optional()?
                    .is_some(),
            };
            if !known {
                remove_dir(&path).map_err(at(&path))?;
            }
        }
        sync_dir(&self.releases).map_err(at(&self.releases))
    }

    fn staging_dir(&self, seq: Seq) -> PathBuf {
        self.releases.join(format!("{TEMPORARY_PREFIX}{seq}"))
    }
}

/// Finds installed releases. Never writes, any process may use it.
#[derive(Debug, Clone)]
pub struct ReleaseReader {
    root: PathBuf,
}

impl ReleaseReader {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// The release that is active now, absent before the first one.
    pub fn active(&self) -> Result<Option<StoredRelease>, ReleaseError> {
        self.find(active_row)
    }

    /// The active release or an earlier one that is still kept.
    ///
    /// Absent when the number has not become active yet. Smaller numbers that are not
    /// kept are reported as gone.
    pub fn release(&self, seq: Seq) -> Result<Option<StoredRelease>, ReleaseError> {
        self.find(|database| {
            // Both queries have to see the same state.
            let transaction = database.unchecked_transaction()?;
            match active_row(&transaction)? {
                Some(active) if active.seq == seq => Ok(Some(active)),
                Some(active) if active.seq > seq => row_of(&transaction, seq)?
                    .map(Some)
                    .ok_or(ReleaseError::Gone(seq)),
                _ => Ok(None),
            }
        })
    }

    /// Loads the release chosen by a query of the database.
    fn find(
        &self,
        choose: impl Fn(&Connection) -> Result<Option<Row>, ReleaseError>,
    ) -> Result<Option<StoredRelease>, ReleaseError> {
        let path = self.root.join(DATABASE);
        if !path.try_exists().map_err(at(&path))? {
            return Ok(None);
        }
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let database = Connection::open_with_flags(&path, flags)?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        match database_version(&database)? {
            // The writer has not finished creating it.
            0 => return Ok(None),
            DATABASE_VERSION => {}
            other => return Err(ReleaseError::DatabaseVersion(other)),
        }
        let mut last = None;
        for _ in 0..READ_ATTEMPTS {
            let Some(row) = choose(&database)? else {
                return Ok(None);
            };
            // Between the two reads the release could be replaced and removed.
            match self.load(&row) {
                Err(ReleaseError::Gone(seq)) if last != Some(seq) => last = Some(seq),
                Err(ReleaseError::Gone(seq)) => {
                    return Err(damaged(seq, "its directory is missing"));
                }
                result => return result.map(Some),
            }
        }
        // Someone installs releases faster than they can be read.
        Err(last.map_or_else(
            || ReleaseError::DatabaseValue("no active release".to_owned()),
            ReleaseError::Gone,
        ))
    }

    fn load(&self, row: &Row) -> Result<StoredRelease, ReleaseError> {
        let seq = row.seq;
        let dir = release_dir(&self.root.join(RELEASES), seq);
        let body = read_bounded(&dir.join(MANIFEST), MANIFEST_MAX_BYTES as u64)
            .map_err(|error| read_error(&dir, seq, MANIFEST, error))?;
        if Sha256Digest::of(&body) != row.manifest_sha256 {
            return Err(damaged(seq, "its manifest is changed"));
        }
        let manifest = Manifest::parse(body).map_err(|error| damaged(seq, error))?;
        if manifest.release().seq != seq {
            return Err(damaged(seq, "its manifest has another number"));
        }
        Ok(StoredRelease { dir, manifest })
    }
}

/// One release as it was installed. Everything read from it belongs together.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredRelease {
    dir: PathBuf,
    manifest: Manifest,
}

impl StoredRelease {
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Reads and checks one object, absent when the release has no such hour.
    pub fn object(&self, id: ObjectId) -> Result<Option<Object>, ReleaseError> {
        let seq = self.manifest.release().seq;
        let Some(entry) = self.manifest.objects().iter().find(|entry| entry.id == id) else {
            return Ok(None);
        };
        let bytes = read_object(&self.dir, entry)
            .map_err(|error| read_error(&self.dir, seq, &object_name(id), error))?;
        let object = entry
            .unpack(&bytes)
            .map_err(|error| damaged(seq, format_args!("{id}: {error}")))?;
        Ok(Some(object))
    }

    /// Checks every object, as before the installation.
    pub fn verify(&self) -> Result<VerifiedRelease, ReleaseError> {
        VerifiedRelease::check(self.manifest.clone(), |entry| read_object(&self.dir, entry))
            .map_err(|error| damaged(self.manifest.release().seq, error))
    }
}

fn open_database(path: &Path, releases: &Path) -> Result<Connection, ReleaseError> {
    let mut database = Connection::open(path)?;
    database.busy_timeout(BUSY_TIMEOUT)?;
    database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
    database.pragma_update(None, "synchronous", "FULL")?;
    database.pragma_update(None, "foreign_keys", "ON")?;
    match database_version(&database)? {
        0 => {
            // Releases without a database would be taken for unfinished writes.
            let holds_releases = stored_names(releases)?
                .iter()
                .any(|(_, name)| matches!(name, Name::Release(_)));
            if holds_releases {
                return Err(ReleaseError::DatabaseLost(releases.to_owned()));
            }
            let transaction = database.transaction()?;
            transaction.execute_batch(SCHEMA)?;
            transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
            transaction.commit()?;
        }
        DATABASE_VERSION => {}
        other => return Err(ReleaseError::DatabaseVersion(other)),
    }
    Ok(database)
}

fn database_version(database: &Connection) -> Result<i64, ReleaseError> {
    Ok(database.pragma_query_value(None, "user_version", |row| row.get(0))?)
}

fn active_row(database: &Connection) -> Result<Option<Row>, ReleaseError> {
    let active: Option<i64> =
        database.query_row("SELECT active FROM state", [], |row| row.get(0))?;
    active.map_or(Ok(None), |seq| row_of(database, from_sql(seq)?))
}

fn row_of(database: &Connection, seq: Seq) -> Result<Option<Row>, ReleaseError> {
    let row = database
        .query_row(
            "SELECT seq, manifest_sha256, anchor FROM releases WHERE seq = ?1",
            [to_sql(seq)?],
            |row| {
                let texts = (row.get::<_, String>(1)?, row.get::<_, String>(2)?);
                Ok((row.get::<_, i64>(0)?, texts))
            },
        )
        .optional()?;
    row.map(|(seq, (digest, anchor))| {
        let wrong = |text: &str| ReleaseError::DatabaseValue(text.to_owned());
        Ok(Row {
            seq: from_sql(seq)?,
            manifest_sha256: digest.parse().map_err(|_| wrong(&digest))?,
            anchor: anchor.parse().map_err(|_| wrong(&anchor))?,
        })
    })
    .transpose()
}

fn to_sql(seq: Seq) -> Result<i64, ReleaseError> {
    i64::try_from(seq.get()).map_err(|_| ReleaseError::DatabaseValue(seq.to_string()))
}

fn from_sql(number: i64) -> Result<Seq, ReleaseError> {
    u64::try_from(number)
        .ok()
        .and_then(|number| Seq::try_from(number).ok())
        .ok_or_else(|| ReleaseError::DatabaseValue(number.to_string()))
}

/// Directories that belong to this store.
enum Name {
    Release(Seq),
    Unfinished,
}

fn parse_name(name: &str) -> Option<Name> {
    let seq = |text: &str| {
        let seq = Seq::try_from(text.parse::<u64>().ok()?).ok()?;
        // Refuses other spellings of the same number.
        (seq.to_string() == text).then_some(seq)
    };
    match name.strip_prefix(TEMPORARY_PREFIX) {
        Some(rest) => seq(rest).map(|_| Name::Unfinished),
        None => seq(name).map(Name::Release),
    }
}

/// Entries named like releases, everything else is not touched.
fn stored_names(releases: &Path) -> Result<Vec<(PathBuf, Name)>, ReleaseError> {
    let mut found = Vec::new();
    for entry in fs::read_dir(releases).map_err(at(releases))? {
        let entry = entry.map_err(at(releases))?;
        if let Some(name) = entry.file_name().to_str().and_then(parse_name) {
            found.push((entry.path(), name));
        }
    }
    Ok(found)
}

fn release_dir(releases: &Path, seq: Seq) -> PathBuf {
    releases.join(seq.to_string())
}

fn object_name(id: ObjectId) -> String {
    format!("{id}.zst")
}

fn read_object(dir: &Path, entry: &ObjectEntry) -> io::Result<Vec<u8>> {
    read_bounded(&dir.join(object_name(entry.id)), u64::from(entry.bytes))
}

fn remove_dir(dir: &Path) -> io::Result<()> {
    match fs::remove_dir_all(dir) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(error),
        _ => Ok(()),
    }
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> ReleaseError {
    let path = path.to_owned();
    |source| ReleaseError::Io { path, source }
}

fn damaged(seq: Seq, reason: impl ToString) -> ReleaseError {
    let reason = reason.to_string();
    ReleaseError::Damaged { seq, reason }
}

/// Tells a removed release from one that has lost a file.
fn read_error(dir: &Path, seq: Seq, name: &str, error: io::Error) -> ReleaseError {
    match error.kind() {
        io::ErrorKind::NotFound if !dir.exists() => ReleaseError::Gone(seq),
        io::ErrorKind::NotFound | io::ErrorKind::FileTooLarge => {
            damaged(seq, format_args!("{name}: {error}"))
        }
        _ => at(&dir.join(name))(error),
    }
}
