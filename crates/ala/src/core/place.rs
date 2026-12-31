//! What is known of a place besides its height: the light on the slope, old glaciers and
//! the snow that was seen. Only for research, the forecast does not use it.
//!
//! The outline of a glacier, the ground seen by a satellite and the phase of forecast
//! precipitation are three different things and never stand in for one another.

use std::ops::RangeInclusive;

use super::ground::Seen;
use crate::domain::WindVector;
use crate::geo::{Cell, ProjectionError, Sun, Terrain, View};

/// Distances upwind where the ice counts, in metres.
const UPWIND_M: RangeInclusive<u32> = 300..=2000;
/// How far down the slope the drop is measured, in metres.
const DOWN_M: u32 = 300;

/// A slope with its direction.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Slope {
    /// It has no direction, and north is not put in its place.
    Flat,
    Tilted {
        slope_deg: f64,
        aspect_deg: f64,
    },
}

/// Share of the direct sunlight that falls on the slope, without clouds: 1 when the sun is
/// right above it, 0 in the shade. Absent when unknown ground could be in the way.
pub fn light(slope: Slope, view: &View, sun: Sun) -> Option<f64> {
    if sun.elevation_deg <= 0.0 {
        return Some(0.0);
    }
    let horizon = view.horizon(sun.bearing_deg)?;
    if sun.elevation_deg <= f64::from(horizon.angle_deg) {
        return Some(0.0);
    }
    if !horizon.is_complete {
        return None;
    }
    let (up, level) = sun.elevation_deg.to_radians().sin_cos();
    let share = match slope {
        Slope::Flat => up,
        Slope::Tilted {
            slope_deg,
            aspect_deg,
        } => {
            let (tilt, flat) = slope_deg.to_radians().sin_cos();
            let turn = (sun.bearing_deg - aspect_deg).to_radians();
            up * flat + level * tilt * turn.cos()
        }
    };
    Some(share.clamp(0.0, 1.0))
}

/// Ice of the inventory in a cell. It is as old as its picture and does not change.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Outline<'a> {
    pub percent: u8,
    /// Day of the picture, absent without ice.
    pub day: Option<&'a str>,
}

/// All that one cell gives to the variants. What is not known is absent.
#[derive(Debug, Clone, PartialEq)]
pub struct PlaceFacts<'a> {
    pub height_m: Option<f64>,
    pub light: Option<f64>,
    /// Share of the sky.
    pub cloud: Option<f64>,
    /// Wind above the ground, to the east and to the north.
    pub wind: Option<WindVector>,
    /// Never a sign of the ice of today.
    pub outline: Outline<'a>,
    /// Historical percent of ice on the way that the wind has come.
    pub upwind_ice: Option<f64>,
    /// Change of the height down the slope, in metres.
    pub drop_m: Option<f64>,
    /// Share of snow or ice in the land that was seen, with its time. The satellite does
    /// not tell one from the other, so nothing here says that the ice is open.
    pub seen: Option<Seen<f64>>,
}

/// Percent of ice upwind of a cell. `percents` have the places of the heights of the
/// terrain. Absent in calm, without wind and beyond the known surroundings.
pub fn upwind_ice(
    terrain: &Terrain,
    percents: &[u8],
    cell: Cell,
    wind: WindVector,
) -> Result<Option<f64>, ProjectionError> {
    // The bearing that the wind blows from.
    let Some(from) = wind.direction() else {
        return Ok(None);
    };
    let way = terrain.way(cell, from.degrees(), UPWIND_M)?;
    Ok(way.and_then(|way| {
        let sum: Option<u32> = way
            .iter()
            .map(|place| percents.get(*place).copied().map(u32::from))
            .sum();
        Some(f64::from(sum?) / way.len() as f64)
    }))
}

/// How much lower the ground is down the slope. Absent on a flat place.
pub fn drop_m(terrain: &Terrain, cell: Cell, slope: Slope) -> Result<Option<f64>, ProjectionError> {
    let Slope::Tilted { aspect_deg, .. } = slope else {
        return Ok(None);
    };
    let way = terrain.way(cell, aspect_deg, DOWN_M..=DOWN_M)?;
    let below = way.and_then(|way| *terrain.heights().values().get(*way.first()?)?);
    let own = terrain.heights().at(cell);
    Ok(below
        .zip(own)
        .map(|(below, own)| f64::from(below) - f64::from(own)))
}

/// Sets of facts to compare, each has all of the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    Height,
    /// With the light on the slope.
    Aspect,
    /// With the glaciers and the snow.
    Ice,
}

impl Variant {
    pub const ALL: [Self; 3] = [Self::Height, Self::Aspect, Self::Ice];

    /// Numbers of the variant. Absent when any of them is not known: neither a cloud nor an
    /// old picture is taken for a zero.
    pub fn numbers(self, facts: &PlaceFacts<'_>) -> Option<Vec<f64>> {
        let mut all = vec![facts.height_m];
        if self != Self::Height {
            all.extend([facts.light, facts.cloud]);
        }
        if self == Self::Ice {
            all.extend([
                Some(f64::from(facts.outline.percent)),
                facts.seen.as_ref().map(|seen| seen.areas),
                facts.upwind_ice,
                facts.wind.map(|wind| wind.speed().ms()),
                facts.drop_m,
            ]);
        }
        all.into_iter().collect()
    }
}

/// Independent stations with measurements of one value in one season.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Control {
    pub on_ice: usize,
    pub off_ice: usize,
}

impl Control {
    /// Without stations on both sides the effect of the ice cannot be told from any other,
    /// so the correction stays off whatever a fit says.
    pub fn is_enough(self) -> bool {
        self.on_ice > 0 && self.off_ice > 0
    }
}
