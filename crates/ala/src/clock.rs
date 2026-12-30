//! Sources of time and detection of clock changes.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustix::time::{ClockId, clock_gettime};
use thiserror::Error;

use crate::domain::{TimeError, UtcSecond};

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ClockError {
    #[error("system clock is outside of the supported range")]
    OutOfRange,
    #[error("clock jumped by {0} s and cannot be trusted")]
    Jumped(i64),
}

impl From<TimeError> for ClockError {
    fn from(_: TimeError) -> Self {
        Self::OutOfRange
    }
}

/// Wall clock and a clock that nobody can set, read together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClockReading {
    pub utc: UtcSecond,
    pub since_boot: Duration,
}

pub trait Clock: Send + Sync {
    fn read(&self) -> Result<ClockReading, ClockError>;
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
        // Unlike `Instant`, it keeps running while the machine is suspended.
        let boot = clock_gettime(ClockId::Boottime);
        let since_boot = Duration::try_from(boot).map_err(|_| ClockError::OutOfRange)?;
        Ok(ClockReading {
            utc: UtcSecond::from_unix(seconds)?,
            since_boot,
        })
    }
}

/// Clock of the lab and tests, moves only when told to.
#[derive(Debug)]
pub struct ManualClock(Mutex<ClockReading>);

impl ManualClock {
    pub fn new(utc: UtcSecond) -> Self {
        Self(Mutex::new(ClockReading {
            utc,
            since_boot: Duration::ZERO,
        }))
    }

    /// Lets time pass.
    pub fn advance(&self, seconds: u32) -> Result<(), ClockError> {
        let mut reading = self.lock();
        reading.utc = reading.utc.checked_add(i64::from(seconds))?;
        reading.since_boot += Duration::from_secs(u64::from(seconds));
        Ok(())
    }

    /// Changes the wall clock without time passing.
    pub fn step(&self, seconds: i64) -> Result<(), ClockError> {
        let mut reading = self.lock();
        reading.utc = reading.utc.checked_add(seconds)?;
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

/// Refuses time after the wall clock was changed.
///
/// Trust returns when the clock is set back, or with a new guard after a restart.
/// A clock that is already wrong at the start is not detected here.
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
    pub fn now(&mut self, clock: &impl Clock) -> Result<UtcSecond, ClockError> {
        let reading = clock.read()?;
        if let Some(trusted) = self.trusted {
            let drift = drift_s(trusted, reading);
            if drift.unsigned_abs() > u64::from(self.tolerance_s) {
                return Err(ClockError::Jumped(drift));
            }
        }
        // Comparing with the latest reading keeps slow corrections from adding up.
        self.trusted = Some(reading);
        Ok(reading.utc)
    }
}

/// How much further the wall clock moved than the time that really passed.
fn drift_s(from: ClockReading, to: ClockReading) -> i64 {
    let passed = to.since_boot.saturating_sub(from.since_boot).as_secs();
    let passed = i64::try_from(passed).unwrap_or(i64::MAX);
    (to.utc.unix() - from.utc.unix()).saturating_sub(passed)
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
                assert_eq!(result, Err(ClockError::Jumped(step)));
            }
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
                assert_eq!(guard.now(&clock), Err(ClockError::Jumped(jump)));
            }
            assert!(ClockGuard::new(120).now(&clock).is_ok());
            clock.step(-jump).unwrap();
            assert!(guard.now(&clock).is_ok());
        }
    }

    #[test]
    fn system_clock_runs() {
        let mut guard = ClockGuard::new(120);
        let first = SystemClock.read().unwrap();
        assert!(first.utc > "2026-01-01T00:00:00Z".parse().unwrap());
        assert!(SystemClock.read().unwrap().since_boot >= first.since_boot);
        assert!(guard.now(&SystemClock).is_ok() && guard.now(&SystemClock).is_ok());
    }
}
