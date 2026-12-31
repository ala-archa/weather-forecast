//! What happened to the forecasts, each event with the times when it happened and when
//! it became known here.
//!
//! Only reports read this. The delivery still asks the node itself for its state.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::Admission;
use crate::domain::{Seq, Sha256Digest, StreamId, UtcHour, UtcInstant};

const DIRECTORY: &str = "events";
const DATABASE: &str = "events.db";
const DATABASE_VERSION: i64 = 1;
/// The server and the delivery write rarely and little.
const BUSY_TIMEOUT: Duration = Duration::from_secs(1);

const SCHEMA: &str = "
    CREATE TABLE events (
        number INTEGER PRIMARY KEY AUTOINCREMENT,
        id TEXT NOT NULL UNIQUE,
        contents TEXT NOT NULL,
        happened_at TEXT NOT NULL,
        registered_at TEXT NOT NULL
    ) STRICT;
";

#[derive(Debug, Error)]
pub enum EventError {
    #[error("events: {0}")]
    Io(#[from] io::Error),
    #[error("event database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("event database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("event database holds a wrong value: {0}")]
    DatabaseValue(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The inputs of an hour are fixed.
    Closed {
        cutoff: UtcHour,
        snapshot: Sha256Digest,
    },
    /// The server did not work at that hour. It will not be made up for later.
    Missed { cutoff: UtcHour },
    /// A release waits for the delivery.
    Released {
        stream: StreamId,
        seq: Seq,
        manifest: Sha256Digest,
        /// Absent in the events of the versions that did not write it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff: Option<UtcHour>,
    },
    /// The node says that this release is active. Whether anybody has seen it is not known.
    Confirmed {
        stream: StreamId,
        seq: Seq,
        recipient: String,
    },
    Refused {
        stream: StreamId,
        seq: Seq,
        recipient: String,
        reason: String,
    },
}

impl Event {
    /// Events with the same name are one event. An hour is either closed or missed.
    fn id(&self) -> String {
        match self {
            Self::Closed { cutoff, .. } | Self::Missed { cutoff } => format!("cutoff/{cutoff}"),
            Self::Released { stream, seq, .. } => format!("released/{stream}/{seq}"),
            Self::Confirmed {
                stream,
                seq,
                recipient,
            } => format!("confirmed/{stream}/{seq}/{recipient}"),
            Self::Refused {
                stream,
                seq,
                recipient,
                reason,
            } => format!("refused/{stream}/{seq}/{recipient}/{reason}"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub number: i64,
    pub event: Event,
    pub happened_at: UtcInstant,
    pub registered_at: UtcInstant,
}

/// Every thread that needs it opens its own one.
#[derive(Debug)]
pub struct EventLog {
    database: Connection,
}

impl EventLog {
    pub fn open(root: &Path) -> Result<Self, EventError> {
        let dir = root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        sync_dir(root)?;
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
            _ => return Err(EventError::DatabaseVersion(version)),
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database })
    }

    /// Registers events, all of them or none, each with the time when it happened.
    ///
    /// A repeat changes nothing, not even the times. Other contents of a known event are
    /// a conflict, the first ones stay.
    pub fn register(
        &mut self,
        events: &[(Event, UtcInstant)],
        now: UtcInstant,
    ) -> Result<Vec<Admission>, EventError> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let last: Option<String> = transaction
            .query_row(
                "SELECT registered_at FROM events ORDER BY number DESC LIMIT 1",
                [],
                |row| row.get(0),
            )
            .optional()?;
        // The order of the numbers and of the times is the same, however the clock moves.
        let now = match last {
            Some(last) => now.max(parsed(&last)?),
            None => now,
        };
        let mut admissions = Vec::with_capacity(events.len());
        for (event, happened_at) in events {
            let id = event.id();
            let contents = serde_json::to_string(event)
                .map_err(|error| EventError::DatabaseValue(error.to_string()))?;
            let known: Option<String> = transaction
                .query_row("SELECT contents FROM events WHERE id = ?1", [&id], |row| {
                    row.get(0)
                })
                .optional()?;
            admissions.push(match known {
                Some(known) if known == contents => Admission::Repeated(1),
                Some(_) => Admission::Conflict,
                None => {
                    transaction.execute(
                        "INSERT INTO events (id, contents, happened_at, registered_at)
                         VALUES (?1, ?2, ?3, ?4)",
                        params![id, contents, happened_at.to_string(), now.to_string()],
                    )?;
                    Admission::New(1)
                }
            });
        }
        transaction.commit()?;
        Ok(admissions)
    }

    /// Number of the last event, the boundary of a repeatable reading.
    pub fn last_number(&self) -> Result<i64, EventError> {
        Ok(self
            .database
            .query_row("SELECT coalesce(max(number), 0) FROM events", [], |row| {
                row.get(0)
            })?)
    }

    /// Events that had happened and were known here by the given time, in the order of
    /// their registration. Those after the boundary are left out: they may have come
    /// since at the very same time.
    pub fn known_at(
        &self,
        time: UtcInstant,
        last_number: i64,
    ) -> Result<Vec<Registered>, EventError> {
        let mut statement = self.database.prepare(
            "SELECT number, contents, happened_at, registered_at FROM events
             WHERE number <= ?1 ORDER BY number",
        )?;
        let mut rows = statement.query([last_number])?;
        let mut known = Vec::new();
        while let Some(row) = rows.next()? {
            let registered_at: UtcInstant = parsed(&row.get::<_, String>(3)?)?;
            if registered_at > time {
                break;
            }
            let happened_at: UtcInstant = parsed(&row.get::<_, String>(2)?)?;
            if happened_at > time {
                continue;
            }
            let contents: String = row.get(1)?;
            known.push(Registered {
                number: row.get(0)?,
                event: serde_json::from_str(&contents)
                    .map_err(|_| EventError::DatabaseValue(contents))?,
                happened_at,
                registered_at,
            });
        }
        Ok(known)
    }
}

fn parsed(text: &str) -> Result<UtcInstant, EventError> {
    text.parse()
        .map_err(|_| EventError::DatabaseValue(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct TestDir(PathBuf);

    impl TestDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ala-{name}-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn at(text: &str) -> UtcInstant {
        format!("2026-12-31T{text}Z").parse().unwrap()
    }

    fn cutoff() -> UtcHour {
        "2026-12-31T12:00:00Z".parse().unwrap()
    }

    fn seq(number: u64) -> Seq {
        number.try_into().unwrap()
    }

    fn released(number: u64, contents: &[u8]) -> Event {
        Event::Released {
            stream: "test".parse().unwrap(),
            seq: seq(number),
            manifest: Sha256Digest::of(contents),
            cutoff: Some(cutoff()),
        }
    }

    fn confirmed(number: u64, recipient: &str) -> Event {
        Event::Confirmed {
            stream: "test".parse().unwrap(),
            seq: seq(number),
            recipient: recipient.to_owned(),
        }
    }

    fn known(log: &EventLog, time: &str) -> Vec<Event> {
        let known = log.known_at(at(time), log.last_number().unwrap()).unwrap();
        known.into_iter().map(|one| one.event).collect()
    }

    /// J01 with the times of the specification.
    #[test]
    fn confirmation_is_known_only_after_its_registration() {
        let root = TestDir::new("event-times");
        let mut log = EventLog::open(&root.0).unwrap();
        let closed = Event::Closed {
            cutoff: cutoff(),
            snapshot: Sha256Digest::of(b"inputs"),
        };
        let (map, ack) = (released(7, b"map"), confirmed(7, "hut"));
        let mut register = |event: &Event, happened: &str, now: &str| {
            log.register(&[(event.clone(), at(happened))], at(now))
                .unwrap()[0]
        };
        register(&closed, "12:00:00", "12:00:01");
        register(&map, "12:07:00", "12:07:00");
        // The answer of the node has come at 12:35, but it is written only at 12:40.
        register(&ack, "12:35:00", "12:40:00");
        assert_eq!(known(&log, "12:00:00"), []);
        assert_eq!(known(&log, "12:10:00"), [closed.clone(), map.clone()]);
        assert_eq!(known(&log, "12:36:00"), [closed.clone(), map.clone()]);
        assert_eq!(known(&log, "12:39:59.999999999").len(), 2);
        assert_eq!(known(&log, "12:40:00"), [closed, map, ack]);
    }

    #[test]
    fn repeat_changes_nothing_and_a_conflict_keeps_the_first() {
        let root = TestDir::new("event-repeats");
        let mut log = EventLog::open(&root.0).unwrap();
        // Two handlers of the same delivery.
        let mut other = EventLog::open(&root.0).unwrap();
        let register = |log: &mut EventLog, event: Event, time: &str| {
            log.register(&[(event, at(time))], at(time)).unwrap()[0]
        };
        let new = Admission::New(1);
        assert_eq!(register(&mut log, confirmed(7, "hut"), "12:35:00"), new);
        assert_eq!(
            register(&mut other, confirmed(7, "hut"), "12:50:00"),
            Admission::Repeated(1)
        );
        // Another release or another node is another event.
        assert_eq!(register(&mut log, confirmed(8, "hut"), "12:51:00"), new);
        assert_eq!(register(&mut log, confirmed(7, "camp"), "12:52:00"), new);
        assert_eq!(register(&mut log, released(7, b"one"), "12:53:00"), new);
        let conflict = register(&mut other, released(7, b"two"), "12:54:00");
        assert_eq!(conflict, Admission::Conflict);
        let missed = Event::Missed { cutoff: cutoff() };
        assert_eq!(register(&mut log, missed, "13:00:00"), new);
        let closed = Event::Closed {
            cutoff: cutoff(),
            snapshot: Sha256Digest::of(b"late"),
        };
        assert_eq!(
            register(&mut log, closed, "13:01:00"),
            Admission::Conflict,
            "a missed hour is not made up for"
        );
        let events = log.known_at(at("14:00:00"), i64::MAX).unwrap();
        assert_eq!(events.len(), 5);
        assert_eq!(events[0].registered_at, at("12:35:00"));
        assert_eq!(events[3].event, released(7, b"one"));
    }

    #[test]
    fn release_of_a_former_version_has_no_cutoff() {
        let contents = |event: &Event| serde_json::to_string(event).unwrap();
        let new = contents(&released(7, b"map"));
        let cutoff = r#","cutoff":"2026-12-31T12:00:00Z""#;
        assert!(new.contains(cutoff), "{new}");
        let old = new.replace(cutoff, "");
        let event: Event = serde_json::from_str(&old).unwrap();
        assert!(matches!(event, Event::Released { cutoff: None, .. }));
        assert_eq!(contents(&event), old);
    }

    #[test]
    fn reading_is_repeatable_at_one_time() {
        let root = TestDir::new("event-boundary");
        let mut log = EventLog::open(&root.0).unwrap();
        let time = "12:35:00.000000001";
        let mut register = |event: Event, now: &str| {
            log.register(&[(event, at("12:00:00"))], at(now)).unwrap();
            log.last_number().unwrap()
        };
        let boundary = register(confirmed(7, "hut"), time);
        // The clock has gone back, the order of the events has not.
        register(confirmed(8, "hut"), "12:20:00");
        drop(log);
        let log = EventLog::open(&root.0).unwrap();
        let events = log.known_at(at(time), i64::MAX).unwrap();
        assert_eq!(events.len(), 2);
        assert_eq!(events[1].registered_at, at(time));
        assert_eq!(log.known_at(at(time), boundary).unwrap(), events[..1]);
        assert_eq!(known(&log, "12:35:00"), []);
    }

    #[test]
    fn event_of_the_future_waits_for_its_time() {
        let root = TestDir::new("event-future");
        let mut log = EventLog::open(&root.0).unwrap();
        log.register(&[(confirmed(7, "hut"), at("13:00:00"))], at("12:00:00"))
            .unwrap();
        log.register(&[(confirmed(8, "hut"), at("12:00:00"))], at("12:00:00"))
            .unwrap();
        assert_eq!(known(&log, "12:30:00"), [confirmed(8, "hut")]);
        assert_eq!(known(&log, "13:00:00").len(), 2);
    }
}
