//! What the valley server has downloaded during the last day.
//!
//! All sources share one budget. Bytes are reserved before a request starts and charged
//! when it ends, so that parallel requests cannot exceed the budget together. A reserve
//! left by a crash is charged in full.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use super::files::sync_dir;
use super::lock::{FileLock, LockError};
use crate::domain::UtcInstant;

const DIRECTORY: &str = "traffic";
const DATABASE: &str = "traffic.db";
const LOCK: &str = "traffic.lock";
const DATABASE_VERSION: i64 = 1;
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
const WINDOW_S: i64 = 24 * 3600;
/// Older charges only explain the past.
const KEEP_S: i64 = 30 * WINDOW_S;

const SCHEMA: &str = "
    CREATE TABLE charges (
        id INTEGER PRIMARY KEY,
        source TEXT NOT NULL,
        is_nwp INTEGER NOT NULL,
        is_service INTEGER NOT NULL,
        at_s INTEGER NOT NULL,
        reserved INTEGER NOT NULL,
        spent INTEGER,
        is_recovered INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    CREATE INDEX charges_by_time ON charges (at_s);
    CREATE INDEX open_charges ON charges (id) WHERE spent IS NULL;
    CREATE TABLE refusals (
        host TEXT PRIMARY KEY,
        status INTEGER NOT NULL,
        since TEXT NOT NULL
    ) STRICT;
";

#[derive(Debug, Error)]
pub enum TrafficError {
    #[error("traffic: {0}")]
    Io(#[from] io::Error),
    #[error(transparent)]
    Lock(#[from] LockError),
    #[error("traffic database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("traffic database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("traffic database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("limits of the traffic contradict each other")]
    Limits,
    #[error("{asked} bytes do not fit into the budget, {left} are left")]
    Exhausted { asked: u64, left: u64 },
    #[error("charge {0} is not open")]
    NotOpen(i64),
}

/// Bytes of any 24 hours.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub all: u64,
    /// Part of `all`.
    pub nwp: u64,
    /// Part of `nwp` that is kept for indexes and repeated requests. They may take more.
    pub service: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channel {
    Nwp,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    Data,
    /// An index or a repeated request.
    Service,
}

/// Right to receive a number of bytes. It stays taken until it is settled.
#[derive(Debug)]
#[must_use]
pub struct Lease {
    id: i64,
    bytes: u64,
}

impl Lease {
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Share {
    pub spent: u64,
    pub reserved: u64,
}

impl Share {
    fn add(&mut self, other: Self) {
        self.spent += other.spent;
        self.reserved += other.reserved;
    }

    fn taken(self) -> u64 {
        self.spent.saturating_add(self.reserved)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub all: Share,
    pub nwp: Share,
    /// Indexes and repeated requests, part of `nwp`.
    pub service: Share,
}

/// Host that has refused access. Nothing is asked there until somebody has looked at it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub host: String,
    pub status: u16,
    pub since: UtcInstant,
}

/// One process at a time holds the budget.
#[derive(Debug)]
pub struct Traffic {
    database: Connection,
    limits: Limits,
    /// Ended requests that could not be written: number, time and bytes.
    unwritten: Vec<(i64, Option<i64>, i64)>,
    _lock: FileLock,
}

impl Traffic {
    /// Charges in full what was reserved when the previous process ended.
    pub fn open(root: &Path, limits: Limits, now: UtcInstant) -> Result<Self, TrafficError> {
        if limits.nwp > limits.all || limits.service >= limits.nwp {
            return Err(TrafficError::Limits);
        }
        let dir = root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        sync_dir(root)?;
        let lock = FileLock::acquire(&dir.join(LOCK))?;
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
            _ => return Err(TrafficError::DatabaseVersion(version)),
        }
        transaction.execute(
            "UPDATE charges SET spent = reserved, at_s = max(at_s, ?1), is_recovered = 1
             WHERE spent IS NULL",
            [now.second().unix()],
        )?;
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self {
            database,
            limits,
            unwritten: Vec::new(),
            _lock: lock,
        })
    }

    /// Takes bytes of the budget before a request starts.
    pub fn reserve(
        &mut self,
        now: UtcInstant,
        source: &str,
        channel: Channel,
        purpose: Purpose,
        bytes: u64,
    ) -> Result<Lease, TrafficError> {
        self.write()?;
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let now_s = now.second().unix();
        let usage = usage(&transaction, now_s)?;
        let left = self.limits.left(usage, channel, purpose);
        if bytes > left {
            return Err(TrafficError::Exhausted { asked: bytes, left });
        }
        transaction.execute(
            "DELETE FROM charges WHERE at_s < ?1 AND spent IS NOT NULL",
            [now_s - KEEP_S],
        )?;
        transaction.execute(
            "INSERT INTO charges (source, is_nwp, is_service, at_s, reserved)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                source,
                channel == Channel::Nwp,
                purpose == Purpose::Service,
                now_s,
                signed(bytes)?
            ],
        )?;
        let id = transaction.last_insert_rowid();
        transaction.commit()?;
        Ok(Lease { id, bytes })
    }

    /// Charges what has really come, after a failure too, and frees the rest.
    ///
    /// Without a known time the charge keeps the time of its request. What cannot be
    /// written stays reserved and is written before the next reserve.
    pub fn settle(
        &mut self,
        lease: &Lease,
        now: Option<UtcInstant>,
        spent: u64,
    ) -> Result<(), TrafficError> {
        let now_s = now.map(|now| now.second().unix());
        self.unwritten.push((lease.id, now_s, signed(spent)?));
        self.write()
    }

    fn write(&mut self) -> Result<(), TrafficError> {
        while let Some(&(id, now_s, spent)) = self.unwritten.last() {
            let changed = self.database.execute(
                "UPDATE charges SET spent = ?2, at_s = max(at_s, coalesce(?3, at_s))
                 WHERE id = ?1 AND spent IS NULL",
                params![id, spent, now_s],
            )?;
            self.unwritten.pop();
            if changed != 1 {
                return Err(TrafficError::NotOpen(id));
            }
        }
        Ok(())
    }

    pub fn usage(&self, now: UtcInstant) -> Result<Usage, TrafficError> {
        usage(&self.database, now.second().unix())
    }

    /// Bytes that one source has cost since a time, with those that are still on the way.
    pub fn spent_since(&self, source: &str, since: UtcInstant) -> Result<u64, TrafficError> {
        let spent = self.database.query_row(
            "SELECT coalesce(sum(coalesce(spent, reserved)), 0) FROM charges
             WHERE source = ?1 AND at_s >= ?2",
            params![source, since.second().unix()],
            |row| row.get(0),
        )?;
        unsigned(spent)
    }

    /// Bytes that a request may still ask for. A later time tells what will be left when
    /// the older charges have gone out of the window.
    pub fn left(
        &self,
        now: UtcInstant,
        channel: Channel,
        purpose: Purpose,
    ) -> Result<u64, TrafficError> {
        Ok(self.limits.left(self.usage(now)?, channel, purpose))
    }

    /// Keeps the first refusal, a restart does not forget it.
    pub fn refuse(&mut self, host: &str, status: u16, now: UtcInstant) -> Result<(), TrafficError> {
        self.database.execute(
            "INSERT INTO refusals VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            params![host, status, now.to_string()],
        )?;
        Ok(())
    }

    pub fn refusal(&self, host: &str) -> Result<Option<Refusal>, TrafficError> {
        let found: Option<(u16, String)> = self
            .database
            .query_row(
                "SELECT status, since FROM refusals WHERE host = ?1",
                [host],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        found
            .map(|(status, since)| {
                Ok(Refusal {
                    host: host.to_owned(),
                    status,
                    since: since
                        .parse()
                        .map_err(|_| TrafficError::DatabaseValue(since))?,
                })
            })
            .transpose()
    }

    /// Allows the host again. Tells whether it was refused.
    pub fn allow(&mut self, host: &str) -> Result<bool, TrafficError> {
        let changed = self
            .database
            .execute("DELETE FROM refusals WHERE host = ?1", [host])?;
        Ok(changed > 0)
    }
}

impl Limits {
    fn left(self, usage: Usage, channel: Channel, purpose: Purpose) -> u64 {
        let all = self.all.saturating_sub(usage.all.taken());
        if channel == Channel::Other {
            return all;
        }
        let kept = match purpose {
            Purpose::Data => self.service.saturating_sub(usage.service.taken()),
            Purpose::Service => 0,
        };
        let nwp = self.nwp.saturating_sub(kept);
        all.min(nwp.saturating_sub(usage.nwp.taken()))
    }
}

/// Charges with a later time count too: the clock may have been set back.
fn usage(database: &Connection, now_s: i64) -> Result<Usage, TrafficError> {
    let mut query = database.prepare(
        "SELECT is_nwp, is_service, coalesce(sum(spent), 0),
             coalesce(sum(CASE WHEN spent IS NULL THEN reserved END), 0)
         FROM charges WHERE at_s > ?1 OR spent IS NULL GROUP BY is_nwp, is_service",
    )?;
    let mut rows = query.query([now_s - WINDOW_S])?;
    let mut usage = Usage::default();
    while let Some(row) = rows.next()? {
        let share = Share {
            spent: unsigned(row.get(2)?)?,
            reserved: unsigned(row.get(3)?)?,
        };
        let (is_nwp, is_service): (bool, bool) = (row.get(0)?, row.get(1)?);
        usage.all.add(share);
        if is_nwp {
            usage.nwp.add(share);
        }
        if is_nwp && is_service {
            usage.service.add(share);
        }
    }
    Ok(usage)
}

fn unsigned(number: i64) -> Result<u64, TrafficError> {
    u64::try_from(number).map_err(|_| TrafficError::DatabaseValue(number.to_string()))
}

fn signed(number: u64) -> Result<i64, TrafficError> {
    i64::try_from(number).map_err(|_| TrafficError::DatabaseValue(number.to_string()))
}

#[cfg(test)]
mod tests;
