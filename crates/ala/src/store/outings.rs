//! What the experiment with whole outings has told, as it was first fixed.
//!
//! It has a database of its own, so that nothing else ever waits for it. Whether a
//! forecast counts in a report and whether its release has reached the hut is decided
//! later out of what is known by then, and is never written back here.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::events::{Event, Registered};
use super::files::sync_dir;
use super::forecasts::is_in_time;
use super::ledger::Admission;
use crate::core::Target;
use crate::domain::{Seq, Sha256Digest, StreamId, UtcHour, UtcInstant, UtcSecond};

const DATABASE: &str = "outings.db";
const DATABASE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

const SCHEMA: &str = "
    CREATE TABLE entries (
        number INTEGER PRIMARY KEY AUTOINCREMENT,
        kind TEXT NOT NULL,
        id TEXT NOT NULL,
        cutoff_s INTEGER NOT NULL,
        contents TEXT NOT NULL,
        frozen_at TEXT NOT NULL,
        UNIQUE (kind, id)
    ) STRICT;
    CREATE INDEX entries_by_cutoff ON entries (cutoff_s);
";

#[derive(Debug, Error)]
pub enum OutingLogError {
    #[error("outings: {0}")]
    Io(#[from] io::Error),
    #[error("outing database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("outing database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("outing database holds a wrong value: {0}")]
    Contents(#[from] serde_json::Error),
    #[error("outing database holds a wrong time: {0}")]
    DatabaseTime(String),
    #[error("the time is not known")]
    Clock,
    #[error("nothing can be fixed before its cutoff {0}")]
    BeforeCutoff(UtcHour),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OutingEntry {
    Forecast(OutingForecast),
    Choice(OutingChoice),
    /// Written after all the others of its cutoff. Without it they may still come.
    Evening(Evening),
}

/// A planned forecast of one event. It is there without a share too.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutingForecast {
    pub target: Target,
    pub cutoff: UtcHour,
    /// From the local date of the cutoff to that of the outing.
    pub days: u32,
    /// From 0 to 1, or the reason why there is none.
    pub share: Result<f64, String>,
    /// Members with the event.
    pub votes: Option<u8>,
    /// Mean of the highest gust in m/s for the wind, of the lowest temperature in °C for
    /// the cold.
    pub mean: Option<f64>,
    /// The kept set of the values it is made of.
    pub inputs: Option<Sha256Digest>,
    /// Dates and the median of the errors in °C for every moment of the hours. Empty
    /// without a correction.
    pub history: Vec<(usize, Option<f64>)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    First,
    Review,
}

/// What a rule has chosen among the dates, for the report only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutingChoice {
    pub trial: String,
    pub cutoff: UtcHour,
    /// The first evening, it names the dates.
    pub plan: UtcHour,
    pub candidate: String,
    pub policy: String,
    pub phase: Phase,
    /// Of the first choice that is reviewed.
    pub parent: Option<Sha256Digest>,
    /// Starts of the compared outings with their scores, less is better.
    pub scores: Vec<(UtcSecond, Option<f64>)>,
    pub chosen: Chosen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Chosen {
    /// The outing that starts then.
    Date(UtcSecond),
    /// Even the best date is above the limit.
    Refused,
    /// A date without its score, so there was nothing to choose.
    Missing,
    /// The earlier date stays only because the review was not possible.
    NotReviewed(UtcSecond),
}

/// A planned cutoff with everything that its entries have in common.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Evening {
    pub trial: String,
    pub cutoff: UtcHour,
    /// Or the reason why nothing was calculated.
    pub basis: Result<Basis, String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Basis {
    pub snapshot: Sha256Digest,
    /// Of the settings of the experiment.
    pub settings: Sha256Digest,
    pub program: String,
    pub mode: String,
    pub run: UtcSecond,
}

impl OutingChoice {
    /// A review names the choice that it reviews by it.
    pub fn digest(&self) -> Result<Sha256Digest, serde_json::Error> {
        Ok(Sha256Digest::of(serde_json::to_string(self)?.as_bytes()))
    }
}

impl OutingEntry {
    fn kind(&self) -> &'static str {
        match self {
            Self::Forecast(_) => "forecast",
            Self::Choice(_) => "choice",
            Self::Evening(_) => EVENING,
        }
    }

    /// What was planned, without anything that has come out of it.
    fn id(&self) -> Result<String, serde_json::Error> {
        match self {
            Self::Forecast(one) => serde_json::to_string(&(&one.target, one.cutoff)),
            Self::Choice(one) => {
                let rule = (&one.trial, &one.candidate, &one.policy);
                serde_json::to_string(&(rule, one.plan, one.phase))
            }
            Self::Evening(one) => serde_json::to_string(&(&one.trial, one.cutoff)),
        }
    }

    pub fn cutoff(&self) -> UtcHour {
        match self {
            Self::Forecast(one) => one.cutoff,
            Self::Choice(one) => one.cutoff,
            Self::Evening(one) => one.cutoff,
        }
    }

    /// Start of the first outing that it is about.
    fn start(&self) -> Option<UtcSecond> {
        match self {
            Self::Forecast(one) => Some(one.target.window.start()),
            Self::Choice(one) => one.scores.iter().map(|(start, _)| *start).min(),
            Self::Evening(_) => None,
        }
    }
}

/// Why a forecast or a choice does not count in a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotEligible {
    /// It was fixed more than 8 minutes after its cutoff, or after the start.
    Late,
    /// Nothing was measured, so it is not known whether it was ahead.
    NothingMeasured,
    /// A measurement had been made before it was fixed.
    AfterMeasurement,
    /// The server has made no release at that cutoff.
    NoRelease,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Fixed {
    pub entry: OutingEntry,
    /// Of the first writing, no repeat changes it.
    pub frozen_at: UtcInstant,
}

impl Fixed {
    /// Whether it was made in time. It is known at once and never changes.
    pub fn is_in_time(&self) -> bool {
        let start = self.entry.start();
        start.is_some_and(|start| is_in_time(self.entry.cutoff(), self.frozen_at, start))
    }

