//! Start and main loop shared by both nodes.

use std::convert::Infallible;
use std::error::Error;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::thread;
use std::time::Duration;

use crate::clock::{ClockGuard, LabClock};
use crate::config::Loaded;
use crate::domain::UtcSecond;
use crate::store::FileLock;

/// Written to the standard output once the node has started.
pub const READY: &str = "ready";

const TICK: Duration = Duration::from_millis(500);

/// Writes a line of the journal. A full disk must not stop the node.
pub fn log(name: &str, message: impl fmt::Display) {
    let _ = writeln!(io::stderr(), "{name}: {message}");
}

/// A running node, the only owner of its state directory.
#[derive(Debug)]
pub struct Node {
    name: &'static str,
    clock: LabClock,
    guard: ClockGuard,
    _lock: FileLock,
}

impl Node {
    pub fn start<T>(
        name: &'static str,
        root: &Path,
        config: &Loaded<T>,
    ) -> Result<Self, Box<dyn Error>> {
        let Some(lab) = &config.lab else {
            return Err("only the test stand is supported yet".into());
        };
        fs::create_dir_all(root).map_err(|error| format!("{}: {error}", root.display()))?;
        let lock = FileLock::acquire(&root.join("lock"))?;
        let clock = LabClock::open(&lab.clock_file);
        let mut guard = ClockGuard::new(config.project.clock.clock_error_s);
        let now = guard.now(&clock)?;
        log(name, format_args!("started at {now}"));
        Ok(Self {
            name,
            clock,
            guard,
            _lock: lock,
        })
    }

    /// Calls the function with trusted time only, until it fails.
    pub fn run(
        mut self,
        mut on_time: impl FnMut(UtcSecond) -> Result<(), Box<dyn Error>>,
    ) -> Result<Infallible, Box<dyn Error>> {
        writeln!(io::stdout(), "{READY}")?;
        let mut trusted = true;
        loop {
            match self.guard.now(&self.clock) {
                Ok(now) => {
                    if !trusted {
                        log(self.name, format_args!("clock is trusted again at {now}"));
                    }
                    trusted = true;
                    on_time(now)?;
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
