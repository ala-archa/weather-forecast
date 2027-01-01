//! Whole releases on disk and the pointer to the active one.
//!
//! A release is an immutable directory named by its number. It becomes visible to
//! readers in one database transaction, after all its files are durable.

use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags, OptionalExtension, TransactionBehavior, params};
use rustix::fs::StatVfsMountFlags;
use thiserror::Error;

use self::receive::{DELETE_OLD_BLOCKS, SCHEMA_BLOCKS, join_blocks, received_bytes, space_for};
use super::files::{TEMPORARY_PREFIX, create_dir_durable, read_bounded, sync_dir, write_atomic};
use super::schema;
use crate::domain::{Seq, Sha256Digest, UtcHour, UtcInstant};
use crate::wire::{
    AdmissionError, BlockId, Expected, MANIFEST_MAX_BYTES, Manifest, ManifestError, Missing,
    Object, ObjectEntry, ObjectError, ObjectId, VerifiedRelease, VerifyError,
};

mod receive;
#[cfg(test)]
mod tests;

const DATABASE: &str = "state.db";
const RELEASES: &str = "releases";
const PENDING: &str = "pending";
const MANIFEST: &str = "manifest.json";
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
/// Version 2: a release that is being received, there is at most one.
const SCHEMA_PENDING: &str = "
    CREATE TABLE pending (
        id INTEGER PRIMARY KEY CHECK (id = 1),
        seq INTEGER NOT NULL,
        manifest BLOB NOT NULL
    ) STRICT;
";