    /// Whether a report may count it. The answer belongs to that report: `observed_at` are
    /// the times of the measurements that it takes, `events` those that it knows of.
    pub fn eligible(
        &self,
        observed_at: &[UtcInstant],
        stream: &StreamId,
        events: &[Registered],
    ) -> Result<(), NotEligible> {
        if !self.is_in_time() {
            return Err(NotEligible::Late);
        }
        let first = observed_at.iter().min();
        if *first.ok_or(NotEligible::NothingMeasured)? <= self.frozen_at {
            return Err(NotEligible::AfterMeasurement);
        }
        match released(self.entry.cutoff(), stream, events) {
            Some(_) => Ok(()),
            None => Err(NotEligible::NoRelease),
        }
    }
}

/// What is known about the delivery of the release of a cutoff. It tells nothing about
/// the forecasts for the outings: they never leave the valley.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    NoRelease,
    /// Neither confirmed nor refused yet.
    Unknown(Seq),
    Refused(Seq),
    Confirmed(Seq, UtcInstant),
}

impl Delivery {
    pub fn of(
        cutoff: UtcHour,
        (stream, recipient): (&StreamId, &str),
        events: &[Registered],
    ) -> Self {
        let Some(wanted) = released(cutoff, stream, events) else {
            return Self::NoRelease;
        };
        let is_it = |one_stream: &StreamId, seq: Seq, one: &str| {
            (one_stream, seq, one) == (stream, wanted, recipient)
        };
        let mut found = Self::Unknown(wanted);
        for one in events {
            match &one.event {
                Event::Confirmed {
                    stream,
                    seq,
                    recipient,
                } if is_it(stream, *seq, recipient) => {
                    return Self::Confirmed(wanted, one.happened_at);
                }
                Event::Refused {
                    stream,
                    seq,
                    recipient,
                    ..
                } if is_it(stream, *seq, recipient) => found = Self::Refused(wanted),
                _ => {}
            }
        }
        found
    }
}

