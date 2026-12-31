use std::collections::HashSet;
use std::io;
use std::path::{Component, Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::domain::{Origin, Quality, Record, RecordKey, Sha256Digest, SourceId, UtcInstant};
use crate::store::files::read_bounded;

const INDEX_NAME: &str = "index.json";
const INDEX_SCHEMA: u32 = 1;
const MAX_INDEX_BYTES: u64 = 1024 * 1024;
/// Same limit as one message of a model provider.
const MAX_ITEM_BYTES: u64 = 32_000_000;
const MAX_TOTAL_BYTES: u64 = 256_000_000;

#[derive(Debug, Error)]
pub enum LocalError {
    #[error("{0}: {1}")]
    Read(String, io::Error),
    #[error("{INDEX_NAME}: {0}")]
    Index(serde_json::Error),
    #[error("{INDEX_NAME}: unsupported schema {0}")]
    Schema(u32),
    #[error("{INDEX_NAME}: {0} {1} is listed twice")]
    Repeated(SourceId, RecordKey),
    #[error("{0:?} is not a regular file of the source directory")]
    ForeignFile(String),
    #[error("source directory holds more than {MAX_TOTAL_BYTES} bytes")]
    TooLarge,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalItem {
    pub record: Record,
    pub content: Vec<u8>,
}

/// Directory with files and an `index.json` describing them.
///
/// The index has no arrival times: they are assigned on admission. Everything read
/// here is marked as demo data.
#[derive(Debug, Clone)]
pub struct LocalSource {
    dir: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Index {
    schema: u32,
    items: Vec<IndexItem>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IndexItem {
    source: SourceId,
    key: RecordKey,
    version: Option<u64>,
    observed_at: Option<UtcInstant>,
    /// Good unless stated otherwise.
    quality: Option<Quality>,
    file: String,
}

impl LocalSource {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// Reads the whole directory, any problem rejects all of it.
    pub fn read(&self) -> Result<Vec<LocalItem>, LocalError> {
        let index: Index =
            serde_json::from_slice(&self.read_index()?).map_err(LocalError::Index)?;
        if index.schema != INDEX_SCHEMA {
            return Err(LocalError::Schema(index.schema));
        }
        let mut seen = HashSet::new();
        let mut left = MAX_TOTAL_BYTES;
        let mut items = Vec::new();
        for item in index.items {
            if !seen.insert((item.source.clone(), item.key.clone())) {
                return Err(LocalError::Repeated(item.source, item.key));
            }
            let content = self.read_item(&item.file)?;
            left = left
                .checked_sub(content.len() as u64)
                .ok_or(LocalError::TooLarge)?;
            items.push(LocalItem {
                record: Record {
                    version: item.version,
                    quality: item.quality.unwrap_or(Quality::Ok),
                    ..Record::describe(
                        Origin::Demo,
                        item.source,
                        item.key,
                        item.observed_at,
                        &content,
                    )
                },
                content,
            });
        }
        Ok(items)
    }

    /// Changes together with the index, so an unchanged directory is not read again.
    pub fn revision(&self) -> Result<Sha256Digest, LocalError> {
        Ok(Sha256Digest::of(&self.read_index()?))
    }

    fn read_index(&self) -> Result<Vec<u8>, LocalError> {
        read_bounded(&self.dir.join(INDEX_NAME), MAX_INDEX_BYTES)
            .map_err(|error| LocalError::Read(INDEX_NAME.to_owned(), error))
    }

    fn read_item(&self, name: &str) -> Result<Vec<u8>, LocalError> {
        let mut components = Path::new(name).components();
        let is_plain = matches!(
            (components.next(), components.next()),
            (Some(Component::Normal(only)), None) if only == name
        );
        if !is_plain {
            return Err(LocalError::ForeignFile(name.to_owned()));
        }
        let path = self.dir.join(name);
        let read_error = |error| LocalError::Read(name.to_owned(), error);
        // Does not follow a symbolic link, which could lead outside.
        if !path.symlink_metadata().map_err(read_error)?.is_file() {
            return Err(LocalError::ForeignFile(name.to_owned()));
        }
        read_bounded(&path, MAX_ITEM_BYTES).map_err(read_error)
    }
}
