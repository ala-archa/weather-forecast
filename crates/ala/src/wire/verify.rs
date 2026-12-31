use std::io;

use thiserror::Error;

use super::consistency::check_hour;
use super::{InconsistentCell, Manifest, Object, ObjectEntry, ObjectError, ObjectId};

#[derive(Debug, Error)]
pub enum VerifyError {
    #[error("object {0} is missing")]
    Missing(ObjectId),
    #[error("cannot read object {id}: {source}")]
    Read { id: ObjectId, source: io::Error },
    #[error("object {id}: {source}")]
    Invalid { id: ObjectId, source: ObjectError },
    #[error("object {id}: {source}")]
    Inconsistent {
        id: ObjectId,
        source: InconsistentCell,
    },
}

/// Release whose objects are all present, intact and consistent. Only such a release may be shown.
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
        let mode = manifest.release().mode;
        let mut terrain = None;
        for entry in manifest.objects() {
            let id = entry.id;
            let bytes = read(entry).map_err(|source| match source.kind() {
                io::ErrorKind::NotFound => VerifyError::Missing(id),
                _ => VerifyError::Read { id, source },
            })?;
            let object = entry
                .unpack(&bytes)
                .map_err(|source| VerifyError::Invalid { id, source })?;
            match object {
                Object::Static(planes) => terrain = Some(planes),
                Object::Hour(planes) => {
                    // A manifest always starts with the terrain.
                    let terrain = terrain
                        .as_ref()
                        .ok_or(VerifyError::Missing(ObjectId::Static))?;
                    check_hour(mode, terrain, &planes)
                        .map_err(|source| VerifyError::Inconsistent { id, source })?;
                }
            }
        }
        Ok(Self { manifest })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
}