#[derive(Debug, Error)]
pub enum ReleaseError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("release database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("release database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error(
        "{} holds releases of another grid: a new grid needs a new stream, and state_stream \
         has to name the old one",
        .0.display()
    )]
    OtherGrid(PathBuf),
    #[error("release database is lost, but {} still holds releases", .0.display())]
    DatabaseLost(PathBuf),
    #[error("release database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error(transparent)]
    NotAdmitted(#[from] AdmissionError),
    #[error("release {0} is known with other contents")]
    Conflict(Seq),
    #[error("release {seq} is not newer than the last accepted number {high_water}")]
    OldNumber { seq: Seq, high_water: u64 },
    #[error("release {seq} needs {needed} bytes, only {free} may be used")]
    NoSpace { seq: Seq, needed: u64, free: u64 },
    #[error("release {0} has not been announced")]
    Unknown(Seq),
    #[error("release {0} has been replaced by a newer one")]
    Superseded(Seq),
    #[error("release {0} is installed already")]
    Complete(Seq),
    #[error("release {0} still needs some blocks")]
    Incomplete(Seq),
    #[error("release has no block {0}")]
    NoBlock(BlockId),
    #[error("block {id} has {actual} bytes instead of {expected}")]
    BlockLength {
        id: BlockId,
        expected: u32,
        actual: usize,
    },
    #[error("SHA-256 of block {0} does not match")]
    BlockDigest(BlockId),
    #[error("block {0} has been received with other contents")]
    BlockConflict(BlockId),
    #[error("object {id} is dropped, all its blocks are needed again: {source}")]
    BadObject { id: ObjectId, source: ObjectError },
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

/// What was found when the active release was checked.
#[derive(Debug)]
pub struct CheckedActive {
    /// Absent before the first release.
    pub manifest: Option<Manifest>,
    /// Damage of a later release, that is why an earlier one is active now.
    pub damage: Option<ReleaseError>,
}

/// Numbers of releases, all of one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreState {
    pub active: Option<Seq>,
    /// The release that is being received.
    pub pending: Option<Seq>,
    /// The largest number ever accepted, 0 before the first one.
    pub high_water: u64,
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
    pending: PathBuf,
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
        let pending = root.join(PENDING);
        for dir in [&releases, &pending] {
            create_dir_durable(dir).map_err(at(dir))?;
        }
        sync_dir(root).map_err(at(root))?;
        let database = open_database(&root.join(DATABASE), &releases)?;
        let store = Self {
            releases,
            pending,
            expected,
            clock_error_s,
            keep: keep.max(1),
            database,
        };
        // Before anything is removed: the program of that grid may need it all again.
        store.require_own_grid()?;
        store.remove_unknown()?;
        store.restore_pending()?;
        Ok(store)
    }

    /// Refuses releases of another grid. They are whole, so they must not be taken for
    /// damaged ones and replaced.
    fn require_own_grid(&self) -> Result<(), ReleaseError> {
        let mut bodies: Vec<Vec<u8>> = Vec::new();
        for seq in self.earlier(Seq::LAST)? {
            let path = release_dir(&self.releases, seq).join(MANIFEST);
            if let Some(row) = row_of(&self.database, seq)?
                && let Ok(body) = read_bounded(&path, MANIFEST_MAX_BYTES as u64)
                && Sha256Digest::of(&body) == row.manifest_sha256
            {
                bodies.push(body);
            }
        }
        bodies.extend(pending_body(&self.database)?);
        let is_other = |body| match Manifest::parse(body) {
            Err(ManifestError::Grid) => true,
            Ok(manifest) => manifest.release().grid != self.expected.grid,
            Err(_) => false,
        };
        if bodies.into_iter().any(is_other) {
            let root = self.releases.parent().unwrap_or(&self.releases);
            return Err(ReleaseError::OtherGrid(root.to_owned()));
        }
        Ok(())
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

    /// Installs a release from a directory with `manifest.json` and its objects.
    pub fn import(
        &mut self,
        dir: &Path,
        now: UtcInstant,
    ) -> Result<(Seq, Installed), ReleaseError> {
        let path = dir.join(MANIFEST);
        let body = read_bounded(&path, MANIFEST_MAX_BYTES as u64).map_err(at(&path))?;
        let manifest = Manifest::parse(body)?;
        let seq = manifest.release().seq;
        let installed = self.install(manifest, now, |entry| read_object(dir, entry))?;
        Ok((seq, installed))
    }

    fn install_with(
        &mut self,
        manifest: Manifest,
        now: UtcInstant,
        read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
        mut on_step: impl FnMut(Step),
    ) -> Result<Installed, ReleaseError> {
        if self.is_active(&manifest)? {
            return Ok(Installed::Unchanged);
        }
        self.require_newer(&manifest)?;
        manifest.admit(&self.expected, now, self.clock_error_s)?;
        self.publish(manifest, read, &mut on_step)
    }

    /// Makes the announced release active when all its blocks are here.
    ///
    /// The same again changes nothing, so a lost answer may be asked for once more. The
    /// caller must trust its clock.
    pub fn commit(
        &mut self,
        seq: Seq,
        manifest_sha256: Sha256Digest,
        now: UtcInstant,
    ) -> Result<Installed, ReleaseError> {
        self.commit_with(seq, manifest_sha256, now, |_| {})
    }

    fn commit_with(
        &mut self,
        seq: Seq,
        manifest_sha256: Sha256Digest,
        now: UtcInstant,
        mut on_step: impl FnMut(Step),
    ) -> Result<Installed, ReleaseError> {
        if let Some(active) = active_row(&self.database)?
            && active.seq == seq
        {
            return if active.manifest_sha256 == manifest_sha256 {
                Ok(Installed::Unchanged)
            } else {
                Err(ReleaseError::Conflict(seq))
            };
        }
        let manifest = self.awaited(seq).map_err(|error| match error {
            // It was active once and must not become active again.
            ReleaseError::Complete(seq) => ReleaseError::Superseded(seq),
            other => other,
        })?;
        if manifest.sha256() != manifest_sha256 {
            return Err(ReleaseError::Conflict(seq));
        }
        manifest.admit(&self.expected, now, self.clock_error_s)?;
        if self.missing_of(&manifest)?.count() > 0 {
            return Err(ReleaseError::Incomplete(seq));
        }
        let blocks = self.pending_dir(seq);
        let objects = manifest.objects().to_vec();
        let read = |entry: &ObjectEntry| join_blocks(&blocks, entry);
        let result = self.publish(manifest, read, &mut on_step);
        if let Err(ReleaseError::Invalid(
            VerifyError::Missing(id)
            | VerifyError::Read { id, .. }
            | VerifyError::Invalid { id, .. },
        )) = &result
            && let Some(entry) = objects.iter().find(|entry| entry.id == *id)
        {
            // It was good when it came, so the disk has damaged it since then.
            self.forget_object(seq, entry)?;
            return Err(ReleaseError::Incomplete(seq));
        }
        result
    }

    /// Writes a release aside, checks it and moves the pointer to it.
    fn publish(
        &mut self,
        manifest: Manifest,
        read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
        mut on_step: impl FnMut(Step),
    ) -> Result<Installed, ReleaseError> {
        let seq = manifest.release().seq;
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
        let _ = self.remove_old_blocks();
        Ok(Installed::New)
    }

    /// Announces a release before its objects are sent and tells what is still needed.
    ///
    /// From then on the number is taken, although the active release stays. A newer
    /// release replaces an unfinished one. The caller must trust its clock, `free` is
    /// the space that releases may still take.
    pub fn register(
        &mut self,
        manifest: &Manifest,
        now: UtcInstant,
        free: u64,
    ) -> Result<Missing, ReleaseError> {
        let release = manifest.release();
        let seq = release.seq;
        if self.is_active(manifest)? {
            return Ok(Missing::nothing(seq, manifest.sha256()));
        }
        let pending = pending_manifest(&self.database)?;
        let known = pending
            .as_ref()
            .filter(|pending| pending.release().seq == seq);
        match known {
            Some(pending) if pending.sha256() != manifest.sha256() => {
                return Err(ReleaseError::Conflict(seq));
            }
            Some(_) => {}
            None => self.require_newer(manifest)?,
        }
        // An unfinished release may have expired since it was announced.
        manifest.admit(&self.expected, now, self.clock_error_s)?;
        if known.is_none() {
            let needed = space_for(manifest);
            // Its place will be free, a nearly full disk must not keep an old release.
            let free = free.saturating_add(received_bytes(&self.database)?);
            if needed > free {
                return Err(ReleaseError::NoSpace { seq, needed, free });
            }
            self.create_pending(seq)?;
            let number = to_sql(seq)?;
            let transaction = self
                .database
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute(
                "INSERT OR REPLACE INTO pending (id, seq, manifest) VALUES (1, ?1, ?2)",
                params![number, manifest.body()],
            )?;
            transaction.execute("UPDATE state SET high_water = ?1", [number])?;
            transaction.execute(DELETE_OLD_BLOCKS, [])?;
            transaction.commit()?;
            // The release is announced already, the next start repeats a failed removal.
            let _ = self.remove_old_blocks();
        }
        self.missing_of(manifest)
    }

    /// What is still needed of a release that was announced or installed before.
    pub fn missing(&self, seq: Seq) -> Result<Missing, ReleaseError> {
        if let Some(pending) = pending_manifest(&self.database)?
            && pending.release().seq == seq
        {
            return self.missing_of(&pending);
        }
        if let Some(row) = row_of(&self.database, seq)? {
            return Ok(Missing::nothing(seq, row.manifest_sha256));
        }
        Err(self.absent(seq)?)
    }

    fn missing_of(&self, manifest: &Manifest) -> Result<Missing, ReleaseError> {
        let received = self.received(manifest.release().seq)?;
        Ok(Missing::except(manifest, |id| received.contains_key(&id)))
    }

    /// Why a release is neither pending nor installed.
    fn absent(&self, seq: Seq) -> Result<ReleaseError, ReleaseError> {
        Ok(if seq.get() <= self.state()?.high_water {
            ReleaseError::Gone(seq)
        } else {
            ReleaseError::Unknown(seq)
        })
    }

    /// Whether this very release is active. Its number with other contents is an error.
    fn is_active(&self, manifest: &Manifest) -> Result<bool, ReleaseError> {
        let seq = manifest.release().seq;
        match active_row(&self.database)? {
            Some(active) if active.seq == seq => {
                if active.manifest_sha256 == manifest.sha256() {
                    Ok(true)
                } else {
                    Err(ReleaseError::Conflict(seq))
                }
            }
            _ => Ok(false),
        }
    }

    /// Neither the number nor the time may go back.
    fn require_newer(&self, manifest: &Manifest) -> Result<(), ReleaseError> {
        let seq = manifest.release().seq;
        let high_water = self.state()?.high_water;
        if seq.get() <= high_water {
            return Err(ReleaseError::OldNumber { seq, high_water });
        }
        let anchor = manifest.release().anchor;
        match active_row(&self.database)? {
            Some(active) if anchor < active.anchor => Err(ReleaseError::OldAnchor {
                anchor,
                active: active.anchor,
            }),
            _ => Ok(()),
        }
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
        // Older or the same, there is nothing more to receive.
        transaction.execute("DELETE FROM pending WHERE seq <= ?1", [seq])?;
        transaction.execute(DELETE_OLD_BLOCKS, [])?;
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

    /// Known even when the files of the active release are damaged.
    pub fn state(&self) -> Result<StoreState, ReleaseError> {
        let query = "SELECT active, high_water, (SELECT seq FROM pending) FROM state";
        let (active, high_water, pending): (Option<i64>, i64, Option<i64>) = self
            .database
            .query_row(query, [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(StoreState {
            active: active.map(from_sql).transpose()?,
            pending: pending.map(from_sql).transpose()?,
            high_water: u64::try_from(high_water)
                .map_err(|_| ReleaseError::DatabaseValue(high_water.to_string()))?,
        })
    }

    /// Checks every object of the active release. When it is damaged, goes back to the
    /// latest whole one, its number stays taken.
    ///
    /// Without a whole release nothing is changed and the damage is the error.
    pub fn check_active(&mut self) -> Result<CheckedActive, ReleaseError> {
        let Some(active) = active_row(&self.database)? else {
            return Ok(CheckedActive {
                manifest: None,
                damage: None,
            });
        };
        let whole = |row: &Row| {
            let release = load(&self.releases, row)?;
            release.verify().map(|_| release.manifest)
        };
        let damage = match whole(&active) {
            Ok(manifest) => {
                return Ok(CheckedActive {
                    manifest: Some(manifest),
                    damage: None,
                });
            }
            Err(error) => error,
        };
        let mut damaged = vec![active.seq];
        for seq in self.earlier(active.seq)? {
            let Some(row) = row_of(&self.database, seq)? else {
                continue;
            };
            let Ok(manifest) = whole(&row) else {
                damaged.push(seq);
                continue;
            };
            let transaction = self
                .database
                .transaction_with_behavior(TransactionBehavior::Immediate)?;
            transaction.execute("UPDATE state SET active = ?1", [to_sql(seq)?])?;
            for &seq in &damaged {
                transaction.execute("DELETE FROM releases WHERE seq = ?1", [to_sql(seq)?])?;
            }
            transaction.commit()?;
            for seq in damaged {
                // The next start repeats a failed removal.
                let _ = self.remove(seq, &mut |_| {});
            }
            return Ok(CheckedActive {
                manifest: Some(manifest),
                damage: Some(damage),
            });
        }
        Err(damage)
    }

    /// Kept releases before the given one, the latest first.
    fn earlier(&self, seq: Seq) -> Result<Vec<Seq>, ReleaseError> {
        let mut query = self
            .database
            .prepare("SELECT seq FROM releases WHERE seq < ?1 ORDER BY seq DESC")?;
        let rows = query.query_map([to_sql(seq)?], |row| row.get::<_, i64>(0))?;
        rows.map(|seq| from_sql(seq?)).collect()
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
        let database = open_for_reading(&path)?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        match schema::version(&database)? {
            // The writer has not finished creating it.
            0 => return Ok(None),
            // Installed releases are described in the same way since the first version.
            found if schema::is_known(found) => {}
            other => return Err(ReleaseError::DatabaseVersion(other)),
        }
        let mut last = None;
        for _ in 0..READ_ATTEMPTS {
            let Some(row) = choose(&database)? else {
                return Ok(None);
            };
            // Between the two reads the release could be replaced and removed.
            match load(&self.root.join(RELEASES), &row) {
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
}

/// SQLite needs the file of the shared memory next to a database with a write-ahead log. The
/// last writer has removed both, and on a disk without writes a reader cannot create them.
fn open_for_reading(path: &Path) -> Result<Connection, ReleaseError> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let has_log = path
        .with_extension("db-wal")
        .try_exists()
        .map_err(at(path))?;
    let disk = rustix::fs::statvfs(path).map_err(|error| at(path)(error.into()))?;
    if has_log || !disk.f_flag.contains(StatVfsMountFlags::RDONLY) {
        return Ok(Connection::open_with_flags(path, flags)?);
    }
    let mut name = "file:".to_owned();
    for byte in path.as_os_str().as_bytes() {
        name.push_str(&format!("%{byte:02x}"));
    }
    name.push_str("?immutable=1");
    let flags = flags | OpenFlags::SQLITE_OPEN_URI;
    Ok(Connection::open_with_flags(name, flags)?)
}

fn load(releases: &Path, row: &Row) -> Result<StoredRelease, ReleaseError> {
    let seq = row.seq;
    let dir = release_dir(releases, seq);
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

    /// Compressed bytes of one object, exactly as the manifest describes them.
    pub fn packed(&self, entry: &ObjectEntry) -> Result<Vec<u8>, ReleaseError> {
        let seq = self.manifest.release().seq;
        let bytes = read_object(&self.dir, entry)
            .map_err(|error| read_error(&self.dir, seq, &object_name(entry.id), error))?;
        if Sha256Digest::of(&bytes) != entry.sha256 {
            return Err(damaged(seq, format_args!("{} is changed", entry.id)));
        }
        Ok(bytes)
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
    if schema::version(&database)? == 0 {
        // Releases without a database would be taken for unfinished writes.
        let holds_releases = stored_names(releases)?
            .iter()
            .any(|(_, name)| matches!(name, Name::Release(_)));
        if holds_releases {
            return Err(ReleaseError::DatabaseLost(releases.to_owned()));
        }
    }
    let transaction = database.transaction()?;
    let steps = [SCHEMA, SCHEMA_PENDING, SCHEMA_BLOCKS];
    if let Some(other) = schema::update(&transaction, &steps)? {
        return Err(ReleaseError::DatabaseVersion(other));
    }
    transaction.commit()?;
    Ok(database)
}

fn pending_body(database: &Connection) -> Result<Option<Vec<u8>>, ReleaseError> {
    let mut query = database.prepare("SELECT manifest FROM pending")?;
    Ok(query.query_row([], |row| row.get(0)).optional()?)
}

fn pending_manifest(database: &Connection) -> Result<Option<Manifest>, ReleaseError> {
    pending_body(database)?
        .map(|body| {
            Manifest::parse(body).map_err(|error| ReleaseError::DatabaseValue(error.to_string()))
        })
        .transpose()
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
