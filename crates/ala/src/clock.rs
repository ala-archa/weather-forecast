//! Sources of time and detection of clock changes.

use std::ffi::OsStr;
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::time::{ClockId, clock_gettime};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::{TimeError, UtcInstant, UtcSecond};
use crate::store::files::{read_bounded, write_atomic};

const NANOS_PER_SECOND: u128 = 1_000_000_000;

#[derive(Debug, Error)]
pub enum ClockError {
    #[error("system clock is outside of the supported range")]
    OutOfRange,
    #[error("clock has not been set since the start of the machine")]
    NotSynced,
    #[error("clock jumped by {0} s and cannot be trusted")]
    Jumped(i64),
    #[error("{}: {source}", path.display())]
    File { path: PathBuf, source: io::Error },
}

impl From<TimeError> for ClockError {
    fn from(_: TimeError) -> Self {
        Self::OutOfRange
    }
}

/// Wall clock and a clock that nobody can set, read together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockReading {
    pub utc: UtcInstant,
    pub since_boot: Duration,
}

pub trait Clock: fmt::Debug + Send + Sync {
    fn read(&self) -> Result<ClockReading, ClockError>;
}

impl<T: Clock + ?Sized> Clock for Arc<T> {
    fn read(&self) -> Result<ClockReading, ClockError> {
        (**self).read()
    }
}

/// Clock of the operating system.
#[derive(Debug, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn read(&self) -> Result<ClockReading, ClockError> {
        let wall = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| ClockError::OutOfRange)?;
        let seconds = i64::try_from(wall.as_secs()).map_err(|_| ClockError::OutOfRange)?;
        Ok(ClockReading {
            utc: UtcInstant::from_unix(seconds, wall.subsec_nanos())?,
            since_boot: since_boot(),
        })
    }
}

/// Time since the start of the machine, known with any wall clock. Unlike `Instant`, it
/// keeps running while the machine is suspended.
pub fn since_boot() -> Duration {
    // The kernel never reports a negative time here.
    Duration::try_from(clock_gettime(ClockId::Boottime)).unwrap_or_default()
}

/// Name of the current start of the machine, the same for all its processes.
pub fn boot_id() -> io::Result<String> {
    let bytes = read_bounded(Path::new("/proc/sys/kernel/random/boot_id"), 64)?;
    let text = String::from_utf8(bytes).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(text.trim_end().to_owned())
}

/// Clock of the lab and tests, moves only when told to.
#[derive(Debug)]
pub struct ManualClock(Mutex<ClockReading>);

impl ManualClock {
    pub fn new(utc: UtcSecond) -> Self {
        Self(Mutex::new(ClockReading {
            utc: utc.into(),
            since_boot: Duration::ZERO,
        }))
    }

    /// Lets time pass.
    pub fn advance(&self, seconds: u32) -> Result<(), ClockError> {
        let mut reading = self.lock();
        let passed = Duration::from_secs(u64::from(seconds));
        reading.utc = reading.utc.checked_add(passed)?;
        reading.since_boot += passed;
        Ok(())
    }

