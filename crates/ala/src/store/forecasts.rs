//! Forecasts of single places as they were calculated, before any correction.
//!
//! A forecast is written once and never changes. Later steps compare it with what was
//! measured, so the time of its fixing is kept apart from its cutoff.

use std::path::Path;
use std::time::Duration;
use std::{fs, io};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use thiserror::Error;

use super::files::sync_dir;
use super::ledger::Admission;
use super::schema;
use crate::domain::{Sha256Digest, UtcHour, UtcInstant, UtcSecond};

const DIRECTORY: &str = "forecasts";
const DATABASE: &str = "forecasts.db";
const BUSY_TIMEOUT: Duration = Duration::from_secs(10);

/// Longest time from a cutoff to a forecast that is compared as one made in time.
pub const IN_TIME_S: i64 = 8 * 60;

const SCHEMA: &str = "
    CREATE TABLE forecasts (
        id INTEGER PRIMARY KEY,
        cutoff_s INTEGER NOT NULL,
        site TEXT NOT NULL,
        site_version TEXT NOT NULL,
        variant TEXT NOT NULL,
        snapshot TEXT NOT NULL,
        frozen_at TEXT NOT NULL,
        details TEXT NOT NULL,
        UNIQUE (site, site_version, variant, cutoff_s)
    ) STRICT;
    CREATE TABLE hours (
        forecast INTEGER NOT NULL REFERENCES forecasts (id),
        number INTEGER NOT NULL,
        valid_s INTEGER NOT NULL,
        temperature REAL,
        missing TEXT,
        details TEXT NOT NULL,
        PRIMARY KEY (forecast, number),
        CHECK ((temperature IS NULL) = (missing IS NOT NULL))
    ) STRICT, WITHOUT ROWID;
";

