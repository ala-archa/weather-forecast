use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::{read_bounded, sync_dir, write_atomic};
use super::lock::{FileLock, LockError};
use crate::core::stations::{Incompatible, Trained, Wanted};
use crate::domain::Sha256Digest;

const DIR: &str = "models";
const LOCK: &str = "lock";
const CHOSEN: &str = "chosen.json";
const VERSION: u32 = 1;
const MAX_BYTES: u64 = 1 << 20;

#[derive(Debug, Error)]
pub enum ModelError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error(transparent)]
    Lock(#[from] LockError),
    /// Also one of a later version of the program.
    #[error("{}: {reason}", path.display())]
    Damaged { path: PathBuf, reason: String },
    #[error("there is no model {0}")]
    Unknown(Sha256Digest),
    #[error(transparent)]
    Incompatible(#[from] Incompatible),
    #[error("no model is chosen")]
    NothingChosen,
}

/// Contents of a model file.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept<T> {
    version: u32,
    model: T,
}

/// Models in the order of their choice, the last one is in force.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Chosen {
    version: u32,
    models: Vec<Sha256Digest>,
}

/// Learned models under the names of their contents. Nothing is ever written over, and the
/// one in force changes only when somebody asks for it.
#[derive(Debug)]
pub struct Models {
    dir: PathBuf,
}

impl Models {
    /// Only names the directory, it appears with the first model.
    pub fn at(root: &Path) -> Self {
        Self {
            dir: root.join(DIR),
        }
    }

    /// Keeps a model without choosing it. The same one again changes nothing.
    pub fn keep(&self, model: &Trained) -> Result<Sha256Digest, ModelError> {
        let bytes = self.encode(&self.dir, model)?;
        let digest = Sha256Digest::of(&bytes);
        let path = self.path(digest);
        self.prepare()?;
        let _lock = self.lock()?;
        if !path.exists() {
            let name = format!("{digest}.json");
            write_atomic(&self.dir, &name, &bytes).map_err(|source| failed(&path, source))?;
        }
        Ok(digest)
    }

    pub fn read(&self, digest: Sha256Digest) -> Result<Trained, ModelError> {
        let path = self.path(digest);
        let bytes = match read_bounded(&path, MAX_BYTES) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(ModelError::Unknown(digest));
            }
            Err(source) => return Err(failed(&path, source)),
        };
        if Sha256Digest::of(&bytes) != digest {
            return Err(damaged(&path, "it is not the model of its name"));
        }
        decode(&path, &bytes)
    }

    /// Puts a model in force, if it is for these forecasts.
    pub fn choose(&self, digest: Sha256Digest, wanted: Wanted<'_>) -> Result<(), ModelError> {
        self.read(digest)?.check(wanted)?;
        let _lock = self.lock()?;
        let mut chosen = self.chosen()?;
        if chosen.models.last() != Some(&digest) {
            chosen.models.push(digest);
            self.write(&chosen)?;
        }
        Ok(())
    }

    /// Returns to the model before. Without one the forecasts stay uncorrected.
    pub fn go_back(&self) -> Result<Option<Sha256Digest>, ModelError> {
        if !self.dir.is_dir() {
            return Err(ModelError::NothingChosen);
        }
        let _lock = self.lock()?;
        let mut chosen = self.chosen()?;
        chosen.models.pop().ok_or(ModelError::NothingChosen)?;
        self.write(&chosen)?;
        Ok(chosen.models.last().copied())
    }

    /// The last choice, whether it still fits or not.
    pub fn last_chosen(&self) -> Result<Option<Sha256Digest>, ModelError> {
        Ok(self.chosen()?.models.last().copied())
    }

    /// The model in force. One that does not fit is an error and is never replaced by an
    /// earlier one: that has to be decided by a person.
    pub fn in_force(
        &self,
        wanted: Wanted<'_>,
    ) -> Result<Option<(Sha256Digest, Trained)>, ModelError> {
        let Some(digest) = self.last_chosen()? else {
            return Ok(None);
        };
        let model = self.read(digest)?;
        model.check(wanted)?;
        Ok(Some((digest, model)))
    }

    fn path(&self, digest: Sha256Digest) -> PathBuf {
        self.dir.join(format!("{digest}.json"))
    }

    fn prepare(&self) -> Result<(), ModelError> {
        fs::create_dir_all(&self.dir)
            .and_then(|()| self.dir.parent().map_or(Ok(()), sync_dir))
            .map_err(|source| failed(&self.dir, source))
    }

    fn lock(&self) -> Result<FileLock, ModelError> {
        Ok(FileLock::acquire(&self.dir.join(LOCK))?)
    }

    fn chosen(&self) -> Result<Chosen, ModelError> {
        let path = self.dir.join(CHOSEN);
        match read_bounded(&path, MAX_BYTES) {
            Ok(bytes) => {
                let chosen: Chosen = serde_json::from_slice(&bytes)
                    .map_err(|error| damaged(&path, error.to_string()))?;
                if chosen.version != VERSION {
                    return Err(damaged(&path, "its version is not known"));
                }
                Ok(chosen)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Chosen {
                version: VERSION,
                models: Vec::new(),
            }),
            Err(source) => Err(failed(&path, source)),
        }
    }

    fn write(&self, chosen: &Chosen) -> Result<(), ModelError> {
        let path = self.dir.join(CHOSEN);
        let bytes =
            serde_json::to_vec(chosen).map_err(|error| damaged(&path, error.to_string()))?;
        write_atomic(&self.dir, CHOSEN, &bytes).map_err(|source| failed(&path, source))
    }

    fn encode(&self, path: &Path, model: &Trained) -> Result<Vec<u8>, ModelError> {
        let kept = Kept {
            version: VERSION,
            model,
        };
        serde_json::to_vec_pretty(&kept).map_err(|error| damaged(path, error.to_string()))
    }
}

fn decode(path: &Path, bytes: &[u8]) -> Result<Trained, ModelError> {
    #[derive(Deserialize)]
    struct Head {
        version: u32,
    }
    let head: Head =
        serde_json::from_slice(bytes).map_err(|error| damaged(path, error.to_string()))?;
    if head.version != VERSION {
        return Err(damaged(path, "its version is not known"));
    }
    let kept: Kept<Trained> =
        serde_json::from_slice(bytes).map_err(|error| damaged(path, error.to_string()))?;
    Ok(kept.model)
}

fn failed(path: &Path, source: io::Error) -> ModelError {
    ModelError::Io {
        path: path.to_owned(),
        source,
    }
}

fn damaged(path: &Path, reason: impl Into<String>) -> ModelError {
    ModelError::Damaged {
        path: path.to_owned(),
        reason: reason.into(),
    }
}
