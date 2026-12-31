//! Keeps the journal of observations.

use std::error::Error;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use ala::clock::{boot_id, since_boot};
use ala::config::{EdgeSettings, Loaded};
use ala::domain::UtcInstant;
use ala::node::{SharedClock, log};
use ala::store::{ClockState, Journal, JournalError, ReadAt, ReleaseReader};
use ala::wire::Name;

/// Releases leave much more free, so they cannot push observations out.
const MIN_FREE_BYTES: u64 = 64 << 20;
const CLEANING_PERIOD: Duration = Duration::from_secs(3600);

/// Starts a thread that records what is observed, or at least that the node works.
pub fn start(config: &Loaded<EdgeSettings>, clock: Arc<SharedClock>) -> Result<(), Box<dyn Error>> {
    let local = &config.node.local;
    let mut observer = Observer {
        boot: boot_id()?.parse()?,
        root: config.node.root.clone(),
        releases: ReleaseReader::new(&config.node.root),
        clock_error_s: config.project.clock.clock_error_s,
        clock,
        journal_days: local.journal_days,
        journal: None,
        epoch: None,
        problem: None,
        cleaned: None,
    };
    let period = Duration::from_secs(local.poll_s.into());
    observer.observe();
    thread::Builder::new()
        .name("observe".into())
        .spawn(move || {
            loop {
                thread::sleep(period);
                observer.observe();
            }
        })?;
    Ok(())
}

struct Observer {
    boot: Name,
    root: PathBuf,
    releases: ReleaseReader,
    clock_error_s: u32,
    clock: Arc<SharedClock>,
    journal_days: u32,
    /// Absent while it cannot be opened, the map works without it.
    journal: Option<Journal>,
    /// The last reported epoch of the journal.
    epoch: Option<Name>,
    /// The last reported problem, it is not repeated in the log.
    problem: Option<String>,
    cleaned: Option<Instant>,
}

impl Observer {
    fn observe(&mut self) {
        match self.record() {
            Ok(()) => {
                if self.problem.take().is_some() {
                    log("journal", "observations are kept again");
                }
            }
            Err(error) => {
                if error.is_damage() {
                    // It is put aside when it is opened again.
                    self.journal = None;
                }
                let problem = error.to_string();
                if self.problem.as_ref() != Some(&problem) {
                    log(
                        "journal",
                        format_args!("observations are not kept: {problem}"),
                    );
                    self.problem = Some(problem);
                }
            }
        }
    }

    fn record(&mut self) -> Result<(), JournalError> {
        let read_at = self.read_at();
        if self.journal.is_none() {
            self.journal = Some(self.open()?);
        }
        let Some(journal) = &mut self.journal else {
            return Ok(());
        };
        let before = journal.period();
        journal.record(&[], &read_at)?;
        if journal.period() != before {
            let ReadAt { boot, clock, .. } = &read_at;
            log(
                "journal",
                format_args!("new period, boot {boot}, clock is {clock}"),
            );
        }
        let is_due = self
            .cleaned
            .is_none_or(|cleaned| cleaned.elapsed() >= CLEANING_PERIOD);
        if let (ClockState::Trusted, Some(now), true) = (read_at.clock, read_at.shown, is_due) {
            self.cleaned = Some(Instant::now());
            if let Err(error) = journal.clean(now, self.journal_days) {
                log("journal", format_args!("cannot be cleaned: {error}"));
            }
        }
        Ok(())
    }

    fn open(&mut self) -> Result<Journal, JournalError> {
        let (journal, damaged) = Journal::open(&self.root, MIN_FREE_BYTES)?;
        if let Some(path) = damaged {
            log(
                "journal",
                format_args!("damaged, moved to {}", path.display()),
            );
        }
        if self.epoch.as_ref() != Some(journal.epoch()) {
            log("journal", format_args!("continues as {}", journal.epoch()));
            self.epoch = Some(journal.epoch().clone());
        }
        Ok(journal)
    }

    fn read_at(&self) -> ReadAt {
        let (clock, since_boot, shown) = match self.clock.reading() {
            Ok((reading, is_trusted)) => {
                let clock = if !is_trusted {
                    ClockState::Changed
                } else if self.is_behind(reading.utc) {
                    ClockState::Behind
                } else {
                    ClockState::Trusted
                };
                (clock, reading.since_boot, Some(reading.utc))
            }
            Err(_) => (ClockState::Unreadable, since_boot(), None),
        };
        ReadAt {
            boot: self.boot.clone(),
            clock,
            since_boot,
            shown,
        }
    }

    /// A clock without a battery may start in the past, and no jump is seen then.
    fn is_behind(&self, now: UtcInstant) -> bool {
        let release = self.releases.active().ok().flatten();
        release.is_some_and(|release| {
            let ahead = release.manifest().release().generated.nanos_since(now);
            ahead > i128::from(self.clock_error_s) * 1_000_000_000
        })
    }
}
