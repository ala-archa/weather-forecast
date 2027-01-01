//! Start and main loop shared by both nodes.

use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::clock::{Clock, ClockError, ClockGuard, ClockReading, LabClock, Synced, SystemClock};
use crate::config::{Loaded, NodeSettings};
use crate::domain::UtcInstant;
use crate::store::{FileLock, Owner};
use crate::wire::Moment;

/// Written to the standard output once the node has started.
pub const READY: &str = "ready";

const TICK: Duration = Duration::from_millis(500);

/// Writes a line of the journal. A full disk must not stop the node.
pub fn log(name: &str, message: impl fmt::Display) {
    let _ = writeln!(io::stderr(), "{name}: {message}");
}

/// Time of the node, available only while its clock can be trusted.
#[derive(Debug)]
pub struct TrustedClock {
    clock: Box<dyn Clock>,
    synced: Synced,
    guard: ClockGuard,
}

impl TrustedClock {
    /// Trusts the time that the clock shows now, or as soon as the clock is set.
    pub fn open<T: NodeSettings>(config: &Loaded<T>) -> Result<Self, Box<dyn Error>> {
        let clock: Box<dyn Clock> = match &config.lab {
            Some(lab) => Box::new(LabClock::open(&lab.clock_file)),
            None => Box::new(SystemClock),
        };
        // The clock of the stand does not depend on the machine.
        let file = match &config.lab {
            Some(_) => None,
            None => config.node.clock_synced_file(),
        };
        Ok(Self {
            clock,
            synced: Synced::by(file),
            guard: ClockGuard::new(config.project.clock.clock_error_s),
        })
    }

    /// What the clock shows, even when it cannot be trusted.
    pub fn shown(&self) -> Result<UtcInstant, ClockError> {
        Ok(self.clock.read()?.utc)
    }

    pub fn now(&mut self) -> Result<UtcInstant, ClockError> {
        let (reading, trust) = self.judge()?;
        trust.map(|()| reading.utc)
    }

    /// The guard must not see a clock that is still to be set: it would take the
    /// correction for a jump.
    fn judge(&mut self) -> Result<(ClockReading, Result<(), ClockError>), ClockError> {
        // The other way round the clock could be set between the two.
        let synced = self.synced.check();
        let reading = self.clock.read()?;
        Ok((reading, synced.and_then(|()| self.guard.check(reading))))
    }
}

/// Small corrections of an idle clock must not add up to a jump.
const WATCH_PERIOD: Duration = Duration::from_secs(30);

/// Clock of the node, shared by the threads of one process.
#[derive(Debug)]
pub struct SharedClock(Mutex<TrustedClock>);

impl SharedClock {
    /// Trusts the time like `TrustedClock` and watches it from then on.
    pub fn open<T: NodeSettings>(config: &Loaded<T>) -> Result<Arc<Self>, Box<dyn Error>> {
        let shared = Arc::new(Self(Mutex::new(TrustedClock::open(config)?)));
        let watched = Arc::clone(&shared);
        thread::Builder::new().spawn(move || {
            loop {
                watched.moment().ok();
                thread::sleep(WATCH_PERIOD);
            }
        })?;
        Ok(shared)
    }

    /// Both clocks at one moment and whether the wall clock can be trusted.
    pub fn reading(&self) -> Result<(ClockReading, bool), ClockError> {
        let mut clock = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let (reading, trust) = clock.judge()?;
        Ok((reading, trust.is_ok()))
    }

    /// The time, absent while the clock cannot be trusted.
    pub fn trusted(&self) -> Option<UtcInstant> {
        match self.moment() {
            Ok(Moment::Trusted(now)) => Some(now),
            Ok(Moment::Untrusted(_)) | Err(_) => None,
        }
    }

    pub fn moment(&self) -> Result<Moment, ClockError> {
        let mut clock = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        clock
            .now()
            .map(Moment::Trusted)
            .or_else(|_| clock.shown().map(Moment::Untrusted))
    }
}

/// A running node, the only owner of its state directory.
#[derive(Debug)]
pub struct Node {
    name: &'static str,
    clock: TrustedClock,
    _lock: FileLock,
}

impl Node {
    pub fn start<T: NodeSettings>(
        name: &'static str,
        config: &Loaded<T>,
    ) -> Result<Self, Box<dyn Error>> {
        let mut clock = TrustedClock::open(config)?;
        let root = config.node.root();
        fs::create_dir_all(root).map_err(|error| format!("{}: {error}", root.display()))?;
        let lock = FileLock::acquire(&root.join("lock"))?;
        let owner = Owner {
            node: name.to_owned(),
            mode: config.node.mode(),
            stream: config.node.state_stream().to_string(),
        };
        if config.node.stream() == config.node.state_stream() {
            owner.claim(root)?;
        } else {
            owner.recognise(root)?;
        }
        match clock.now() {
            Ok(now) => log(name, format_args!("started at {}", now.second())),
            // What needs no time works already, the rest waits.
            Err(ClockError::NotSynced) => log(name, "started, the clock is not set yet"),
            Err(error) => return Err(error.into()),
        }
        // The numbers of the releases in the lines below belong to it.
        log(name, format_args!("stream {}", config.node.stream()));
        Ok(Self {
            name,
            clock,
            _lock: lock,
        })
    }

    pub fn now(&mut self) -> Result<UtcInstant, ClockError> {
        self.clock.now()
    }

    /// Calls the function while the time is trusted, until it fails. Long work has to
    /// ask the clock again.
    pub fn run(
        mut self,
        mut on_time: impl FnMut(UtcInstant, &mut TrustedClock) -> Result<(), Box<dyn Error>>,
    ) -> Result<Infallible, Box<dyn Error>> {
        writeln!(io::stdout(), "{READY}")?;
        let mut trusted = true;
        loop {
            match self.clock.now() {
                Ok(now) => {
                    if !trusted {
                        let now = now.second();
                        log(self.name, format_args!("clock is trusted again at {now}"));
                    }
                    trusted = true;
                    on_time(now, &mut self.clock)?;
                }
                Err(error) => {
                    if trusted {
                        log(self.name, format_args!("time is unknown: {error}"));
                    }
                    trusted = false;
                }
            }
            thread::sleep(TICK);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::ManualClock;

    #[test]
    fn setting_the_clock_after_a_start_is_not_a_jump() {
        let file = std::env::temp_dir().join(format!("ala-node-synced-{}", std::process::id()));
        let _ = fs::remove_file(&file);
        let clock = Arc::new(ManualClock::new("2026-12-31T00:17:01Z".parse().unwrap()));
        let mut trusted = TrustedClock {
            clock: Box::new(Arc::clone(&clock)),
            synced: Synced::by(Some(&file)),
            guard: ClockGuard::new(120),
        };
        for _ in 0..3 {
            assert!(matches!(trusted.now(), Err(ClockError::NotSynced)));
            // It is shown all the same, for the journal.
            assert!(trusted.shown().is_ok());
            clock.advance(30).unwrap();
        }
        clock.step(4 * 3600).unwrap();
        assert!(trusted.now().is_err());
        fs::write(&file, "").unwrap();
        let now = trusted.now().unwrap();
        assert_eq!(now, "2026-12-31T04:18:31Z".parse().unwrap());
        // From here on a step is a jump again.
        clock.step(4 * 3600).unwrap();
        assert!(matches!(trusted.now(), Err(ClockError::Jumped(_))));
        fs::remove_file(&file).unwrap();
    }
}
