use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::{read_bounded, write_atomic};
use crate::domain::Mode;

const FILE_NAME: &str = "owner.json";
const MAX_BYTES: u64 = 4096;

#[derive(Debug, Error)]
pub enum OwnerError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: io::Error },
    #[error("{} belongs to {found}", path.display())]
    Foreign { path: PathBuf, found: Box<Owner> },
    #[error("{} holds nothing of {wanted} yet, state_stream is only for a directory that does", path.display())]
    Unmarked { path: PathBuf, wanted: Box<Owner> },
}

/// Whose data a state directory holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Owner {
    pub node: String,
    pub mode: Mode,
    pub stream: String,
}

impl std::fmt::Display for Owner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} stream {}", self.mode, self.node, self.stream)
    }
}

impl Owner {
    /// Marks an unmarked directory, refuses one that is marked by another owner.
    ///
    /// The caller has to hold the lock of the directory.
    pub fn claim(&self, dir: &Path) -> Result<(), OwnerError> {
        self.check(dir, true)
    }

    /// Accepts only a directory that has this owner already. An empty one would begin the
    /// history of the observations anew, and nobody would notice.
    pub fn recognise(&self, dir: &Path) -> Result<(), OwnerError> {
        self.check(dir, false)
    }

    fn check(&self, dir: &Path, may_be_new: bool) -> Result<(), OwnerError> {
        let path = dir.join(FILE_NAME);
        let io_error = |source| OwnerError::Io {
            path: path.clone(),
            source,
        };
        match read_bounded(&path, MAX_BYTES) {
            Ok(bytes) => {
                let found: Self =
                    serde_json::from_slice(&bytes).map_err(|error| io_error(error.into()))?;
                if &found == self {
                    Ok(())
                } else {
                    Err(OwnerError::Foreign {
                        path: dir.to_owned(),
                        found: Box::new(found),
                    })
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && !may_be_new => {
                Err(OwnerError::Unmarked {
                    path: dir.to_owned(),
                    wanted: Box::new(self.clone()),
                })
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let bytes = serde_json::to_vec(self).map_err(|error| io_error(error.into()))?;
                write_atomic(dir, FILE_NAME, &bytes).map_err(io_error)
            }
            Err(error) => Err(io_error(error)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_never_changes_its_owner() {
        let dir = std::env::temp_dir().join(format!("ala-owner-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let owner = |node: &str, mode, stream: &str| Owner {
            node: node.to_owned(),
            mode,
            stream: stream.to_owned(),
        };
        let lab = owner("valley", Mode::Synthetic, "a");
        assert!(matches!(
            lab.recognise(&dir),
            Err(OwnerError::Unmarked { .. })
        ));
        assert!(!dir.join(FILE_NAME).exists());
        lab.claim(&dir).unwrap();
        lab.claim(&dir).unwrap();
        lab.recognise(&dir).unwrap();
        for other in [
            owner("valley", Mode::Operational, "a"),
            owner("valley", Mode::Shadow, "a"),
            owner("edge", Mode::Synthetic, "a"),
            owner("valley", Mode::Synthetic, "b"),
        ] {
            assert!(matches!(other.claim(&dir), Err(OwnerError::Foreign { .. })));
            assert!(matches!(
                other.recognise(&dir),
                Err(OwnerError::Foreign { .. })
            ));
        }
        std::fs::write(dir.join(FILE_NAME), "{}").unwrap();
        assert!(matches!(lab.claim(&dir), Err(OwnerError::Io { .. })));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