    /// Changes the wall clock without time passing.
    pub fn step(&self, seconds: i64) -> Result<(), ClockError> {
        let mut reading = self.lock();
        reading.utc = reading.utc.shifted(seconds)?;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, ClockReading> {
        // Every update is a plain assignment, a panic cannot leave it half done.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Clock for ManualClock {
    fn read(&self) -> Result<ClockReading, ClockError> {
        Ok(*self.lock())
    }
}

const MAX_CLOCK_FILE_BYTES: u64 = 1024;

/// Clock shared by all processes of the test stand.
///
/// Follows the system clock at a fixed distance. The file is read every time, so
/// the stand can let time pass for running processes.
#[derive(Debug, Clone)]
pub struct LabClock {
    file: PathBuf,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LabTime {
    /// Distance from the system clock when the stand was created.
    offset_s: i64,
    /// Time passed on request, moves both clocks.
    advanced_s: u64,
}

impl LabClock {
    pub fn open(file: impl Into<PathBuf>) -> Self {
        Self { file: file.into() }
    }

    /// Starts the clock at the given time, unless it runs already.
    pub fn create(file: impl Into<PathBuf>, start: UtcSecond) -> Result<Self, ClockError> {
        let clock = Self::open(file);
        match clock.load() {
            Ok(_) => {}
            Err(ClockError::File { source, .. }) if source.kind() == io::ErrorKind::NotFound => {
                clock.store(LabTime {
                    offset_s: start.unix() - SystemClock.read()?.utc.second().unix(),
                    advanced_s: 0,
                })?;
            }
            Err(error) => return Err(error),
        }
        Ok(clock)
    }

    /// Lets time pass for every process that uses the clock.
    pub fn advance(&self, seconds: u32) -> Result<(), ClockError> {
        let mut time = self.load()?;
        time.advanced_s = time
            .advanced_s
            .checked_add(u64::from(seconds))
            .ok_or(ClockError::OutOfRange)?;
        time.apply(SystemClock.read()?)?;
        self.store(time)
    }

    fn load(&self) -> Result<LabTime, ClockError> {
        let bytes =
            read_bounded(&self.file, MAX_CLOCK_FILE_BYTES).map_err(|error| self.failed(error))?;
        serde_json::from_slice(&bytes).map_err(|error| self.failed(error.into()))
    }

    fn store(&self, time: LabTime) -> Result<(), ClockError> {
        let bytes = serde_json::to_vec(&time).map_err(|error| self.failed(error.into()))?;
        let (Some(dir), Some(name)) = (
            self.file.parent(),
            self.file.file_name().and_then(OsStr::to_str),
        ) else {
            return Err(self.failed(io::ErrorKind::InvalidFilename.into()));
        };
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        write_atomic(dir, name, &bytes).map_err(|error| self.failed(error))
    }

    fn failed(&self, source: io::Error) -> ClockError {
        ClockError::File {
            path: self.file.clone(),
            source,
        }
    }
}

impl LabTime {
    fn apply(self, system: ClockReading) -> Result<ClockReading, ClockError> {
        let advanced = i64::try_from(self.advanced_s).map_err(|_| ClockError::OutOfRange)?;
        let shift = self
            .offset_s
            .checked_add(advanced)
            .ok_or(ClockError::OutOfRange)?;
        Ok(ClockReading {
            utc: system.utc.shifted(shift)?,
            since_boot: system
                .since_boot
                .checked_add(Duration::from_secs(self.advanced_s))
                .ok_or(ClockError::OutOfRange)?,
        })
    }
}

impl Clock for LabClock {
    fn read(&self) -> Result<ClockReading, ClockError> {
        self.load()?.apply(SystemClock.read()?)
    }
}

/// Whether something has set the clock since the machine was started.
///
/// A Raspberry Pi has no clock of its own and starts with the time of its last stop. The
/// service of time leaves a file once the clock is right, the file is gone after a restart
/// of the machine. The proof is not asked for again: without the network the kernel forgets
/// that it was synchronized in several hours, while the clock goes on well enough.
#[derive(Debug)]
pub struct Synced(Option<PathBuf>);

impl Synced {
    /// Without a file the clock is taken as it is.
    pub fn by(file: Option<&Path>) -> Self {
        Self(file.map(Path::to_path_buf))
    }

    pub fn check(&mut self) -> Result<(), ClockError> {
        if self.0.as_deref().is_some_and(|file| !file.is_file()) {
            return Err(ClockError::NotSynced);
        }
        self.0 = None;
        Ok(())
    }
}

/// Refuses time after the wall clock was changed.
///
/// Trust returns when the clock is set back, or with a new guard after a restart.
/// A clock that is already wrong at the start is not detected here, see `Synced`.
#[derive(Debug)]
pub struct ClockGuard {
    tolerance_s: u32,
    trusted: Option<ClockReading>,
}

impl ClockGuard {
    pub fn new(tolerance_s: u32) -> Self {
        Self {
            tolerance_s,
            trusted: None,
        }
    }

    /// Current time, if the clock can still be trusted.
    pub fn now(&mut self, clock: &(impl Clock + ?Sized)) -> Result<UtcInstant, ClockError> {
        let reading = clock.read()?;
        self.check(reading)?;
        Ok(reading.utc)
    }

    /// Judges a reading that has just been made.
    pub fn check(&mut self, reading: ClockReading) -> Result<(), ClockError> {
        if let Some(trusted) = self.trusted {
            let drift = drift_ns(trusted, reading);
            if drift.unsigned_abs() > u128::from(self.tolerance_s) * NANOS_PER_SECOND {
                return Err(ClockError::Jumped(whole_seconds(drift)));
            }
        }
        // Comparing with the latest reading keeps slow corrections from adding up.
        self.trusted = Some(reading);
        Ok(())
    }
}

/// How much further the wall clock moved than the time that really passed.
fn drift_ns(from: ClockReading, to: ClockReading) -> i128 {
    let passed = to.since_boot.saturating_sub(from.since_boot).as_nanos();
    let passed = i128::try_from(passed).unwrap_or(i128::MAX);
    to.utc.nanos_since(from.utc).saturating_sub(passed)
}

/// Rounded away from zero, so a refused jump never looks like an allowed one.
fn whole_seconds(nanos: i128) -> i64 {
    let seconds = nanos.unsigned_abs().div_ceil(NANOS_PER_SECOND);
    let seconds = i64::try_from(seconds).unwrap_or(i64::MAX);
    if nanos < 0 { -seconds } else { seconds }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clock() -> ManualClock {
        ManualClock::new("2026-12-30T10:00:00Z".parse().unwrap())
    }

    #[test]
    fn tolerance_is_inclusive() {
        for (step, ok) in [(120, true), (-120, true), (121, false), (-121, false)] {
            let (clock, mut guard) = (clock(), ClockGuard::new(120));
            guard.now(&clock).unwrap();
            clock.advance(3600).unwrap();
            clock.step(step).unwrap();
            let result = guard.now(&clock);
            assert_eq!(result.is_ok(), ok, "{step}: {result:?}");
            if !ok {
                assert!(matches!(result, Err(ClockError::Jumped(drift)) if drift == step));
            }
        }
    }

    #[test]
    fn a_millisecond_over_the_tolerance_is_a_jump() {
        #[derive(Debug)]
        struct Fixed(ClockReading);
        impl Clock for Fixed {
            fn read(&self) -> Result<ClockReading, ClockError> {
                Ok(self.0)
            }
        }
        let reading = |utc: &str| {
            Fixed(ClockReading {
                utc: utc.parse().unwrap(),
                since_boot: Duration::ZERO,
            })
        };
        for (utc, expected) in [
            ("2026-12-30T10:02:00.5Z", None),
            ("2026-12-30T10:02:00.501Z", Some(121)),
            ("2026-12-30T09:58:00.5Z", None),
            ("2026-12-30T09:58:00.499Z", Some(-121)),
        ] {
            let mut guard = ClockGuard::new(120);
            guard.now(&reading("2026-12-30T10:00:00.5Z")).unwrap();
            let jump = match guard.now(&reading(utc)) {
                Err(ClockError::Jumped(seconds)) => Some(seconds),
                other => other.map(|_| None).unwrap(),
            };
            assert_eq!(jump, expected, "{utc}");
        }
    }

    #[test]
    fn slow_correction_is_not_a_jump() {
        let (clock, mut guard) = (clock(), ClockGuard::new(120));
        for _ in 0..300 {
            guard.now(&clock).unwrap();
            clock.advance(3600).unwrap();
            clock.step(1).unwrap();
        }
        assert!(guard.now(&clock).is_ok());
    }

    #[test]
    fn trust_returns_with_the_clock_or_after_a_restart() {
        for jump in [3 * 3600, -3 * 3600] {
            let (clock, mut guard) = (clock(), ClockGuard::new(120));
            guard.now(&clock).unwrap();
            clock.step(jump).unwrap();
            for _ in 0..48 {
                clock.advance(3600).unwrap();
                let result = guard.now(&clock);
                assert!(matches!(result, Err(ClockError::Jumped(drift)) if drift == jump));
            }
            assert!(ClockGuard::new(120).now(&clock).is_ok());
            clock.step(-jump).unwrap();
            assert!(guard.now(&clock).is_ok());
        }
    }

    #[test]
    fn clock_is_right_only_after_the_file_appears() {
        let file = std::env::temp_dir().join(format!("ala-synced-{}", std::process::id()));
        let _ = std::fs::remove_file(&file);
        assert!(Synced::by(None).check().is_ok());
        let mut synced = Synced::by(Some(&file));
        for _ in 0..2 {
            assert!(matches!(synced.check(), Err(ClockError::NotSynced)));
        }
        std::fs::write(&file, "").unwrap();
        synced.check().unwrap();
        // The proof stays, a new process has to look for the file again.
        std::fs::remove_file(&file).unwrap();
        synced.check().unwrap();
        assert!(Synced::by(Some(&file)).check().is_err());
    }

    #[test]
    fn system_clock_runs() {
        let mut guard = ClockGuard::new(120);
        let first = SystemClock.read().unwrap();
        assert!(first.utc > "2026-01-01T00:00:00Z".parse().unwrap());
        // Whole seconds every time would mean that the fraction is lost.
        assert!((0..5).any(|_| {
            let utc = SystemClock.read().unwrap().utc;
            utc != utc.second().into()
        }));
        assert!(SystemClock.read().unwrap().since_boot >= first.since_boot);
        assert!(guard.now(&SystemClock).is_ok() && guard.now(&SystemClock).is_ok());
    }

    #[test]
    fn lab_clock_is_shared_and_moves_without_a_jump() {
        let dir = std::env::temp_dir().join(format!("ala-lab-clock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("clock.json");
        let start: UtcSecond = "2026-01-01T00:02:00Z".parse().unwrap();
        assert!(LabClock::open(&file).read().is_err());

        let clock = LabClock::create(&file, start).unwrap();
        let (mut guard, other) = (ClockGuard::new(120), LabClock::open(&file));
        let first = guard.now(&clock).unwrap();
        assert!((0..60).contains(&(first.second().unix() - start.unix())));
        other.advance(3600).unwrap();
        let second = guard.now(&clock).unwrap();
        assert!((3600..3660).contains(&(second.second().unix() - first.second().unix())));

        // Creating it again does not start over.
        let again = LabClock::create(&file, start).unwrap();
        assert!(again.read().unwrap().utc >= second);

        std::fs::write(&file, "{}").unwrap();
        assert!(LabClock::create(&file, start).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
