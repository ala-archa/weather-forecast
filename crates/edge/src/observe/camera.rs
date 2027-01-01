//! Keeps the last good frame of the camera on the disk of the node.
//!
//! The frames are taken by another program of the hut, whose server describes the last
//! one: the camera itself does not stand one more client. Nothing here is sent to the
//! valley or used in a forecast. The map shows the frame only when the settings allow it.

pub mod jpeg;

use std::error::Error;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use ala::config::{EdgeSettings, Loaded, LocalUrl};
use ala::domain::{Sha256Digest, UtcInstant};
use ala::node::{SharedClock, log};
use ala::store::{free_bytes, read_bounded, write_atomic};

use super::fetch::{FetchError, Fetcher};

const PERIOD: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(20);
const CONTRACT_VERSION: u32 = 1;
const DESCRIPTION_MAX_BYTES: usize = 4 << 10;
/// Ten times more than a frame of today.
const FRAME_MAX_BYTES: usize = 2 << 20;
/// Digits are marked with `0`, all other characters must match literally.
const NAME_SHAPE: &[u8] = b"0000-00-00__00-00-00.jpg";
const DIRECTORY: &str = "camera";
const KEPT: &str = "frame.json";

/// No message names the address or repeats what the server has sent.
#[derive(Debug, Error)]
pub enum CameraError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error("the description of the frame cannot be understood")]
    Description,
    #[error("the frame has an unexpected name")]
    Name,
    #[error("the time of the node is unknown")]
    Clock,
    #[error("the frame is from the future")]
    Future,
    #[error("the frame is out of date")]
    Old,
    #[error("the frame is older than the one before")]
    Backwards,
    #[error(transparent)]
    Jpeg(#[from] jpeg::JpegError),
    #[error("there is not enough space for the frame")]
    NoSpace,
    #[error("the kept frame does not fit its description")]
    Damaged,
    #[error("the frame cannot be kept: {0}")]
    Io(#[from] io::Error),
}

/// Answer of the server. It may tell more in the same version.
#[derive(Debug, Deserialize)]
struct Description {
    contract_version: u32,
    captured_at: String,
    frame: String,
}

/// The last good frame. Its file is named after the digest, so this description always
/// belongs to the file it was written with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    /// Under this name the server has shown it last.
    name: String,
    captured_at: UtcInstant,
    received_at: UtcInstant,
    sha256: Sha256Digest,
    width: u16,
    height: u16,
    is_night: bool,
    /// How many times in a row the same picture came instead of a new one.
    repeats: u32,
}

impl Kept {
    fn file(&self) -> String {
        format!("{}.jpg", self.sha256)
    }

    fn read(dir: &Path) -> Result<Option<Self>, CameraError> {
        let text = match read_bounded(&dir.join(KEPT), DESCRIPTION_MAX_BYTES as u64) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            text => text?,
        };
        let kept = serde_json::from_slice(&text).map_err(|_| CameraError::Damaged)?;
        Ok(Some(kept))
    }

    fn picture(&self, dir: &Path) -> Result<Vec<u8>, CameraError> {
        let bytes = read_bounded(&dir.join(self.file()), FRAME_MAX_BYTES as u64)?;
        if Sha256Digest::of(&bytes) != self.sha256 {
            return Err(CameraError::Damaged);
        }
        Ok(bytes)
    }
}

/// For how long a frame counts.
#[derive(Debug, Clone, Copy)]
struct Term {
    clock_error_s: u32,
    ttl_s: u32,
}

impl Term {
    fn new(config: &Loaded<EdgeSettings>) -> Self {
        Self {
            clock_error_s: config.project.clock.clock_error_s,
            ttl_s: config.node.local.frame_ttl_h * 3600,
        }
    }

    fn is_current(self, captured_at: UtcInstant, now: UtcInstant) -> bool {
        self.is_fresh(captured_at, now) && !self.is_future(captured_at, now)
    }

    fn is_fresh(self, captured_at: UtcInstant, now: UtcInstant) -> bool {
        now.nanos_since(captured_at) <= nanos(self.ttl_s)
    }

    fn is_future(self, captured_at: UtcInstant, now: UtcInstant) -> bool {
        captured_at.nanos_since(now) > nanos(self.clock_error_s)
    }
}

