//! A calibration for the mark of rain that is tried on days which it has not seen.
//!
//! Everything about the trial is written down before its test begins: the outing, the
//! place, the way of training, the control and both periods. The rows of the training are
//! named by their digest. A result out of anything else is refused, not corrected.

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::rain_fits::{Entry, FitKey};
use crate::config::is_fit_set_name;
use crate::core::{RainDay, RainTrainingError, TrainedRain, train_rain};
use crate::domain::{Sha256Digest, UtcInstant, UtcSecond};

/// Changes with anything that can give other coefficients out of the same rows.
pub const ALGORITHM: &str = "logistic-l2-1";
/// How often the days of the training had the mark.
pub const CONTROL: &str = "training-frequency";
const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;
/// Between the end of the training and the first outing of the test, and the delay of the
/// truth comes on top of it.
const GAP_H: u32 = 72;

/// What is fixed before the test.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RainTrial {
    pub id: String,
    pub algorithm: String,
    pub control: String,
    pub key: FitKey,
    /// Starts of the first and of the last outing.
    pub train: [UtcSecond; 2],
    pub test: [UtcSecond; 2],
    /// After so many hours the mark of an outing is taken as it is known then.
    pub truth_delay_h: u32,
    pub registered_at: UtcInstant,
    /// Of the rows of the training, see [`rows_digest`].
    pub train_sha256: Sha256Digest,
}