/// The last release that was made of a cutoff.
fn released(cutoff: UtcHour, wanted: &StreamId, events: &[Registered]) -> Option<Seq> {
    let of_cutoff = events.iter().filter_map(|one| match &one.event {
        Event::Released {
            stream,
            seq,
            cutoff: Some(of),
            ..
        } if (stream, *of) == (wanted, cutoff) => Some(*seq),
        _ => None,
    });
    of_cutoff.max()
}

const EVENING: &str = "evening";

#[derive(Debug)]
pub struct OutingLog {
    database: Connection,
}

impl OutingLog {
    pub fn open(dir: &Path) -> Result<Self, OutingLogError> {
        fs::create_dir_all(dir)?;
        let mut database = Connection::open(dir.join(DATABASE))?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        database.pragma_update(None, "synchronous", "FULL")?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let version = transaction.pragma_query_value(None, "user_version", |row| row.get(0))?;
        match version {
            0 => {
                transaction.execute_batch(SCHEMA)?;
                transaction.pragma_update(None, "user_version", DATABASE_VERSION)?;
            }
            DATABASE_VERSION => {}
            _ => return Err(OutingLogError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(dir)?;
        Ok(Self { database })
    }

    /// Fixes entries, all of them or none, with one time that is asked for when nobody
    /// else can write.
    ///
    /// The first ones stay with their time. When any of them is known with other contents
    /// it is a conflict, and nothing is written.
    pub fn freeze(
        &mut self,
        entries: &[OutingEntry],
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Admission, OutingLogError> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now = now().ok_or(OutingLogError::Clock)?;
        let mut new = 0_u32;
        for entry in entries {
            let cutoff = entry.cutoff();
            if now < cutoff.start().into() {
                return Err(OutingLogError::BeforeCutoff(cutoff));
            }
            let (kind, id) = (entry.kind(), entry.id()?);
            let contents = serde_json::to_string(entry)?;
            let known: Option<String> = transaction
                .query_row(
                    "SELECT contents FROM entries WHERE kind = ?1 AND id = ?2",
                    [kind, &id],
                    |row| row.get(0),
                )
                .optional()?;
            match known {
                Some(known) if known == contents => {}
                Some(_) => return Ok(Admission::Conflict),
                None => {
                    transaction.execute(
                        "INSERT INTO entries (kind, id, cutoff_s, contents, frozen_at)
                         VALUES (?1, ?2, ?3, ?4, ?5)",
                        params![kind, id, cutoff.start().unix(), contents, now.to_string()],
                    )?;
                    new += 1;
                }
            }
        }
        transaction.commit()?;
        Ok(if new == 0 {
            Admission::Repeated(u32::try_from(entries.len()).unwrap_or(u32::MAX))
        } else {
            Admission::New(new)
        })
    }

    /// Everything that was fixed for a cutoff, in the order of writing.
    pub fn read(&self, cutoff: UtcHour) -> Result<Vec<Fixed>, OutingLogError> {
        let mut statement = self.database.prepare(
            "SELECT contents, frozen_at FROM entries WHERE cutoff_s = ?1 ORDER BY number",
        )?;
        let mut rows = statement.query([cutoff.start().unix()])?;
        let mut found = Vec::new();
        while let Some(row) = rows.next()? {
            let (contents, frozen_at): (String, String) = (row.get(0)?, row.get(1)?);
            found.push(Fixed {
                entry: serde_json::from_str(&contents)?,
                frozen_at: frozen_at
                    .parse()
                    .map_err(|_| OutingLogError::DatabaseTime(frozen_at))?,
            });
        }
        Ok(found)
    }

    /// The last cutoff that nothing more will come for.
    pub fn last_evening(&self) -> Result<Option<UtcHour>, OutingLogError> {
        let last: Option<i64> = self.database.query_row(
            "SELECT max(cutoff_s) FROM entries WHERE kind = ?1",
            [EVENING],
            |row| row.get(0),
        )?;
        let hour = |unix: i64| {
            let second = UtcSecond::from_unix(unix).and_then(UtcHour::try_from);
            second.map_err(|_| OutingLogError::DatabaseTime(unix.to_string()))
        };
        last.map(hour).transpose()
    }
}