/// The last frame for the map, another process that only reads.
#[derive(Debug)]
pub struct LastFrame {
    dir: PathBuf,
    term: Term,
}

/// What the map tells about the frame.
#[derive(Debug, Serialize)]
pub struct FrameDescription {
    captured_at: UtcInstant,
    sha256: Sha256Digest,
    width: u16,
    height: u16,
    is_night: bool,
    ttl_s: u32,
}

impl LastFrame {
    /// Absent unless the settings allow to show it.
    pub fn open(config: &Loaded<EdgeSettings>) -> Option<Self> {
        config.node.local.frames_public.then(|| Self {
            dir: config.node.root.join(DIRECTORY),
            term: Term::new(config),
        })
    }

    /// Absent when there is none or it does not count any more.
    pub fn describe(&self, now: UtcInstant) -> Result<Option<FrameDescription>, CameraError> {
        Ok(self.current(now)?.map(|kept| FrameDescription {
            captured_at: kept.captured_at,
            sha256: kept.sha256,
            width: kept.width,
            height: kept.height,
            is_night: kept.is_night,
            ttl_s: self.term.ttl_s,
        }))
    }

    /// Absent as well when another frame has taken its place.
    pub fn picture(
        &self,
        sha256: Sha256Digest,
        now: UtcInstant,
    ) -> Result<Option<Vec<u8>>, CameraError> {
        let Some(kept) = self.current(now)?.filter(|kept| kept.sha256 == sha256) else {
            return Ok(None);
        };
        match kept.picture(&self.dir) {
            // Replaced between the two readings.
            Err(CameraError::Io(error)) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            picture => picture.map(Some),
        }
    }

    fn current(&self, now: UtcInstant) -> Result<Option<Kept>, CameraError> {
        let kept = Kept::read(&self.dir)?;
        Ok(kept.filter(|kept| self.term.is_current(kept.captured_at, now)))
    }
}

/// Starts a thread of its own when the camera is switched on, so that no trouble with it
/// reaches the journal, the releases or the map.
pub fn start(config: &Loaded<EdgeSettings>, clock: Arc<SharedClock>) -> Result<(), Box<dyn Error>> {
    let local = &config.node.local;
    // The settings are refused when the camera is on without an address.
    let (true, Some(url)) = (local.frames_enabled, local.camera_url.clone()) else {
        return Ok(());
    };
    let mut camera = Camera {
        url,
        fetcher: Fetcher::new(TIMEOUT)?,
        dir: config.node.root.join(DIRECTORY),
        reserve: u64::from(config.node.map.min_free_mib) << 20,
        term: Term::new(config),
        last: None,
        problem: None,
        is_current: false,
    };
    thread::Builder::new()
        .name("camera".into())
        .spawn(move || {
            camera.open();
            loop {
                camera.look(|| clock.trusted());
                thread::sleep(PERIOD);
            }
        })?;
    Ok(())
}

struct Camera {
    url: LocalUrl,
    fetcher: Fetcher,
    dir: PathBuf,
    /// Space that must stay free.
    reserve: u64,
    term: Term,
    last: Option<Kept>,
    /// The last reported problem, it is not repeated in the log.
    problem: Option<String>,
    /// Whether the last frame still counted when it was looked at.
    is_current: bool,
}

impl Camera {
    /// Continues with the frame that was kept before the start.
    fn open(&mut self) {
        match self.kept() {
            Ok(kept) => self.last = kept,
            Err(error) => log("camera", error),
        }
    }

    fn kept(&self) -> Result<Option<Kept>, CameraError> {
        let Some(kept) = Kept::read(&self.dir)? else {
            return Ok(None);
        };
        kept.picture(&self.dir)?;
        Ok(Some(kept))
    }

    /// Asks for a new frame and tells in the log only what has changed.
    fn look(&mut self, clock: impl Fn() -> Option<UtcInstant>) {
        match self.take(&clock) {
            Ok(()) => {
                if self.problem.take().is_some() {
                    log("camera", "works again");
                }
            }
            Err(error) => {
                let problem = error.to_string();
                if self.problem.as_ref() != Some(&problem) {
                    log("camera", &problem);
                    self.problem = Some(problem);
                }
            }
        }
        let Some(now) = clock() else { return };
        let is_current = self
            .last
            .as_ref()
            .is_some_and(|last| self.term.is_current(last.captured_at, now));
        if is_current != self.is_current {
            let state = if is_current {
                "is current"
            } else {
                "is out of date"
            };
            log("camera", format_args!("the last frame {state}"));
            self.is_current = is_current;
        }
    }