/// One outing with a known outcome.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RainRow {
    pub key: FitKey,
    pub start: UtcSecond,
    /// Mean of the members in mm.
    pub water: f64,
    pub is_marked: bool,
    /// When the forecast was, it has to be before the outing.
    pub forecast_ready_at: UtcInstant,
    pub mark_ready_at: UtcInstant,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RainTrialResult {
    pub entry: Entry,
    /// Dates of the training, of them with the mark, and steps until it converged.
    pub days: usize,
    pub marked: usize,
    pub steps: u32,
    pub test_sha256: Sha256Digest,
    pub test_days: usize,
    /// Dates of both periods without a row. They are not dry days.
    pub absent: [i64; 2],
    pub test_marked: usize,
    /// Mean squares of the errors on the test.
    pub brier: f64,
    pub control_brier: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RainTrialError {
    #[error("the trial is of another way of training or of another control")]
    OtherRules,
    #[error("the periods are not in order or are too close to each other")]
    Periods,
    #[error("the settings could not name a set of calibrations like this trial")]
    Name,
    #[error("the trial was registered before the last mark of its training was taken")]
    RegisteredEarly,
    #[error("the trial was registered after its test had begun")]
    RegisteredLate,
    #[error("the outing at {0} is of another kind")]
    OtherOuting(UtcSecond),
    #[error("the outing at {0} is outside of its period")]
    OutsidePeriod(UtcSecond),
    #[error("the outings are not one a day in their order")]
    Order,
    #[error("the forecast of the outing at {0} was late")]
    LateForecast(UtcSecond),
    #[error("the mark of the outing at {0} was late")]
    LateMark(UtcSecond),
    #[error("the rows of the training are not those that were registered")]
    OtherRows,
    #[error("the test is not over")]
    NotOver,
    #[error("the test has no outings")]
    NoTest,
    #[error("a chance cannot be counted")]
    NoChance,
    #[error("the rows cannot be written down")]
    Unwritable,
    #[error(transparent)]
    Training(#[from] RainTrainingError),
}

pub fn rows_digest(rows: &[RainRow]) -> Result<Sha256Digest, RainTrialError> {
    let text = serde_json::to_vec(rows).map_err(|_| RainTrialError::Unwritable)?;
    Ok(Sha256Digest::of(&text))
}

impl RainTrial {
    /// Trains on the first rows and compares on the others. `now` becomes the time from
    /// which the calibration may be used.
    pub fn run(
        &self,
        train: &[RainRow],
        test: &[RainRow],
        now: UtcInstant,
    ) -> Result<RainTrialResult, RainTrialError> {
        let found = self.check(train)?;
        let end = self.known_at(self.test[1]).ok_or(RainTrialError::Periods)?;
        if now < end {
            return Err(RainTrialError::NotOver);
        }
        self.check_rows(test, self.test)?;
        if test.is_empty() {
            return Err(RainTrialError::NoTest);
        }

        let usual = found.marked as f64 / found.days as f64;
        let [_, last] = self.train;
        Ok(RainTrialResult {
            entry: Entry {
                key: self.key.clone(),
                bias: found.fit.bias,
                slope: found.fit.slope,
                trained_to: self.known_at(last).ok_or(RainTrialError::Periods)?,
                ready_at: now,
            },
            days: found.days,
            marked: found.marked,
            steps: found.steps,
            test_sha256: rows_digest(test)?,
            test_days: test.len(),
            absent: [absent(self.train, train), absent(self.test, test)],
            test_marked: test.iter().filter(|row| row.is_marked).count(),
            brier: brier(test, |row| found.fit.probability(row.water))?,
            control_brier: brier(test, |_| Some(usual))?,
        })
    }

    /// Everything that can be told before the test. A training that fails would fail again
    /// after it, when the time is lost.
    pub fn check(&self, train: &[RainRow]) -> Result<TrainedRain, RainTrialError> {
        if !is_fit_set_name(&self.id) {
            return Err(RainTrialError::Name);
        }
        if self.algorithm != ALGORITHM || self.control != CONTROL {
            return Err(RainTrialError::OtherRules);
        }
        self.check_periods()?;
        self.check_rows(train, self.train)?;
        if rows_digest(train)? != self.train_sha256 {
            return Err(RainTrialError::OtherRows);
        }
        let days: Vec<_> = train.iter().map(RainRow::day).collect();
        Ok(train_rain(&days)?)
    }

    /// When the mark of an outing is taken.
    fn known_at(&self, start: UtcSecond) -> Option<UtcInstant> {
        let hours = i64::from(self.key.hours) + i64::from(self.truth_delay_h);
        Some(start.checked_add(hours * HOUR_S).ok()?.into())
    }

    fn check_periods(&self) -> Result<(), RainTrialError> {
        let ([first, last], [from, to]) = (self.train, self.test);
        let gap = i64::from(GAP_H) * HOUR_S;
        let known = self.known_at(last).ok_or(RainTrialError::Periods)?;
        let free = known.shifted(gap).map_err(|_| RainTrialError::Periods)?;
        let hour = i64::from(self.key.start_utc_hour) * HOUR_S;
        let edges = [first, last, from, to];
        let is_start = |time: &UtcSecond| time.unix().rem_euclid(DAY_S) == hour;
        if first > last || from > to || UtcInstant::from(from) < free || !edges.iter().all(is_start)
        {
            return Err(RainTrialError::Periods);
        }
        // Later rows would not be those that are registered.
        if self.registered_at < known {
            return Err(RainTrialError::RegisteredEarly);
        }
        // The forecasts of the test are made before it, and so is its registration.
        let lead = (i64::from(self.key.days) + 1) * DAY_S;
        let begins = from
            .checked_add(-lead)
            .map_err(|_| RainTrialError::Periods)?;
        if self.registered_at > begins.into() {
            return Err(RainTrialError::RegisteredLate);
        }
        Ok(())
    }

    fn check_rows(&self, rows: &[RainRow], period: [UtcSecond; 2]) -> Result<(), RainTrialError> {
        if rows.windows(2).any(|pair| pair[0].start >= pair[1].start) {
            return Err(RainTrialError::Order);
        }
        let hour = i64::from(self.key.start_utc_hour);
        for row in rows {
            let start = row.start;
            if row.key != self.key || start.unix().rem_euclid(DAY_S) != hour * HOUR_S {
                return Err(RainTrialError::OtherOuting(start));
            }
            if start < period[0] || start > period[1] {
                return Err(RainTrialError::OutsidePeriod(start));
            }
            if row.forecast_ready_at >= start.into() {
                return Err(RainTrialError::LateForecast(start));
            }
            if self
                .known_at(start)
                .is_none_or(|known| row.mark_ready_at > known)
            {
                return Err(RainTrialError::LateMark(start));
            }
        }
        Ok(())
    }
}

impl RainRow {
    fn day(&self) -> RainDay {
        RainDay {
            water: self.water,
            is_marked: self.is_marked,
        }
    }
}

fn absent([first, last]: [UtcSecond; 2], rows: &[RainRow]) -> i64 {
    (last.unix() - first.unix()) / DAY_S + 1 - rows.len() as i64
}

fn brier(
    rows: &[RainRow],
    chance: impl Fn(&RainRow) -> Option<f64>,
) -> Result<f64, RainTrialError> {
    let squares = rows.iter().map(|row| {
        let share = chance(row).ok_or(RainTrialError::NoChance)?;
        Ok((share - f64::from(u8::from(row.is_marked))).powi(2))
    });
    let squares = squares.collect::<Result<Vec<f64>, RainTrialError>>()?;
    Ok(squares.iter().sum::<f64>() / rows.len() as f64)
}
