//! Three simple guesses of the snow that a satellite will see: the usual one of the month,
//! the last one that was seen, and the middle between them.
//!
//! Only a trial. Nothing here goes into a forecast, and what the satellite did not see is
//! never taken for bare ground. The rules were fixed in `reports/W31-protocol.md` before
//! the first result.

use std::collections::BTreeSet;

use thiserror::Error;

use super::ground::{Areas, Ground};
use crate::domain::{TimeError, UtcHour, UtcInstant, last_versions};

/// Days from the guess to the picture, each of them is a trial of its own.
pub const DAYS: [u32; 3] = [1, 2, 3];
/// The picture is expected at this hour of UTC.
const TARGET_H: i64 = 6;
/// The guess is made so long before the same time of its day.
const EARLIER_S: i64 = 1800;
/// A picture stands for the time when it ends so near to it.
const NEAR_NS: i128 = 15 * 60 * 1_000_000_000;
/// What was seen is not older when the guess is made.
const OLDEST_NS: i128 = 240 * 3600 * 1_000_000_000;
/// Share of the map with visible land that a trial needs.
const LEAST_COVERAGE: f64 = 0.25;
const DAY_H: i64 = 24;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SurfaceError {
    #[error("real and simulated times of the arrival must not be mixed")]
    Mixed,
    #[error("the past is frozen at {0}, after the first guess")]
    LateFreeze(UtcInstant),
    #[error(transparent)]
    Time(#[from] TimeError),
}

/// Since when a picture could be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Available {
    /// Out of the journal of the server.
    Ready(UtcInstant),
    /// Out of the catalog of the provider. It does not tell when the server had it.
    Simulated(UtcInstant),
}

impl Available {
    fn at(self) -> UtcInstant {
        match self {
            Self::Ready(at) | Self::Simulated(at) => at,
        }
    }
}

/// One version of a picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sight {
    /// The same for all versions of the picture.
    pub picture: String,
    pub id: String,
    /// When the satellite had finished it.
    pub taken_at: UtcInstant,
    pub made_at: UtcInstant,
    pub available: Available,
    /// Absent when this version must not be used.
    pub cells: Option<Vec<Areas>>,
}

/// All versions of the pictures of one trial.
#[derive(Debug, Clone, Default)]
pub struct Sights(Vec<Sight>);

impl Sights {
    pub fn new(mut all: Vec<Sight>) -> Result<Self, SurfaceError> {
        let is_real = |one: &Sight| matches!(one.available, Available::Ready(_));
        if all.iter().any(is_real) && !all.iter().all(is_real) {
            return Err(SurfaceError::Mixed);
        }
        all.sort_by(|one, other| {
            let key = |one: &Sight| (one.available.at(), one.made_at);
            key(one)
                .cmp(&key(other))
                .then_with(|| one.id.cmp(&other.id))
        });
        Ok(Self(all))
    }

    /// Pictures that were finished and here at a moment, each in its last version, by
    /// their names. That one counts even when it must not be used.
    pub fn known(&self, at: UtcInstant) -> Vec<&Sight> {
        let here = self.0.iter();
        let here = here.filter(|one| one.available.at() <= at && one.taken_at <= at);
        let mut last = last_versions(here, |one| (one.picture.as_str(), one.made_at));
        last.sort_by(|one, other| one.id.cmp(&other.id));
        last
    }
}

/// The picture nearest to a time, of two equally near ones the earlier. It is chosen before
/// anybody looks at its clouds.
pub fn nearest<'a>(known: &[&'a Sight], time: UtcHour) -> Option<&'a Sight> {
    let time = UtcInstant::from(time.start());
    let distance = |one: &Sight| one.taken_at.nanos_since(time).abs();
    let near = known.iter().filter(|one| distance(one) <= NEAR_NS);
    let nearest = near.min_by(|one, other| {
        let key = |one: &Sight| (distance(one), one.taken_at);
        key(one)
            .cmp(&key(other))
            .then_with(|| one.id.cmp(&other.id))
    });
    nearest.copied()
}

/// Share of snow or ice in the land that each cell shows now, however little it is. Not
/// older than 240 hours, clouds do not make it younger.
pub fn last_seen(known: &[&Sight], at: UtcInstant) -> Vec<Option<f64>> {
    let mut ground = Ground::default();
    for one in known {
        let age = at.nanos_since(one.taken_at);
        if (0..=OLDEST_NS).contains(&age)
            && let Some(cells) = &one.cells
        {
            ground.add(one.taken_at, cells.clone());
        }
    }
    let share =
        |seen: &Option<super::ground::Seen<Areas>>| seen.as_ref()?.areas.snow_ice_fraction();
    ground.usable().iter().map(share).collect()
}

/// Snow and land of the same month in the past, cell by cell.
#[derive(Debug, Clone, Default)]
pub struct Season {
    /// Square metres of snow or ice and of land, by the month from 0 to 11.
    months: [Vec<(u64, u64)>; 12],
    dates: [usize; 12],
}

impl Season {
    /// Everything that was here by the end of the past, one picture for a date.
    pub fn of(sights: &Sights, frozen: UtcInstant) -> Result<Self, SurfaceError> {
        let known = sights.known(frozen);
        let mut season = Self::default();
        let days: BTreeSet<UtcHour> = known
            .iter()
            .map(|one| target(one.taken_at))
            .collect::<Result<_, _>>()?;
        for day in days {
            if let Some(cells) = nearest(&known, day).and_then(|one| one.cells.as_ref()) {
                season.add(day, cells);
            }
        }
        Ok(season)
    }

