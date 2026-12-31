//! Precipitation in the cold at the lower station, as the members of the ensemble have it.

use super::chances::Votes;
use super::drift::Drift;
use super::window::Outing;

/// Water over three hours that counts, in millimetres.
const WATER_MM: f64 = 0.2;
/// In °C.
const FREEZING_C: f64 = 0.0;

/// Whether a member has cold at the end of a block and water during it.
type Block = (bool, bool);

/// The same limit for the forecast and for what was measured.
pub(crate) fn is_freezing(temperature: f64) -> bool {
    temperature <= FREEZING_C
}

/// Votes for water and for cold at the end of the same three hours.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColdRain {
    /// In at least one block.
    pub together: Votes,
    /// During the window, maybe in different blocks.
    pub in_the_window: Votes,
    /// In each block. They are not to be added up.
    pub blocks: Vec<Votes>,
}

impl ColdRain {
    /// `lift` in °C stands for the drift where the history is short. It is never added to
    /// one. Nothing without the temperature or the water, or with drifts of another window.
    pub fn of(outing: &Outing, drifts: &[Drift], lift: f64) -> Option<Self> {
        let (temperature, water) = (
            outing.temperature.as_ref().ok()?,
            outing.water.as_ref().ok()?,
        );
        let moments = outing.window.moments();
        if !drifts.iter().map(|one| one.time).eq(moments) {
            return None;
        }
        let shifts: Vec<f64> = drifts
            .iter()
            .map(|one| one.median.unwrap_or(lift))
            .collect();
        // The temperature at the start of a block does not matter.
        let members: Vec<Vec<Block>> = temperature
            .iter()
            .zip(water)
            .map(|(edges, water)| {
                let ends = edges.iter().zip(&shifts).skip(1);
                let is_cold = ends.map(|(value, shift)| is_freezing(value + shift));
                let is_wet = water.iter().map(|&amount| amount >= WATER_MM);
                is_cold.zip(is_wet).collect()
            })
            .collect();
        let votes = |has: &dyn Fn(&[Block]) -> bool| {
            let count = members.iter().filter(|blocks| has(blocks)).count();
            u8::try_from(count).ok().map(Votes::new)
        };
        let blocks = 0..outing.window.blocks().len();
        Some(Self {
            together: votes(&|blocks| blocks.contains(&(true, true)))?,
            in_the_window: votes(&|blocks| {
                blocks.iter().any(|one| one.0) && blocks.iter().any(|one| one.1)
            })?,
            blocks: blocks
                .map(|number| votes(&|blocks| blocks.get(number) == Some(&(true, true))))
                .collect::<Option<_>>()?,
        })
    }
}
