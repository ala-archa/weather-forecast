//! How well a level of a model follows from the two levels around it.
//!
//! The height of the hidden level is known, only its values are not. This tells of the
//! model itself and nothing of how true its wind is above a real ridge.

use std::collections::BTreeMap;

use thiserror::Error;

use super::column::{Level, MAX_GAP_M, Surface, between};

/// Levels that are hidden one at a time, with those below and above them, in hPa.
pub const WITHHELD: [(u16, [u16; 2]); 2] = [(650, [700, 600]), (550, [600, 500])];

/// Why a level is not restored. Farther levels do not take the place of the nearest two.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Error)]
pub enum NotRestored {
    #[error("the ground of the model or its pressure is not known")]
    NoGround,
    #[error("height does not grow as pressure falls")]
    Disordered,
    #[error("one of the three levels is absent or under the ground")]
    NoLevel,
    #[error("the levels around are too far from each other")]
    TooFar,
    #[error("one of the three levels does not have the value")]
    NoValue,
}

/// Restored values minus those of the model.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Restored {
    /// How close the hidden level is to the upper one, from 0 to 1.
    pub share: f64,
    /// In °C.
    pub temperature: Result<f64, NotRestored>,
    pub wind: Result<WindError, NotRestored>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindError {
    /// Of the speed, in m/s.
    pub speed: f64,
    /// Length of the difference of the vectors, in m/s.
    pub vector: f64,
}

/// Restores a hidden level, all pressures are in hPa. Levels go from the bottom up, a
/// wrong order anywhere above the ground refuses the whole profile.
pub fn restore(
    surface: &Surface,
    levels: &[Level],
    (hidden, [lower, upper]): (u16, [u16; 2]),
) -> Result<Restored, NotRestored> {
    let bottom = surface.pressure.filter(|_| surface.height.is_finite());
    let bottom = bottom.ok_or(NotRestored::NoGround)?;
    let usable: Vec<&Level> = levels
        .iter()
        .filter(|one| one.height > surface.height && one.pressure < bottom)
        .collect();
    let is_ordered = usable
        .iter()
        .zip(usable.iter().skip(1))
        .all(|(low, high)| low.height < high.height && low.pressure > high.pressure);
    if !is_ordered {
        return Err(NotRestored::Disordered);
    }
    let find = |hpa: u16| {
        let mut found = usable
            .iter()
            .filter(|one| one.pressure.hpa() == f64::from(hpa));
        found.next().copied().ok_or(NotRestored::NoLevel)
    };
    let (below, known, above) = (find(lower)?, find(hidden)?, find(upper)?);
    let gap = above.height - below.height;
    let share = (known.height - below.height) / gap;
    // The order has put the hidden level between the other two.
    if gap > MAX_GAP_M {
        return Err(NotRestored::TooFar);
    }

    let temperature = match [below, known, above].map(|one| one.temperature) {
        [Some(below), Some(known), Some(above)] => Ok(between(below, above, share) - known),
        _ => Err(NotRestored::NoValue),
    };
    let wind = match [below, known, above].map(|one| one.wind) {
        [Some(below), Some(known), Some(above)] => {
            let u = between(below.u(), above.u(), share);
            let v = between(below.v(), above.v(), share);
            Ok(WindError {
                speed: u.hypot(v) - known.u().hypot(known.v()),
                vector: (u - known.u()).hypot(v - known.v()),
            })
        }
        _ => Err(NotRestored::NoValue),
    };
    Ok(Restored {
        share,
        temperature: temperature.and_then(finite),
        wind,
    })
}

fn finite(value: f64) -> Result<f64, NotRestored> {
    Some(value)
        .filter(|value| value.is_finite())
        .ok_or(NotRestored::NoValue)
}

/// Sizes of the errors of one kind, without their signs.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ErrorSizes {
    pub count: usize,
    sum: f64,
    pub largest: f64,
}

impl ErrorSizes {
    fn add(&mut self, error: f64) {
        self.count += 1;
        self.sum += error.abs();
        self.largest = self.largest.max(error.abs());
    }

    /// Nothing without a single error: that is not an exact answer.
    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }
}

/// ErrorSizes of one hidden level over many moments.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Restorations {
    pub temperature: ErrorSizes,
    pub speed: ErrorSizes,
    pub vector: ErrorSizes,
    /// Moments without the temperature and without the wind, by the reason.
    pub no_temperature: BTreeMap<NotRestored, usize>,
    pub no_wind: BTreeMap<NotRestored, usize>,
}

impl Restorations {
    pub fn add(&mut self, restored: Result<Restored, NotRestored>) {
        match restored.and_then(|one| one.temperature) {
            Ok(error) => self.temperature.add(error),
            Err(reason) => *self.no_temperature.entry(reason).or_default() += 1,
        }
        match restored.and_then(|one| one.wind) {
            Ok(error) => {
                self.speed.add(error.speed);
                self.vector.add(error.vector);
            }
            Err(reason) => *self.no_wind.entry(reason).or_default() += 1,
        }
    }
}
