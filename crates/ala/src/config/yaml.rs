use std::path::Path;

use serde::de::DeserializeOwned;
use serde_saphyr::{Budget, DuplicateKeyPolicy, MergeKeyPolicy, NonFiniteFloatPolicy, Options};

use crate::domain::Sha256Digest;
use crate::store::files::read_bounded;

const MAX_FILE_BYTES: u64 = 64 * 1024;

pub(super) struct Document<T> {
    pub(super) value: T,
    pub(super) digest: Sha256Digest,
    pub(super) bytes: Vec<u8>,
}

/// Reads and parses one file, the error is a message without file contents.
pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Document<T>, String> {
    let bytes = read_bounded(path, MAX_FILE_BYTES).map_err(|error| error.to_string())?;
    let value = serde_saphyr::from_slice_with_options(&bytes, strict_options())
        .map_err(|error| error.to_string())?;
    let digest = Sha256Digest::of(&bytes);
    Ok(Document {
        value,
        digest,
        bytes,
    })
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
