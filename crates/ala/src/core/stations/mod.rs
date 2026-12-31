//! Trials with the errors of the forecasts at other stations: whether they help the hut
//! or a place without a sensor. Nothing here goes into the forecasts.
//!
//! The rules were fixed in `reports/57-protocol.md` before the first result.

mod blocks;
mod carried;
mod control;
mod neighbours;
mod outage;
mod regional;
mod relation;
mod ridge;
mod site;
mod trial;

pub use self::blocks::{Drawing, interval, interval_by, interval_of_spells};
pub use self::carried::{Carried, PARTS, carried, conclude};
pub use self::control::{Control, Simple, Tried};
pub use self::neighbours::{Factors, Own, Question, Ways, learn, own, ways};
pub use self::outage::{OUTAGES_H, Outages};
pub use self::regional::{Place, Regional, Withheld, regional};
pub use self::relation::{Hourly, Relation, daily_change, relation, without_cycle};
pub use self::ridge::{FACTS, FitError, Incompatible, Line, Row, Trained, Wanted, facts, fit};
pub use self::site::{Fresh, Kind, Measured, Site, Told, Version};
pub use self::trial::{Decision, Duel, Judged, judge};

use std::collections::BTreeSet;

use crate::domain::UtcHour;

/// Hours from the cutoff to the hour that is told, each of them is a trial of its own.
pub const LEADS: [u32; 5] = [1, 3, 6, 12, 24];
/// Hours from the end of the training to the first cutoff that is judged: 72 h between
/// the targets and a reserve for late measurements.
const GAP_H: i64 = 96;
/// Cutoffs and dates that a coefficient needs.
const LEAST_CUTOFFS: usize = 240;
const LEAST_DATES: usize = 10;

/// Which cutoffs teach and which are judged. Coefficients are found once.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split {
    /// Everything that teaches was known then.
    pub until: UtcHour,
    /// The first cutoff that is judged.
    pub from: UtcHour,
}

impl Split {
    /// Nothing at the end of the calendar.
    pub fn at(until: UtcHour) -> Option<Self> {
        let from = until.checked_add(GAP_H).ok()?;
        Some(Self { until, from })
    }
}

/// Whether so many cutoffs are enough for a coefficient.
fn is_enough(cutoffs: &BTreeSet<UtcHour>) -> bool {
    let dates: BTreeSet<i64> = cutoffs.iter().map(|hour| day(*hour)).collect();
    cutoffs.len() >= LEAST_CUTOFFS && dates.len() >= LEAST_DATES
}

fn day(hour: UtcHour) -> i64 {
    hour.start().unix().div_euclid(86_400)
}
