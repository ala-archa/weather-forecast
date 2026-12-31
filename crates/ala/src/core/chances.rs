//! How many members of the ensemble meet wind, cold and water during an outing.

use super::window::{MEMBERS, Outing};

/// Gust that counts as wind, in metres per second.
const WIND_MS: f64 = 15.0;
/// Temperature that counts as cold, in °C.
const COLD_C: f64 = -10.0;
/// Water over the whole window that counts as wet weather, in millimetres.
const WET_MM: f64 = 1.0;

/// Number of the members with an event, out of all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Votes(u8);

impl Votes {
    pub(super) fn new(count: u8) -> Self {
        Self(count)
    }

    pub fn count(self) -> u8 {
        self.0
    }

    /// From 0 to 1.
    pub fn share(self) -> f64 {
        f64::from(self.0) / f64::from(MEMBERS)
    }
}

/// Votes for the events of one window. Every event is decided inside of a member first:
/// the shares alone do not tell whether the wind and the cold come together.
///
/// An event is `None` when a quantity that it needs is not there. That does not mean that
/// nothing happens. The water is that of the model, without any calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chances {
    pub wind: Option<Votes>,
    pub cold: Option<Votes>,
    pub wet: Option<Votes>,
    pub wind_or_cold: Option<Votes>,
    /// During the window, maybe at different hours.
    pub wind_and_cold: Option<Votes>,
    /// In the same three hours, the cold at either edge of them.
    pub wind_and_cold_in_a_block: Option<Votes>,
    pub wind_and_wet: Option<Votes>,
    pub cold_and_wet: Option<Votes>,
    /// Of wind, cold and water at least one.
    pub any: Option<Votes>,
    /// At least two of them.
    pub two: Option<Votes>,
    pub three: Option<Votes>,
}

impl Chances {
    /// A part of the day has a window of its own: its events are not those of the day.
    pub fn of(outing: &Outing) -> Self {
        let gust = outing.gust.as_deref().ok();
        let temperature = outing.temperature.as_deref().ok();
        let (wind, cold, wet) = (
            wind_members(outing),
            cold_members(outing),
            wet_members(outing),
        );
        let in_a_block = gust.zip(temperature).map(|(gust, temperature)| {
            let members = gust.iter().zip(temperature);
            members.map(|(gust, edges)| meet(gust, edges)).collect()
        });

        let at_least = |least: usize, factors: &[&Option<Vec<bool>>]| -> Option<Votes> {
            let factors: Option<Vec<&Vec<bool>>> = factors.iter().map(|one| one.as_ref()).collect();
            let factors = factors?;
            let votes = (0..usize::from(MEMBERS)).filter(|&member| {
                let met = factors.iter().filter(|one| one.get(member) == Some(&true));
                met.count() >= least
            });
            u8::try_from(votes.count()).ok().map(Votes)
        };
        Self {
            wind: at_least(1, &[&wind]),
            cold: at_least(1, &[&cold]),
            wet: at_least(1, &[&wet]),
            wind_or_cold: at_least(1, &[&wind, &cold]),
            wind_and_cold: at_least(2, &[&wind, &cold]),
            wind_and_cold_in_a_block: at_least(1, &[&in_a_block]),
            wind_and_wet: at_least(2, &[&wind, &wet]),
            cold_and_wet: at_least(2, &[&cold, &wet]),
            any: at_least(1, &[&wind, &cold, &wet]),
            two: at_least(2, &[&wind, &cold, &wet]),
            three: at_least(3, &[&wind, &cold, &wet]),
        }
    }
}

pub(super) fn wind_members(outing: &Outing) -> Option<Vec<bool>> {
    let gust = outing.gust.as_deref().ok();
    events(gust, |blocks| blocks.iter().any(|&one| is_wind(one)))
}

pub(super) fn cold_members(outing: &Outing) -> Option<Vec<bool>> {
    let temperature = outing.temperature.as_deref().ok();
    events(temperature, |edges| edges.iter().any(|&one| is_cold(one)))
}

pub(super) fn wet_members(outing: &Outing) -> Option<Vec<bool>> {
    let water = outing.water.as_deref().ok();
    events(water, |blocks| blocks.iter().sum::<f64>() >= WET_MM)
}

/// Whether each member has the event. Nothing without the quantity.
fn events(members: Option<&[Vec<f64>]>, has: impl Fn(&[f64]) -> bool) -> Option<Vec<bool>> {
    Some(members?.iter().map(|values| has(values)).collect())
}

/// Strong wind in a block that is cold at its start or at its end.
fn meet(gust: &[f64], edges: &[f64]) -> bool {
    let mut blocks = gust.iter().zip(edges.windows(2));
    blocks.any(|(&gust, edges)| is_wind(gust) && edges.iter().any(|&one| is_cold(one)))
}

/// The same limit for the forecast and for what was measured.
pub(crate) fn is_wind(gust: f64) -> bool {
    gust >= WIND_MS
}

/// The same limit for the forecast and for what was measured.
pub(crate) fn is_cold(temperature: f64) -> bool {
    temperature <= COLD_C
}
