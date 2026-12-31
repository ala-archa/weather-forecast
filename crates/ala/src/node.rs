//! Start and main loop shared by both nodes.

use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::clock::{Clock, ClockError, ClockGuard, ClockReading, LabClock, SystemClock};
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
    guard: ClockGuard,
}

impl TrustedClock {
    /// Trusts the time that the clock shows now.
    pub fn open<T>(config: &Loaded<T>) -> Result<Self, Box<dyn Error>> {
        let clock: Box<dyn Clock> = match &config.lab {
            Some(lab) => Box::new(LabClock::open(&lab.clock_file)),
            None => Box::new(SystemClock),
        };
        Ok(Self {
            clock,
            guard: ClockGuard::new(config.project.clock.clock_error_s),
        })
    }

    /// What the clock shows, even when it cannot be trusted.
    pub fn shown(&self) -> Result<UtcInstant, ClockError> {
        Ok(self.clock.read()?.utc)
    }

    pub fn now(&mut self) -> Result<UtcInstant, ClockError> {
        self.guard.now(self.clock.as_ref())
    }
}

/// Small corrections of an idle clock must not add up to a jump.
const WATCH_PERIOD: Duration = Duration::from_secs(30);

/// Clock of the node, shared by the threads of one process.
#[derive(Debug)]
pub struct SharedClock(Mutex<TrustedClock>);

impl SharedClock {
    /// Trusts the time that is shown now and watches it from then on.
    pub fn open<T>(config: &Loaded<T>) -> Result<Arc<Self>, Box<dyn Error>> {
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
        let reading = clock.clock.read()?;
        let is_trusted = clock.guard.check(reading).is_ok();
        Ok((reading, is_trusted))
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
            stream: config.node.stream().to_string(),
        };
        owner.claim(root)?;
        let now = clock.now()?;
        log(name, format_args!("started at {}", now.second()));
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