    fn add(&mut self, day: UtcHour, cells: &[Areas]) {
        let month = month(day);
        if let (Some(sums), Some(dates)) = (self.months.get_mut(month), self.dates.get_mut(month)) {
            *dates += 1;
            sums.resize(sums.len().max(cells.len()), (0, 0));
            for ((snow, land), one) in sums.iter_mut().zip(cells) {
                *snow += u64::from(one.snow_or_ice());
                *land += u64::from(one.land());
            }
        }
    }

    /// Absent where the land was never seen in such a month.
    pub fn share(&self, day: UtcHour, cell: usize) -> Option<f64> {
        let (snow, land) = *self.months.get(month(day))?.get(cell)?;
        (land > 0).then(|| snow as f64 / land as f64)
    }

    /// Dates that the month of a day has.
    pub fn dates(&self, day: UtcHour) -> usize {
        self.dates.get(month(day)).copied().unwrap_or(0)
    }
}

/// From 0 for January.
fn month(day: UtcHour) -> usize {
    let text = day.start().to_string();
    let number = text.get(5..7).and_then(|month| month.parse::<usize>().ok());
    number.unwrap_or(1) - 1
}

/// The time of the day when a picture is expected.
fn target(at: UtcInstant) -> Result<UtcHour, TimeError> {
    let hour = UtcHour::floor(at.second());
    let of_day = hour.start().unix().div_euclid(3600).rem_euclid(DAY_H);
    hour.checked_add(TARGET_H - of_day)
}

/// The usual share, the last one and the middle. Without anything seen lately the usual
/// one stands in for the others.
pub fn guesses(usual: f64, last: Option<f64>) -> [f64; 3] {
    let last = last.unwrap_or(usual);
    [usual, last, (usual + last) / 2.0]
}

/// How well the three guesses have done on one picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trial {
    pub days: u32,
    /// Square metres of land where the picture and the usual share are both known.
    pub common_m2: u32,
    /// Share of it where nothing was seen lately.
    pub replaced: f64,
    /// Mean squares of the errors: of the usual share, of the last one and of the middle.
    pub errors: [f64; 3],
}

/// Weights every cell by the land that the picture shows in it. Nothing without any.
pub fn judge(
    days: u32,
    usual: impl Fn(usize) -> Option<f64>,
    last: &[Option<f64>],
    seen: &[Areas],
) -> Option<Trial> {
    let (mut common_m2, mut replaced, mut sums) = (0, 0, [0.0; 3]);
    for (cell, areas) in seen.iter().enumerate() {
        let Some((truth, usual)) = areas.snow_ice_fraction().zip(usual(cell)) else {
            continue;
        };
        let last = last.get(cell).copied().flatten();
        common_m2 += areas.land();
        if last.is_none() {
            replaced += areas.land();
        }
        for (sum, guess) in sums.iter_mut().zip(guesses(usual, last)) {
            *sum += f64::from(areas.land()) * (guess - truth).powi(2);
        }
    }
    let whole = f64::from(common_m2);
    (common_m2 > 0).then(|| Trial {
        days,
        common_m2,
        replaced: f64::from(replaced) / whole,
        errors: sums.map(|sum| sum / whole),
    })
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Nothing was taken near the time. No other picture stands in for it.
    NoPicture,
    /// The last version of the picture must not be used.
    Unusable,
    /// Clouds, shadow or the edge of the picture hide more than three quarters.
    Hidden,
    /// Nothing of what is seen has a usual share.
    NoSeason,
    Judged([Trial; 3]),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Day {
    pub target: UtcHour,
    /// Name of the version that is the control.
    pub id: Option<String>,
    /// Share of the map with visible land.
    pub coverage: f64,
    pub outcome: Outcome,
}

/// When the guess for a day is made.
pub fn guessed_at(target: UtcHour, days: u32) -> Result<UtcInstant, TimeError> {
    let day = target.checked_add(-DAY_H * i64::from(days))?;
    Ok(day.start().checked_add(-EARLIER_S)?.into())
}

/// Tries the guesses on every day from the first one to the last one. The controls are the
/// pictures as they are known at `as_of`, everything else is only what was here in time.
pub fn compare(
    sights: &Sights,
    frozen: UtcInstant,
    (first, last): (UtcInstant, UtcInstant),
    as_of: UtcInstant,
) -> Result<Vec<Day>, SurfaceError> {
    let (first, last) = (target(first)?, target(last)?);
    for days in DAYS {
        if guessed_at(first, days)? < frozen {
            return Err(SurfaceError::LateFreeze(frozen));
        }
    }
    let season = Season::of(sights, frozen)?;
    let controls = sights.known(as_of);
    let mut found = Vec::new();
    let mut day = first;
    while day <= last {
        found.push(control(sights, &season, nearest(&controls, day), day)?);
        day = day.checked_add(DAY_H)?;
    }
    Ok(found)
}

fn control(
    sights: &Sights,
    season: &Season,
    picture: Option<&Sight>,
    target: UtcHour,
) -> Result<Day, SurfaceError> {
    let cells = picture.and_then(|one| one.cells.as_deref());
    let coverage = cells.map_or(0.0, |cells| cells.iter().sum::<Areas>().coverage());
    let outcome = match (picture, cells) {
        (None, _) => Outcome::NoPicture,
        (Some(_), None) => Outcome::Unusable,
        (Some(_), Some(_)) if coverage < LEAST_COVERAGE => Outcome::Hidden,
        (Some(_), Some(cells)) => {
            let mut trials = Vec::new();
            for days in DAYS {
                let at = guessed_at(target, days)?;
                let last = last_seen(&sights.known(at), at);
                trials.extend(judge(days, |cell| season.share(target, cell), &last, cells));
            }
            <[Trial; 3]>::try_from(trials).map_or(Outcome::NoSeason, Outcome::Judged)
        }
    };
    Ok(Day {
        target,
        id: picture.map(|one| one.id.clone()),
        coverage,
        outcome,
    })
}