    fn take(&mut self, clock: impl Fn() -> Option<UtcInstant>) -> Result<(), CameraError> {
        let now = clock().ok_or(CameraError::Clock)?;
        let (name, captured_at) = self.describe()?;
        if self.term.is_future(captured_at, now) {
            return Err(CameraError::Future);
        }
        // A frame that was kept by a wrong clock must not stop those after it.
        let last = self.last.clone();
        let last = last.filter(|last| !self.term.is_future(last.captured_at, now));
        if let Some(last) = last.as_ref() {
            // The server never changes a frame under the same name.
            if last.name == name {
                return self.repeat(last, name);
            }
            if captured_at <= last.captured_at {
                return Err(CameraError::Backwards);
            }
        }
        if !self.term.is_fresh(captured_at, now) {
            return Err(CameraError::Old);
        }
        let address = self.url.expose().join(&format!("frame/{name}"));
        let address = address.map_err(|_| FetchError::Address)?;
        let bytes = self.fetcher.get(&address, FRAME_MAX_BYTES)?;
        let sha256 = Sha256Digest::of(&bytes);
        // A camera that hangs shows the same picture with new times. It grows old.
        if let Some(last) = last.as_ref().filter(|last| last.sha256 == sha256) {
            return self.repeat(last, name);
        }
        let picture = jpeg::examine(&bytes)?;
        let kept = Kept {
            name,
            captured_at,
            received_at: clock().ok_or(CameraError::Clock)?,
            sha256,
            width: picture.width,
            height: picture.height,
            is_night: picture.is_night,
            repeats: 0,
        };
        self.keep(kept, Some(&bytes))
    }

    fn describe(&self) -> Result<(String, UtcInstant), CameraError> {
        let text = self.fetcher.get(self.url.expose(), DESCRIPTION_MAX_BYTES)?;
        let found: Description =
            serde_json::from_slice(&text).map_err(|_| CameraError::Description)?;
        if found.contract_version != CONTRACT_VERSION {
            return Err(CameraError::Description);
        }
        // It becomes a part of an address, so nothing but the expected form may pass.
        let is_name = found.frame.len() == NAME_SHAPE.len()
            && found
                .frame
                .bytes()
                .zip(NAME_SHAPE)
                .all(|(byte, &expected)| match expected {
                    b'0' => byte.is_ascii_digit(),
                    literal => byte == literal,
                });
        if !is_name {
            return Err(CameraError::Name);
        }
        let captured_at =
            UtcInstant::from_rfc3339(&found.captured_at).map_err(|_| CameraError::Description)?;
        Ok((found.frame, captured_at))
    }

    fn repeat(&mut self, last: &Kept, name: String) -> Result<(), CameraError> {
        let repeats = last.repeats.saturating_add(1);
        let last = last.clone();
        self.keep(
            Kept {
                name,
                repeats,
                ..last
            },
            None,
        )
    }

    /// Replaces the last frame. The description is written after the picture, so a power
    /// loss leaves either the old frame or the new one.
    fn keep(&mut self, kept: Kept, bytes: Option<&[u8]>) -> Result<(), CameraError> {
        fs::create_dir_all(&self.dir)?;
        let size = bytes.map_or(0, <[u8]>::len) + DESCRIPTION_MAX_BYTES;
        if free_bytes(&self.dir)? < self.reserve.saturating_add(size as u64) {
            return Err(CameraError::NoSpace);
        }
        let file = kept.file();
        if let Some(bytes) = bytes {
            write_atomic(&self.dir, &file, bytes)?;
        }
        let text = serde_json::to_vec(&kept).map_err(io::Error::from)?;
        write_atomic(&self.dir, KEPT, &text)?;
        self.last = Some(kept);
        for entry in fs::read_dir(&self.dir)? {
            let entry = entry?;
            let name = entry.file_name();
            if name != KEPT && name != file.as_str() {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

fn nanos(seconds: u32) -> i128 {
    i128::from(seconds) * 1_000_000_000
}

#[cfg(test)]
mod tests;
