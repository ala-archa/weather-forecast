//! Reads the station and keeps the journal of observations.

pub mod camera;
mod fetch;
mod hut;
mod prometheus;

use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use thiserror::Error;

use ala::clock::{boot_id, since_boot};
use ala::config::{EdgeSettings, Loaded, NodeSettings};
use ala::domain::UtcInstant;
use ala::node::{SharedClock, log};
use ala::store::{
    Asked, ClockState, Journal, JournalError, ReadAt, Recorded, ReleaseReader, Window,
};
use ala::wire::Name;

use self::fetch::FetchError;
use self::hut::{AnswerError, Series, Station};
use self::prometheus::Prometheus;

/// Releases leave much more free, so they cannot push observations out.
const MIN_FREE_BYTES: u64 = 64 << 20;
const CLEANING_PERIOD: Duration = Duration::from_secs(3600);
/// Every question asks again for the time of several earlier ones.
const WINDOW_S: u32 = 900;
/// Prometheus keeps measurements for so long, unless it is told otherwise.
const HISTORY_S: u32 = 15 * 24 * 3600;
/// A question about the past that fails so often is given up.
const HISTORY_ATTEMPTS: u32 = 5;
/// Questions about skipped time during one reading, two days take about an hour.
const HISTORY_QUESTIONS: usize = 6;

