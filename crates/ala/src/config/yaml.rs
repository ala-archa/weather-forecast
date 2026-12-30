use std::fmt;
use std::fs::File;
use std::io::Read;
use std::path::Path;

use serde::de::DeserializeOwned;
use serde_saphyr::{Budget, DuplicateKeyPolicy, MergeKeyPolicy, NonFiniteFloatPolicy, Options};
use sha2::{Digest, Sha256};

const MAX_FILE_BYTES: u64 = 64 * 1024;

/// SHA-256 of the exact bytes of a configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileDigest([u8; 32]);

impl fmt::Display for FileDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

pub(super) struct Document<T> {
    pub(super) value: T,
    pub(super) digest: FileDigest,
}

/// Reads and parses one file, the error is a message without file contents.
pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Document<T>, String> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_end(&mut bytes))
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(format!("file is larger than {MAX_FILE_BYTES} bytes"));
    }
    let value = serde_saphyr::from_slice_with_options(&bytes, strict_options())
        .map_err(|error| error.to_string())?;
    let digest = FileDigest(Sha256::digest(&bytes).into());
    Ok(Document { value, digest })
}

fn strict_options() -> Options {
    let mut budget = Budget::default();
    // Aliases need an anchor, so this forbids both.
    budget.max_anchors = 0;
    serde_saphyr::options! {
        budget: Some(budget),
        duplicate_keys: DuplicateKeyPolicy::Error,
        merge_keys: MergeKeyPolicy::Error,
        reject_unsupported_tags: true,
        strict_booleans: true,
        no_schema: true,
        non_finite_float_policy: NonFiniteFloatPolicy::RejectAlways,
        // Snippets would copy file contents, such as a camera address, into logs.
        with_snippet: false,
    }
}
