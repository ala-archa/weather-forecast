//! Blocks of the announced release.
//!
//! A block counts from the moment the database knows it, its file is durable by then.
//! The last block of an object is accepted only when the whole object is good, so a
//! release without missing blocks has only good objects.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};

use super::super::files::{read_bounded, sync_dir, write_atomic};
use super::{Name, ReleaseError, ReleaseStore, at, pending_manifest, remove_dir, row_of};
use super::{stored_names, to_sql};
use crate::domain::{Seq, Sha256Digest, UtcInstant};
use crate::wire::{BlockId, Manifest, ObjectEntry, ObjectError};

/// Version 3: blocks of the pending release that have been received.
pub(super) const SCHEMA_BLOCKS: &str = "
    CREATE TABLE blocks (
        seq INTEGER NOT NULL,
        object TEXT NOT NULL,
        block INTEGER NOT NULL,
        bytes INTEGER NOT NULL,
        sha256 TEXT NOT NULL,
        PRIMARY KEY (seq, object, block)
    ) STRICT;
";
/// Forgets blocks of releases that are not awaited any longer.
pub(super) const DELETE_OLD_BLOCKS: &str =
    "DELETE FROM blocks WHERE seq NOT IN (SELECT seq FROM pending)";

type Received = HashMap<BlockId, Sha256Digest>;

impl ReleaseStore {
    /// Exact size that a block must have, for a check before it is read.
    pub fn block_bytes(&self, seq: Seq, id: BlockId) -> Result<u32, ReleaseError> {
        Ok(find(&self.awaited(seq)?, id)?.1)
    }

    /// Keeps one block of the announced release. The same block again changes nothing.
    ///
    /// The caller must trust its clock, `free` is the space that releases may still take.
    pub fn put_block(
        &mut self,
        seq: Seq,
        id: BlockId,
        sha256: Sha256Digest,
        bytes: &[u8],
        now: UtcInstant,
        free: u64,
    ) -> Result<(), ReleaseError> {
        let manifest = self.awaited(seq)?;
        manifest.admit(&self.expected, now, self.clock_error_s)?;
        let (entry, expected) = find(&manifest, id)?;
        if u32::try_from(bytes.len()) != Ok(expected) {
            let actual = bytes.len();
            return Err(ReleaseError::BlockLength {
                id,
                expected,
                actual,
            });
        }
        if Sha256Digest::of(bytes) != sha256 {
            return Err(ReleaseError::BlockDigest(id));
        }
        let received = self.received(seq)?;
        match received.get(&id) {
            Some(known) if *known == sha256 => return Ok(()),
            Some(_) => return Err(ReleaseError::BlockConflict(id)),
            None => {}
        }
        let needed = u64::from(expected);
        if needed > free {
            return Err(ReleaseError::NoSpace { seq, needed, free });
        }
        let is_last = entry
            .blocks()
            .all(|other| other == id || received.contains_key(&other));
        if is_last && let Err(source) = self.check_object(seq, entry, id, bytes)? {
            self.forget_object(seq, entry)?;
            let id = entry.id;
            return Err(ReleaseError::BadObject { id, source });
        }

        let dir = self.pending_dir(seq);
        write_atomic(&dir, &id.to_string(), bytes).map_err(at(&dir))?;
        self.database.execute(
            "INSERT INTO blocks (seq, object, block, bytes, sha256) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                to_sql(seq)?,
                id.object.to_string(),
                id.block,
                expected,
                sha256.to_string()
            ],
        )?;
        Ok(())
    }

    /// Manifest of the release that blocks are accepted for.
    pub(super) fn awaited(&self, seq: Seq) -> Result<Manifest, ReleaseError> {
        if let Some(pending) = pending_manifest(&self.database)?
            && pending.release().seq == seq
        {
            return Ok(pending);
        }
        if row_of(&self.database, seq)?.is_some() {
            return Err(ReleaseError::Complete(seq));
        }
        Err(self.absent(seq)?)
    }

    pub(super) fn received(&self, seq: Seq) -> Result<Received, ReleaseError> {
        let mut query = self
            .database
            .prepare("SELECT object, block, sha256 FROM blocks WHERE seq = ?1")?;
        let rows = query.query_map([to_sql(seq)?], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;
        rows.map(|row| {
            let (object, block, sha256) = row?;
            let wrong = |text: &str| ReleaseError::DatabaseValue(text.to_owned());
            let object = object.parse().map_err(|_| wrong(&object))?;
            let sha256 = sha256.parse().map_err(|_| wrong(&sha256))?;
            Ok((BlockId { object, block }, sha256))
        })
        .collect()
    }

    /// Joins the stored blocks with the last one and checks the result.
    fn check_object(
        &self,
        seq: Seq,
        entry: &ObjectEntry,
        last: BlockId,
        bytes: &[u8],
    ) -> Result<Result<(), ObjectError>, ReleaseError> {
        let dir = self.pending_dir(seq);
        let mut whole = Vec::with_capacity(entry.bytes as usize);
        for id in entry.blocks() {
            if id == last {
                whole.extend_from_slice(bytes);
                continue;
            }
            whole.extend(read_block(&dir, entry, id).map_err(at(&dir))?);
        }
        Ok(entry.unpack(&whole).map(|_| ()))
    }

    /// All blocks of the object have to be sent again.
    pub(super) fn forget_object(&self, seq: Seq, entry: &ObjectEntry) -> Result<(), ReleaseError> {
        self.database.execute(
            "DELETE FROM blocks WHERE seq = ?1 AND object = ?2",
            params![to_sql(seq)?, entry.id.to_string()],
        )?;
        for id in entry.blocks() {
            // The database does not know the file any longer, it will be replaced.
            let _ = fs::remove_file(self.pending_dir(seq).join(id.to_string()));
        }
        Ok(())
    }

    pub(super) fn pending_dir(&self, seq: Seq) -> PathBuf {
        self.pending.join(seq.to_string())
    }

    /// Brings files and the database to agreement after a stop of any kind.
    ///
    /// Only blocks that are whole on the disk stay received.
    pub(super) fn restore_pending(&self) -> Result<(), ReleaseError> {
        self.remove_old_blocks()?;
        let Some(seq) = self.state()?.pending else {
            return Ok(());
        };
        match self.check_blocks(seq) {
            // Nobody can finish it, and it would not let a newer one in.
            Err(ReleaseError::DatabaseValue(_)) => {
                self.database
                    .execute_batch(&format!("DELETE FROM pending; {DELETE_OLD_BLOCKS}"))?;
                self.remove_old_blocks()
            }
            result => result,
        }
    }

    fn check_blocks(&self, seq: Seq) -> Result<(), ReleaseError> {
        self.create_pending(seq)?;
        let dir = self.pending_dir(seq);
        let manifest = self.awaited(seq)?;
        let mut whole = HashSet::new();
        for (id, sha256) in self.received(seq)? {
            let (_, bytes) = find(&manifest, id)
                .map_err(|error| ReleaseError::DatabaseValue(error.to_string()))?;
            let name = id.to_string();
            // A block that cannot be read is as good as lost.
            let is_whole = read_bounded(&dir.join(&name), u64::from(bytes))
                .is_ok_and(|stored| Sha256Digest::of(&stored) == sha256);
            if is_whole {
                whole.insert(name);
            } else {
                self.database.execute(
                    "DELETE FROM blocks WHERE seq = ?1 AND object = ?2 AND block = ?3",
                    params![to_sql(seq)?, id.object.to_string(), id.block],
                )?;
            }
        }
        // Written, but not confirmed before the stop.
        for entry in fs::read_dir(&dir).map_err(at(&dir))? {
            let entry = entry.map_err(at(&dir))?;
            let is_known = entry
                .file_name()
                .to_str()
                .is_some_and(|name| whole.contains(name));
            if !is_known {
                let path = entry.path();
                fs::remove_file(&path).map_err(at(&path))?;
            }
        }
        Ok(())
    }

    /// Makes a durable place for blocks before the release is announced.
    pub(super) fn create_pending(&self, seq: Seq) -> Result<(), ReleaseError> {
        let dir = self.pending_dir(seq);
        fs::create_dir_all(&dir).map_err(at(&dir))?;
        sync_dir(&self.pending).map_err(at(&self.pending))
    }

    /// Removes files of releases that are not awaited any longer.
    pub(super) fn remove_old_blocks(&self) -> Result<(), ReleaseError> {
        let pending = self.state()?.pending;
        for (path, name) in stored_names(&self.pending)? {
            if !matches!(name, Name::Release(seq) if Some(seq) == pending) {
                remove_dir(&path).map_err(at(&path))?;
            }
        }
        Ok(())
    }
}

