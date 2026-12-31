//! Clock of the node, shared by the threads of one process.

use std::error::Error;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use ala::clock::ClockError;
use ala::config::{EdgeSettings, Loaded};
use ala::node::TrustedClock;
use ala::wire::Moment;

/// Small corrections of an idle clock must not add up to a jump.
const PERIOD: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub struct SharedClock(Mutex<TrustedClock>);

impl SharedClock {
    /// Trusts the time that is shown now and watches it from then on.
    pub fn open(config: &Loaded<EdgeSettings>) -> Result<Arc<Self>, Box<dyn Error>> {
        let shared = Arc::new(Self(Mutex::new(TrustedClock::open(config)?)));
        let watched = Arc::clone(&shared);
        thread::Builder::new().spawn(move || {
            loop {
                watched.moment().ok();
                thread::sleep(PERIOD);
            }
        })?;
        Ok(shared)
    }

    pub fn moment(&self) -> Result<Moment, ClockError> {
        let mut clock = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        clock
            .now()
            .map(Moment::Trusted)
            .or_else(|_| clock.shown().map(Moment::Untrusted))
    }
}
