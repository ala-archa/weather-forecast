use std::io;

use thiserror::Error;

use super::{Manifest, ObjectEntry, ObjectError, ObjectId};

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("object {0} is missing")]
    Missing(ObjectId),
    #[error("cannot read object {id}")]
    Read {
        id: ObjectId,
        #[source]
        source: io::Error,
    },
    #[error("object {id} is not valid")]
    Invalid {
        id: ObjectId,
        #[source]
        source: ObjectError,
    },
}

/// Release whose objects are all present and intact. Only such a release may be shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedRelease {
    manifest: Manifest,
}

impl VerifiedRelease {
    /// Reads the compressed objects one at a time.
    ///
    /// `read` must not return more than the size given in the entry, longer data are
    /// refused only after they have been read.
    pub fn check(
        manifest: Manifest,
        mut read: impl FnMut(&ObjectEntry) -> io::Result<Vec<u8>>,
    ) -> Result<Self, VerifyError> {
        for entry in manifest.objects() {
            let id = entry.id;
            let bytes = read(entry).map_err(|source| match source.kind() {
                io::ErrorKind::NotFound => VerifyError::Missing(id),
                _ => VerifyError::Read { id, source },
            })?;
            entry
                .unpack(&bytes)
                .map_err(|source| VerifyError::Invalid { id, source })?;
        }
        Ok(Self { manifest })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
}