#[derive(Debug, Error)]
enum StationError {
    #[error(transparent)]
    Fetch(#[from] FetchError),
    #[error(transparent)]
    Answer(#[from] AnswerError),
}

/// What was asked of the station and how it ended.
enum Reading {
    /// The station was not asked, the reading shows only that the node works.
    Nothing,
    /// Without samples when the question was given up.
    Answered(Asked, Option<Series>),
    Failed,
}

/// Journal of the node. Absent while it cannot be opened, everything else works without
/// it. Held only for the time of one transaction.
#[derive(Debug, Clone, Default)]
pub struct SharedJournal(Arc<Mutex<Option<Journal>>>);

impl SharedJournal {
    pub fn lock(&self) -> MutexGuard<'_, Option<Journal>> {
        // The database undoes what a panic has left unfinished.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Gives up a journal in which damage was found, the observer starts another one.
    pub fn condemn(&self) {
        let journal = self.lock().take();
        if let Some(Err(error)) = journal.map(Journal::condemn) {
            log("journal", format_args!("cannot be put aside: {error}"));
        }
    }
}

/// Starts a thread that records what is observed, or at least that the node works.
pub fn start(
    config: &Loaded<EdgeSettings>,
    clock: Arc<SharedClock>,
) -> Result<SharedJournal, Box<dyn Error>> {
    let local = &config.node.local;
    let journal = SharedJournal::default();
    let mut observer = Observer {
        boot: boot_id()?.parse()?,
        root: config.node.root.clone(),
        releases: ReleaseReader::new(config.node.channel_root()),
        clock_error_s: config.project.clock.clock_error_s,
        clock,
        journal_days: local.journal_days,
        journal: journal.clone(),
        has_measured: false,
        epoch: None,
        prometheus: Prometheus::new(local.prometheus_url.clone())?,
        instance: local.prometheus_instance.clone(),
        job: local.prometheus_job.clone(),
        problem: None,
        station_problem: None,
        history_failures: 0,
        cleaned: None,
    };
    let period = Duration::from_secs(local.poll_s.into());
    observer.observe(false);
    thread::Builder::new()
        .name("observe".into())
        .spawn(move || {
            loop {
                observer.observe(true);
                thread::sleep(period);
            }
        })?;
    Ok(journal)
}

struct Observer {
    prometheus: Prometheus,
    instance: Option<String>,
    job: Option<String>,
    /// The last reported problem with the station.
    station_problem: Option<String>,
    /// Failures of the same question about the past.
    history_failures: u32,
    boot: Name,
    root: PathBuf,
    releases: ReleaseReader,
    clock_error_s: u32,
    clock: Arc<SharedClock>,
    journal_days: u32,
    journal: SharedJournal,
    has_measured: bool,
    /// The last reported epoch of the journal.
    epoch: Option<Name>,
    /// The last reported problem, it is not repeated in the log.
    problem: Option<String>,
    cleaned: Option<Instant>,
}

impl Observer {
    fn observe(&mut self, is_station_asked: bool) {
        match self.record(is_station_asked) {
            Ok(()) => {
                if self.problem.take().is_some() {
                    log("journal", "observations are kept again");
                }
            }
            Err(error) => {
                if error.is_damage() {
                    self.journal.condemn();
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

    fn record(&mut self, is_station_asked: bool) -> Result<(), JournalError> {
        if self.journal.lock().is_none() {
            let journal = self.open()?;
            *self.journal.lock() = Some(journal);
        }
        // The present comes first, the history can wait.
        let reading = if is_station_asked {
            self.ask_present()
        } else {
            Reading::Nothing
        };
        let is_answered = matches!(reading, Reading::Answered(..));
        let clock = self.write(reading)?;
        if is_answered && clock == ClockState::Trusted {
            for _ in 0..HISTORY_QUESTIONS {
                let journal = self.journal.lock();
                let skipped = journal.as_ref().map(|journal| journal.skipped(WINDOW_S));
                drop(journal);
                let Some(window) = skipped.transpose()?.flatten() else {
                    break;
                };
                let reading = self.ask_past(window);
                if matches!(reading, Reading::Failed) {
                    break;
                }
                self.write(reading)?;
            }
        }
        self.clean();
        Ok(())
    }

    fn ask_present(&mut self) -> Reading {
        let now = self.read_at().shown;
        let Some(window) = now.and_then(|now| hut::window_before(now.second(), WINDOW_S.into()))
        else {
            return Reading::Nothing;
        };
        match self.ask(window, true) {
            Ok(series) => {
                if self.station_problem.take().is_some() {
                    log("station", "answers again");
                }
                let asked = Asked::Present {
                    window,
                    history_s: HISTORY_S,
                };
                Reading::Answered(asked, Some(series))
            }
            Err(error) => {
                let problem = error.to_string();
                if self.station_problem.as_ref() != Some(&problem) {
                    log("station", &problem);
                    self.station_problem = Some(problem);
                }
                Reading::Failed
            }
        }
    }

    /// One bad window must not stop the questions about others.
    fn ask_past(&mut self, window: Window) -> Reading {
        let series = match self.ask(window, false) {
            Ok(series) => Some(series),
            Err(error) => {
                self.history_failures += 1;
                if self.history_failures < HISTORY_ATTEMPTS {
                    return Reading::Failed;
                }
                let Window { from, to } = window;
                log(
                    "station",
                    format_args!("nothing is known from {from} to {to}: {error}"),
                );
                None
            }
        };
        self.history_failures = 0;
        Reading::Answered(Asked::Past(window), series)
    }

    /// Records a reading, at least that the node works. Tells the state of the clock.
    fn write(&mut self, reading: Reading) -> Result<ClockState, JournalError> {
        // Measurements arrive when the answer does, not when the question is asked.
        let read_at = self.read_at();
        let mut journal = self.journal.lock();
        let Some(journal) = journal.as_mut() else {
            return Ok(read_at.clock);
        };
        let (asked, series) = match reading {
            Reading::Nothing | Reading::Failed => (None, None),
            Reading::Answered(asked, series) => (Some(asked), series),
        };
        let station = match series {
            Some(series) => {
                let trust = journal.trust(&read_at)?;
                hut::judge(series, |time| trust.covers(time))
            }
            None => Station::default(),
        };
        // Times that a wrong clock has asked for mean nothing.
        let asked = asked.filter(|_| read_at.clock == ClockState::Trusted);
        let before = journal.period();
        let recorded = journal.record(&station.observations, &station.findings, &read_at, asked)?;
        if !self.has_measured && recorded.iter().any(|one| matches!(one, Recorded::New(_))) {
            log("station", "the first measurements are recorded");
            self.has_measured = true;
        }
        if journal.period() != before {
            let ReadAt { boot, clock, .. } = &read_at;
            log(
                "journal",
                format_args!("new period, boot {boot}, clock is {clock}"),
            );
        }
        Ok(read_at.clock)
    }

    fn ask(&self, window: Window, is_working: bool) -> Result<Series, StationError> {
        let question = hut::question(self.instance.as_deref(), self.job.as_deref(), window);
        let answer = self.prometheus.ask(&question, window.to)?;
        Ok(hut::series(&answer, window, is_working)?)
    }

    fn clean(&mut self) {
        let read_at = self.read_at();
        let is_due = self
            .cleaned
            .is_none_or(|cleaned| cleaned.elapsed() >= CLEANING_PERIOD);
        let mut journal = self.journal.lock();
        if let (ClockState::Trusted, Some(now), true, Some(journal)) =
            (read_at.clock, read_at.shown, is_due, journal.as_mut())
        {
            self.cleaned = Some(Instant::now());
            if let Err(error) = journal.clean(now, self.journal_days) {
                log("journal", format_args!("cannot be cleaned: {error}"));
            }
        }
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
