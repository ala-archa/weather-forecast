use std::fmt;
use std::io::{self, Read};
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;
use zstd::stream::read::Decoder;
use zstd::zstd_safe::{FrameHeaderStatus, get_frame_header, zstd_sys::ZSTD_FrameType_e};

use super::{Hour, PlaneError, Static};
use crate::domain::{Sha256Digest, serde_as_text};

/// Bounds of the number of hours in a release.
pub const MIN_HOURS: u32 = 72;
pub const MAX_HOURS: u32 = 84;
/// Largest compressed object, a little more than an hour that cannot be compressed.
pub const OBJECT_MAX_BYTES: u32 = 2_100_000;

const LEVEL: i32 = 3;
const WINDOW_LOG: u32 = 21;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{0:?} is not \"static\" or \"h000\" to \"h083\"")]
pub struct ObjectIdError(String);

/// Name of an object, ordered as in a manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum ObjectId {
    Static,
    Hour(HourOffset),
}

/// Hours from the anchor of the release.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct HourOffset(u32);

impl ObjectId {
    pub fn hour(offset: u32) -> Option<Self> {
        (offset < MAX_HOURS).then_some(Self::Hour(HourOffset(offset)))
    }

    /// The object that must stand at this place of a manifest.
    pub fn at(position: usize) -> Option<Self> {
        match position.checked_sub(1) {
            None => Some(Self::Static),
            Some(offset) => u32::try_from(offset).ok().and_then(Self::hour),
        }
    }

    /// Exact size before compression.
    pub fn raw_bytes(self) -> usize {
        match self {
            Self::Static => Static::BYTES,
            Self::Hour(_) => Hour::BYTES,
        }
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Static => f.write_str("static"),
            Self::Hour(HourOffset(offset)) => write!(f, "h{offset:03}"),
        }
    }
}

impl FromStr for ObjectId {
    type Err = ObjectIdError;

    fn from_str(text: &str) -> Result<Self, ObjectIdError> {
        let offset = || {
            let digits = text.strip_prefix('h')?;
            let exact = digits.len() == 3 && digits.bytes().all(|byte| byte.is_ascii_digit());
            exact.then(|| digits.parse().ok()).flatten()
        };
        match text {
            "static" => Some(Self::Static),
            _ => offset().and_then(Self::hour),
        }
        .ok_or_else(|| ObjectIdError(text.to_owned()))
    }
}

serde_as_text!(ObjectId);

/// What a manifest says about one object.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ObjectEntry {
    pub id: ObjectId,
    /// Size after compression.
    pub bytes: u32,
    pub raw_bytes: usize,
    /// Digest of the compressed bytes.
    pub sha256: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Object {
    Static(Static),
    Hour(Hour),
}

#[derive(Debug, Error)]
pub enum PackError {
    #[error("hour {0} is outside of a release")]
    Offset(u32),
    #[error("compression failed")]
    Zstd(#[from] io::Error),
    #[error("{0} is too large after compression")]
    TooLarge(ObjectId),
}

/// Compressed object with its description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Packed {
    pub entry: ObjectEntry,
    pub bytes: Vec<u8>,
}

impl Packed {
    pub fn of_static(planes: &Static) -> Result<Self, PackError> {
        Self::new(ObjectId::Static, planes.as_bytes())
    }

    pub fn of_hour(offset: u32, planes: &Hour) -> Result<Self, PackError> {
        let id = ObjectId::hour(offset).ok_or(PackError::Offset(offset))?;
        Self::new(id, planes.as_bytes())
    }

    fn new(id: ObjectId, raw: &[u8]) -> Result<Self, PackError> {
        let mut compressor = zstd::bulk::Compressor::new(LEVEL)?;
        compressor.include_checksum(true)?;
        let bytes = compressor.compress(raw)?;
        let size = u32::try_from(bytes.len())
            .ok()
            .filter(|&size| size <= OBJECT_MAX_BYTES)
            .ok_or(PackError::TooLarge(id))?;
        let entry = ObjectEntry {
            id,
            bytes: size,
            raw_bytes: raw.len(),
            sha256: Sha256Digest::of(&bytes),
        };
        Ok(Self { entry, bytes })
    }
}

#[derive(Debug, Error)]
pub enum ObjectError {
    #[error("compressed object has {actual} bytes instead of {expected}")]
    Length { expected: u32, actual: usize },
    #[error("SHA-256 does not match the manifest")]
    Digest,
    #[error("not a plain Zstd frame")]
    NotAFrame,
    #[error("Zstd window of {0} bytes is too large")]
    Window(u64),
    #[error("Zstd dictionaries are not used")]
    Dictionary,
    #[error("Zstd frame is damaged or incomplete: {0}")]
    Frame(#[source] io::Error),
    #[error("frame has more than {0} bytes of data")]
    TooMuchData(usize),
    #[error("{0} bytes follow the frame")]
    Tail(usize),
    #[error(transparent)]
    Planes(#[from] PlaneError),
}

impl ObjectEntry {
    /// Checks and decodes the compressed bytes of this object.
    ///
    /// Memory is bounded by the sizes of the format, not by what the bytes claim.
    pub fn unpack(&self, bytes: &[u8]) -> Result<Object, ObjectError> {
        if u32::try_from(bytes.len()) != Ok(self.bytes) {
            return Err(ObjectError::Length {
                expected: self.bytes,
                actual: bytes.len(),
            });
        }
        if Sha256Digest::of(bytes) != self.sha256 {
            return Err(ObjectError::Digest);
        }
        let raw = inflate(bytes, self.id.raw_bytes())?;
        Ok(match self.id {
            ObjectId::Static => Object::Static(Static::decode(raw)?),
            ObjectId::Hour(_) => Object::Hour(Hour::decode(raw)?),
        })
    }
}

fn inflate(bytes: &[u8], size: usize) -> Result<Vec<u8>, ObjectError> {
    let header = match get_frame_header(bytes) {
        Ok(FrameHeaderStatus::Complete(header))
            if header.frameType == ZSTD_FrameType_e::ZSTD_frame =>
        {
            header
        }
        _ => return Err(ObjectError::NotAFrame),
    };
    // The decoder ignores its own limit when the output buffer holds the whole frame.
    if header.windowSize > 1 << WINDOW_LOG {
        return Err(ObjectError::Window(header.windowSize));
    }
    if header.dictID != 0 {
        return Err(ObjectError::Dictionary);
    }

    let mut decoder = Decoder::with_buffer(bytes)
        .map_err(ObjectError::Frame)?
        .single_frame();
    decoder
        .window_log_max(WINDOW_LOG)
        .map_err(ObjectError::Frame)?;
    let mut raw = vec![0; size];
    decoder.read_exact(&mut raw).map_err(ObjectError::Frame)?;
    // Also reads the end of the frame with its checksum.
    if decoder.read(&mut [0]).map_err(ObjectError::Frame)? != 0 {
        return Err(ObjectError::TooMuchData(size));
    }
    decoder.finish_frame().map_err(ObjectError::Frame)?;
    match decoder.into_inner() {
        [] => Ok(raw),
        tail => Err(ObjectError::Tail(tail.len())),
    }
}
