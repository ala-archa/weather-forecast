use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use thiserror::Error;

use super::files::{TEMPORARY_PREFIX, read_bounded, sync_dir, write_atomic};
use crate::domain::{Mode, SNAPSHOT_SCHEMA, Sha256Digest, Snapshot, UtcHour};

const MAX_SNAPSHOT_BYTES: u64 = 64_000_000;
const MAX_OBJECT_BYTES: u64 = 256_000_000;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("snapshot {0} already exists with other contents")]
    Conflict(UtcHour),
    #[error("snapshot {0} is damaged: {1}")]
    BadSnapshot(UtcHour, String),
    #[error("snapshot {0} is of the {1} mode")]
    WrongMode(UtcHour, Mode),
    #[error("object {0} is missing")]
    MissingObject(Sha256Digest),
    #[error("object {0} is damaged")]
    DamagedObject(Sha256Digest),
}

/// Immutable snapshots and the data they refer to.
#[derive(Debug)]
pub struct SnapshotStore {
    mode: Mode,
    objects: PathBuf,
    snapshots: PathBuf,
}

impl SnapshotStore {
    /// Opens the store below the root of a node, creating it when absent.
    pub fn open(root: &Path, mode: Mode) -> Result<Self, StoreError> {
        let store = Self {
            mode,
            objects: root.join("objects"),
            snapshots: root.join("snapshots"),
        };
        for dir in [&store.objects, &store.snapshots] {
            fs::create_dir_all(dir).map_err(|error| io_error(dir, error))?;
        }
        sync_dir(root).map_err(|error| io_error(root, error))?;
        Ok(store)
    }

    /// Stores bytes under their digest, repairing a damaged copy.
    pub fn put_object(&self, bytes: &[u8]) -> Result<Sha256Digest, StoreError> {
        let digest = Sha256Digest::of(bytes);
        match self.object(digest) {
            Ok(_) => return Ok(digest),
            Err(StoreError::MissingObject(_) | StoreError::DamagedObject(_)) => {}
            Err(error) => return Err(error),
        }
        write_atomic(&self.objects, &digest.to_string(), bytes)
            .map_err(|error| io_error(&self.object_path(digest), error))?;
        Ok(digest)
    }

    /// Reads an object and checks it against its digest.
    pub fn object(&self, digest: Sha256Digest) -> Result<Vec<u8>, StoreError> {
        let path = self.object_path(digest);
        let bytes = read_bounded(&path, MAX_OBJECT_BYTES).map_err(|error| match error.kind() {
            io::ErrorKind::NotFound => StoreError::MissingObject(digest),
            io::ErrorKind::FileTooLarge => StoreError::DamagedObject(digest),
            _ => io_error(&path, error),
        })?;
        if Sha256Digest::of(&bytes) == digest {
            Ok(bytes)
        } else {
            Err(StoreError::DamagedObject(digest))
        }
    }

    /// Writes a snapshot after everything it refers to. Saving it again is harmless.
    pub fn save(&self, snapshot: &Snapshot) -> Result<Sha256Digest, StoreError> {
        self.check_mode(snapshot)?;
        self.check_objects(snapshot)?;
        let cutoff = snapshot.cutoff;
        let bytes = encode(snapshot)?;
        let path = self.snapshot_path(cutoff);
        match read_bounded(&path, MAX_SNAPSHOT_BYTES) {
            Ok(existing) if existing == bytes => {}
            Ok(_) => return Err(StoreError::Conflict(cutoff)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                write_atomic(&self.snapshots, &snapshot_name(cutoff), &bytes)
                    .map_err(|error| io_error(&path, error))?;
            }
            Err(error) => return Err(io_error(&path, error)),
        }
        Ok(Sha256Digest::of(&bytes))
    }

