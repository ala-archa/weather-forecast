//! Networks of stations: how any of them is polled and what it has to tell about itself.

#[cfg(test)]
pub mod emulator;
mod poll;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::ffi::OsStr;
use std::process::ExitCode;

use thiserror::Error;
use tokio::runtime;
use url::Url;

use ala::config::{ConfigError, Loaded, ValleySettings};
use ala::domain::{SourceId, StationSample, StationSeries, TimeError};
use ala::store::{KnownSeries, SnapshotStore, StationWindow, Stations};

#[cfg(test)]
pub use self::poll::PollError;
pub use self::poll::{Poller, Report};
use crate::download::Form;
use crate::fetch::{start, time};

/// Shown after a poll without a given time.
const SHOWN_S: i64 = 24 * 3600;

/// How a network may be asked, in seconds.
pub struct Rules {
    pub source: &'static str,
    /// Of the last poll, read again every time.
    pub overlap_s: i64,
    /// The newest measurements are not asked for yet.
    pub settle_s: i64,
    /// Messages come late by up to so much. Younger time is not covered by an answer.
    pub late_s: i64,
    /// Read again once a day for the messages that are later still.
    pub reread_s: Option<i64>,
    /// The network forgets what is older.
    pub kept_s: Option<i64>,
    /// Of one question.
    pub longest_s: i64,
    /// Windows with too many rows are not divided any further.
    pub shortest_s: i64,
}

/// Some fields of one channel within a window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub channel: String,
    /// Empty if the network always gives all of them.
    pub fields: BTreeSet<String>,
    pub window: StationWindow,
}

pub type Samples = BTreeMap<StationSeries, Vec<StationSample>>;

pub trait Network {
    const RULES: Rules;

    /// Channels with their fields that are in use within a window.
    fn channels(&self, window: StationWindow) -> BTreeMap<String, BTreeSet<String>>;

    fn request(&self, question: &Question) -> Result<(Url, Option<Form>), serde_json::Error>;

    /// Reads all of an answer. Any doubt refuses all of it: a part must not pass for the
    /// whole.
    fn read(
        &self,
        source: &SourceId,
        answer: &[u8],
        question: &Question,
    ) -> Result<Samples, AnswerError>;
}

#[derive(Debug, Error)]
pub enum AnswerError {
    #[error("not an answer of the network: {0}")]
    Json(#[from] serde_json::Error),
    /// Mostly because of too many rows.
    #[error("the question is refused: {0:?}")]
    Refused(String),
    #[error("wrong answer: {0}")]
    Contents(&'static str),
    #[error("{rows} rows of {what} came, the database has {counted}")]
    Incomplete {
        what: String,
        rows: usize,
        counted: usize,
    },
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Polls a network once or loads a given time, while the server is stopped.
pub fn fetch<N: Network>(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    window: Option<(&OsStr, &OsStr)>,
    network: Result<N, url::ParseError>,
    summary: fn(&KnownSeries, StationWindow) -> Vec<String>,
) -> ExitCode {
    let fetched = config
        .map_err(Into::into)
        .and_then(|config| run(&config, window, network?, summary));
    match fetched {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run<N: Network>(
    config: &Loaded<ValleySettings>,
    window: Option<(&OsStr, &OsStr)>,
    network: N,
    summary: fn(&KnownSeries, StationWindow) -> Vec<String>,
) -> Result<bool, Box<dyn Error>> {
    let window = window
        .map(|(from, to)| Ok::<_, Box<dyn Error>>((time(from)?, time(to)?)))
        .transpose()?;
    let (mut node, downloader, now) = start(config)?;
    let (root, mode) = (&config.node.root, config.node.mode);
    let mut poller = Poller::new(
        network,
        downloader,
        SnapshotStore::open(root, mode)?,
        Stations::open(root, mode)?,
        now,
    )?;
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (report, shown) = match window {
        Some(window) => (runtime.block_on(poller.load(window)), window),
        None => {
            let report = runtime.block_on(poller.poll());
            let now = node.now()?.second();
            (report, (now.checked_add(-SHOWN_S)?, now))
        }
    };
    tell(&report);
    for line in summary(&poller.loaded(shown)?, shown) {
        println!("{line}");
    }
    Ok(report.is_complete())
}

fn tell(report: &Report) {
    let taken = report.taken;
    println!(
        "{} new measurements, {} corrected, {} withdrawn, {} known before",
        taken.new, taken.revised, taken.withdrawn, taken.known
    );
    for one in &report.failures {
        let (from, to) = one.window;
        eprintln!("{} from {from} to {to}: {}", one.channel, one.reason);
    }
    if report.waiting > 0 {
        eprintln!("{} windows of the past are left", report.waiting);
    }
    if let Some(error) = &report.stopped {
        eprintln!("stopped: {error}");
    }
}