#[derive(Debug, Error)]
pub enum ForecastError {
    #[error("forecasts: {0}")]
    Io(#[from] io::Error),
    #[error("forecast database: {0}")]
    Database(#[from] rusqlite::Error),
    #[error("forecast database of version {0} is not supported")]
    DatabaseVersion(i64),
    #[error("forecast database holds a wrong value: {0}")]
    DatabaseValue(String),
    #[error("the time is not known")]
    Clock,
    #[error("the forecast cannot be fixed before its cutoff {0}")]
    BeforeCutoff(UtcHour),
}

/// Which forecast it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForecastKey {
    pub cutoff: UtcHour,
    pub site: String,
    /// Changes together with the place or its height.
    pub site_version: Sha256Digest,
    /// Way of the calculation.
    pub variant: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FrozenHour {
    pub start: UtcSecond,
    /// In °C before any correction, or the reason why there is none.
    pub temperature: Result<f64, String>,
    /// Everything else as JSON.
    pub details: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Frozen {
    pub snapshot: Sha256Digest,
    pub frozen_at: UtcInstant,
    /// Inputs as JSON.
    pub details: String,
    /// From the hour of the cutoff on, those without a temperature too. Kept inputs alone
    /// have none.
    pub hours: Vec<FrozenHour>,
}

/// Whether a forecast that was fixed at the given time may be compared as one made ahead
/// of the hour. The one that has caught up later belongs only to the history, whatever its
/// cutoff is.
pub fn is_in_time(cutoff: UtcHour, frozen_at: UtcInstant, valid: UtcSecond) -> bool {
    let limit = i128::from(IN_TIME_S) * 1_000_000_000;
    let delay = frozen_at.nanos_since(cutoff.start().into());
    (0..=limit).contains(&delay) && frozen_at < valid.into()
}

#[derive(Debug)]
pub struct ForecastLog {
    database: Connection,
}

impl ForecastLog {
    pub fn open(root: &Path) -> Result<Self, ForecastError> {
        let dir = root.join(DIRECTORY);
        fs::create_dir_all(&dir)?;
        sync_dir(root)?;
        let mut database = Connection::open(dir.join(DATABASE))?;
        database.busy_timeout(BUSY_TIMEOUT)?;
        database.pragma_update_and_check(None, "journal_mode", "WAL", |_| Ok(()))?;
        database.pragma_update(None, "synchronous", "FULL")?;
        let transaction = database.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(other) = schema::update(&transaction, &[SCHEMA])? {
            return Err(ForecastError::DatabaseVersion(other));
        }
        transaction.commit()?;
        sync_dir(&dir)?;
        Ok(Self { database })
    }

    pub fn has(&self, key: &ForecastKey) -> Result<bool, ForecastError> {
        Ok(find(&self.database, key)?.is_some())
    }

    /// Keeps a forecast, all of its hours or none. The clock is asked when nobody else can
    /// write, so the forecast was ready by the time that is kept with it.
    ///
    /// The first forecast stays with its time, other contents are a conflict.
    pub fn freeze(
        &mut self,
        key: &ForecastKey,
        snapshot: Sha256Digest,
        (details, hours): (&str, &[FrozenHour]),
        now: impl FnOnce() -> Option<UtcInstant>,
    ) -> Result<Admission, ForecastError> {
        let transaction = self
            .database
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(id) = find(&transaction, key)? {
            let kept = read(&transaction, id)?;
            let is_same =
                kept.snapshot == snapshot && kept.details == details && kept.hours == hours;
            return Ok(if is_same {
                Admission::Repeated(1)
            } else {
                Admission::Conflict
            });
        }
        let now = now().ok_or(ForecastError::Clock)?;
        if now < key.cutoff.start().into() {
            return Err(ForecastError::BeforeCutoff(key.cutoff));
        }
        insert(&transaction, key, (snapshot, now), (details, hours))?;
        transaction.commit()?;
        Ok(Admission::New(1))
    }

    /// Ways of the calculation that the place has forecasts of, in the alphabetical order.
    pub fn variants(
        &self,
        site: &str,
        site_version: Sha256Digest,
    ) -> Result<Vec<String>, ForecastError> {
        let mut statement = self.database.prepare(
            "SELECT DISTINCT variant FROM forecasts WHERE site = ?1 AND site_version = ?2
             ORDER BY variant",
        )?;
        let found = statement.query_map([site, &site_version.to_string()], |row| row.get(0))?;
        Ok(found.collect::<Result<_, _>>()?)
    }

    /// Places that have a forecast of this cutoff, whichever they are.
    pub fn places(
        &self,
        cutoff: UtcHour,
        variant: &str,
    ) -> Result<Vec<ForecastKey>, ForecastError> {
        let mut statement = self.database.prepare(
            "SELECT site, site_version FROM forecasts WHERE cutoff_s = ?1 AND variant = ?2
             ORDER BY site, site_version",
        )?;
        let found = statement.query_map(params![cutoff.start().unix(), variant], |row| {
            Ok((row.get(0)?, row.get::<_, String>(1)?))
        })?;
        found
            .map(|row| {
                let (site, version) = row?;
                Ok(ForecastKey {
                    cutoff,
                    site,
                    site_version: version
                        .parse()
                        .map_err(|_| ForecastError::DatabaseValue(version.clone()))?,
                    variant: variant.to_owned(),
                })
            })
            .collect()
    }

    pub fn read(&self, key: &ForecastKey) -> Result<Option<Frozen>, ForecastError> {
        let id = find(&self.database, key)?;
        id.map(|id| read(&self.database, id)).transpose()
    }
}

fn find(database: &Connection, key: &ForecastKey) -> Result<Option<i64>, ForecastError> {
    Ok(database
        .query_row(
            "SELECT id FROM forecasts
             WHERE site = ?1 AND site_version = ?2 AND variant = ?3 AND cutoff_s = ?4",
            params![
                key.site,
                key.site_version.to_string(),
                key.variant,
                key.cutoff.start().unix()
            ],
            |row| row.get(0),
        )
        .optional()?)
}

fn insert(
    transaction: &Transaction<'_>,
    key: &ForecastKey,
    (snapshot, now): (Sha256Digest, UtcInstant),
    (details, hours): (&str, &[FrozenHour]),
) -> Result<(), ForecastError> {
    transaction.execute(
        "INSERT INTO forecasts
             (cutoff_s, site, site_version, variant, snapshot, frozen_at, details)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            key.cutoff.start().unix(),
            key.site,
            key.site_version.to_string(),
            key.variant,
            snapshot.to_string(),
            now.to_string(),
            details,
        ],
    )?;
    let id = transaction.last_insert_rowid();
    let mut statement = transaction.prepare("INSERT INTO hours VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
    for (number, hour) in (0_i64..).zip(hours) {
        statement.execute(params![
            id,
            number,
            hour.start.unix(),
            hour.temperature.as_ref().ok(),
            hour.temperature.as_ref().err(),
            hour.details,
        ])?;
    }
    Ok(())
}

fn read(database: &Connection, id: i64) -> Result<Frozen, ForecastError> {
    let (snapshot, frozen_at, details): (String, String, String) = database.query_row(
        "SELECT snapshot, frozen_at, details FROM forecasts WHERE id = ?1",
        [id],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    )?;
    let mut statement = database.prepare(
        "SELECT valid_s, temperature, missing, details FROM hours
         WHERE forecast = ?1 ORDER BY number",
    )?;
    let mut rows = statement.query([id])?;
    let mut hours = Vec::new();
    while let Some(row) = rows.next()? {
        let (valid_s, temperature): (i64, Option<f64>) = (row.get(0)?, row.get(1)?);
        let start = UtcSecond::from_unix(valid_s)
            .map_err(|_| ForecastError::DatabaseValue(valid_s.to_string()))?;
        hours.push(FrozenHour {
            start,
            temperature: match temperature {
                Some(temperature) => Ok(temperature),
                None => Err(row.get(2)?),
            },
            details: row.get(3)?,
        });
    }
    Ok(Frozen {
        snapshot: parsed(&snapshot)?,
        frozen_at: parsed(&frozen_at)?,
        details,
        hours,
    })
}

fn parsed<T: std::str::FromStr>(text: &str) -> Result<T, ForecastError> {
    text.parse()
        .map_err(|_| ForecastError::DatabaseValue(text.to_owned()))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    struct Root(PathBuf);

    impl Root {
        fn new(name: &str) -> Self {
            let base = std::env::temp_dir();
            let dir = base.join(format!("ala-forecasts-{}-{name}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn at(text: &str) -> UtcInstant {
        format!("2026-12-31T{text}Z").parse().unwrap()
    }

    fn key(cutoff: &str) -> ForecastKey {
        ForecastKey {
            cutoff: cutoff.parse().unwrap(),
            site: "hut".to_owned(),
            site_version: Sha256Digest::of(b"3370"),
            variant: "baseline-1".to_owned(),
        }
    }

    fn hours(first: f64) -> Vec<FrozenHour> {
        let hour = |time: &str, temperature| FrozenHour {
            start: at(time).second(),
            temperature,
            details: "{}".to_owned(),
        };
        let missing = Err("gfs: there is no fresh run".to_owned());
        vec![
            hour("12:00:00", Ok(first)),
            hour("13:00:00", missing),
            hour("14:00:00", Ok(0.1 + 0.2)),
        ]
    }

    #[test]
    fn first_forecast_stays_with_its_own_time() {
        let root = Root::new("first");
        let mut log = ForecastLog::open(&root.0).unwrap();
        let key = key("2026-12-31T12:00:00Z");
        let snapshot = Sha256Digest::of(b"inputs");
        assert!(!log.has(&key).unwrap());
        let mut freeze = |first, time| {
            log.freeze(&key, snapshot, ("{}", &hours(first)), || Some(at(time)))
                .unwrap()
        };
        assert_eq!(freeze(-7.4, "12:03:00.000000001"), Admission::New(1));
        // Neither a repeat nor another result changes the time or the numbers.
        assert_eq!(freeze(-7.4, "15:00:00"), Admission::Repeated(1));
        assert_eq!(freeze(-7.5, "15:00:00"), Admission::Conflict);
        drop(log);
        let log = ForecastLog::open(&root.0).unwrap();
        assert!(log.has(&key).unwrap());
        let kept = log.read(&key).unwrap().unwrap();
        assert_eq!(kept.frozen_at, at("12:03:00.000000001"));
        assert_eq!((kept.snapshot, kept.hours), (snapshot, hours(-7.4)));
        // Another height of the place or another way is another forecast.
        let mut others = [key.clone(), key.clone()];
        others[0].site_version = Sha256Digest::of(b"3372");
        others[1].variant = "a-trio".to_owned();
        assert!(others.iter().all(|other| !log.has(other).unwrap()));

        let mut log = log;
        for other in &others {
            log.freeze(other, snapshot, ("{}", &[]), || Some(at("12:04:00")))
                .unwrap();
        }
        let variants = |version| log.variants("hut", version).unwrap();
        assert_eq!(variants(key.site_version), ["a-trio", "baseline-1"]);
        assert_eq!(variants(others[0].site_version), ["baseline-1"]);
    }

    #[test]
    fn t02_late_forecast_is_not_ahead_of_its_hour() {
        let cutoff: UtcHour = "2026-12-31T12:00:00Z".parse().unwrap();
        let in_time = |frozen, valid| is_in_time(cutoff, at(frozen), at(valid).second());
        assert!(in_time("12:00:00", "13:00:00"));
        assert!(in_time("12:08:00", "13:00:00"));
        assert!(!in_time("12:08:00.000000001", "13:00:00"));
        assert!(!in_time("11:59:59.999", "13:00:00"));
        // The hour of the cutoff has begun already.
        assert!(!in_time("12:00:00", "12:00:00"));
    }

    #[test]
    fn forecast_needs_a_known_time_after_its_cutoff() {
        let root = Root::new("time");
        let mut log = ForecastLog::open(&root.0).unwrap();
        let key = key("2026-12-31T12:00:00Z");
        let mut freeze = |now| {
            let snapshot = Sha256Digest::of(b"inputs");
            log.freeze(&key, snapshot, ("{}", &hours(0.0)), || now)
        };
        assert!(matches!(freeze(None), Err(ForecastError::Clock)));
        let early = freeze(Some(at("11:59:59.999")));
        assert!(matches!(early, Err(ForecastError::BeforeCutoff(_))));
        assert_eq!(freeze(Some(at("12:00:00"))).unwrap(), Admission::New(1));
    }
}