fn find(manifest: &Manifest, id: BlockId) -> Result<(&ObjectEntry, u32), ReleaseError> {
    manifest
        .objects()
        .iter()
        .find(|entry| entry.id == id.object)
        .and_then(|entry| Some((entry, entry.block_bytes(id.block)?)))
        .ok_or(ReleaseError::NoBlock(id))
}

/// Compressed object from its blocks. A lost block makes it shorter, so that it does
/// not match the manifest.
pub(super) fn join_blocks(dir: &Path, entry: &ObjectEntry) -> io::Result<Vec<u8>> {
    let mut whole = Vec::with_capacity(entry.bytes as usize);
    for id in entry.blocks() {
        whole.extend(read_block(dir, entry, id)?);
    }
    Ok(whole)
}

fn read_block(dir: &Path, entry: &ObjectEntry, id: BlockId) -> io::Result<Vec<u8>> {
    let limit = entry.block_bytes(id.block).unwrap_or(0);
    match read_bounded(&dir.join(id.to_string()), u64::from(limit)) {
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::FileTooLarge
            ) =>
        {
            Ok(Vec::new())
        }
        result => result,
    }
}

/// Space that a release needs: its blocks stay until the whole copy is active.
pub(super) fn space_for(manifest: &Manifest) -> u64 {
    let objects = manifest.objects().iter();
    2 * objects.map(|entry| u64::from(entry.bytes)).sum::<u64>()
}

/// Space taken by blocks that a newer release makes useless.
pub(super) fn received_bytes(database: &Connection) -> Result<u64, ReleaseError> {
    let bytes: i64 =
        database.query_row("SELECT coalesce(sum(bytes), 0) FROM blocks", [], |row| {
            row.get(0)
        })?;
    u64::try_from(bytes).map_err(|_| ReleaseError::DatabaseValue(bytes.to_string()))
}