    /// Reads a snapshot and checks everything it refers to.
    pub fn load(&self, cutoff: UtcHour) -> Result<Snapshot, StoreError> {
        let path = self.snapshot_path(cutoff);
        let bytes =
            read_bounded(&path, MAX_SNAPSHOT_BYTES).map_err(|error| io_error(&path, error))?;
        let damaged = |reason: String| StoreError::BadSnapshot(cutoff, reason);
        let snapshot: Snapshot =
            serde_json::from_slice(&bytes).map_err(|error| damaged(error.to_string()))?;
        if snapshot.schema != SNAPSHOT_SCHEMA {
            return Err(damaged(format!("unsupported schema {}", snapshot.schema)));
        }
        if snapshot.cutoff != cutoff {
            return Err(damaged(format!("belongs to {}", snapshot.cutoff)));
        }
        self.check_mode(&snapshot)?;
        self.check_objects(&snapshot)?;
        Ok(snapshot)
    }

    /// The latest cutoff that has a snapshot.
    pub fn last_cutoff(&self) -> Result<Option<UtcHour>, StoreError> {
        let read_error = |error| io_error(&self.snapshots, error);
        let mut last = None;
        for entry in fs::read_dir(&self.snapshots).map_err(read_error)? {
            let name = entry.map_err(read_error)?.file_name();
            last = last.max(name.to_str().and_then(parse_snapshot_name));
        }
        Ok(last)
    }

    fn check_mode(&self, snapshot: &Snapshot) -> Result<(), StoreError> {
        let mode = snapshot.context.mode;
        if mode == self.mode {
            Ok(())
        } else {
            Err(StoreError::WrongMode(snapshot.cutoff, mode))
        }
    }

    fn check_objects(&self, snapshot: &Snapshot) -> Result<(), StoreError> {
        self.object(snapshot.context.project_sha256)?;
        for input in &snapshot.inputs {
            if self.object(input.sha256)?.len() as u64 != input.bytes {
                return Err(StoreError::DamagedObject(input.sha256));
            }
        }
        Ok(())
    }

    fn object_path(&self, digest: Sha256Digest) -> PathBuf {
        self.objects.join(digest.to_string())
    }

    fn snapshot_path(&self, cutoff: UtcHour) -> PathBuf {
        self.snapshots.join(snapshot_name(cutoff))
    }
}

fn io_error(path: &Path, source: io::Error) -> StoreError {
    StoreError::Io {
        path: path.to_owned(),
        source,
    }
}

fn encode(snapshot: &Snapshot) -> Result<Vec<u8>, StoreError> {
    let mut bytes = serde_json::to_vec_pretty(snapshot)
        .map_err(|error| StoreError::BadSnapshot(snapshot.cutoff, error.to_string()))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// `20261230T10Z.json` for 2026-12-30T10:00:00Z.
fn snapshot_name(cutoff: UtcHour) -> String {
    let text = cutoff.to_string().replace('-', "");
    let hour = text.split(':').next().unwrap_or_default();
    format!("{hour}Z.json")
}

fn parse_snapshot_name(name: &str) -> Option<UtcHour> {
    if name.starts_with(TEMPORARY_PREFIX) {
        return None;
    }
    let (date, hour) = name.strip_suffix("Z.json")?.split_once('T')?;
    let (year, month, day) = (date.get(..4)?, date.get(4..6)?, date.get(6..)?);
    format!("{year}-{month}-{day}T{hour}:00:00Z").parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_round_trip() {
        let hour: UtcHour = "2026-12-30T10:00:00Z".parse().unwrap();
        assert_eq!(snapshot_name(hour), "20261230T10Z.json");
        assert_eq!(parse_snapshot_name("20261230T10Z.json"), Some(hour));
        for name in [
            "",
            ".tmp-20261230T10Z.json",
            "20261230T10Z",
            "20261230T24Z.json",
            "2026123T10Z.json",
            "20261230T1Z.json",
            "поток-T10Z.json",
        ] {
            assert_eq!(parse_snapshot_name(name), None, "{name}");
        }
    }
}
