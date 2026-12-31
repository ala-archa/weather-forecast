//! Earlier forecasts for the outings next to what was measured then, as they could have
//! been put together at a cutoff.

use std::collections::HashSet;

use super::isoc::{ADYGENE, ISOC};
use super::label::HUT;
use super::outing::{Kept, OutingInputs, OutingQuantity};
use super::truth::Truth;
use crate::core::{MEMBERS, PastError};
use crate::domain::{FieldKey, SurfaceNode, Timing, UtcHour, UtcInstant, UtcSecond};
use crate::store::{Available, is_in_time};

/// Of the hut in metres above sea level, as the experiment has it.
const HUT_M: f64 = 3370.0;
/// °C per metre of the way down.
const GRADIENT: f64 = 0.0065;
/// A measurement of an hour may still come so many seconds after it.
const HOUR_IS_OPEN_S: i64 = 900;

/// Places with a thermometer. Each has its own history.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DriftPlace {
    Adygene,
    Hut,
}

impl DriftPlace {
    /// Of the control point.
    pub fn id(self) -> String {
        match self {
            Self::Adygene => format!("{ISOC}/{}", ADYGENE.name),
            Self::Hut => HUT.to_owned(),
        }
    }

    /// What the temperature of the node gets on the way to the place, before any drift.
    /// The node stands for Adygene as it is. Nothing for the hut without the height of
    /// the model.
    pub fn lift(self, node: &SurfaceNode) -> Option<f64> {
        match self {
            Self::Adygene => Some(0.0),
            Self::Hut => Some(GRADIENT * (node.surface_m? - HUT_M)),
        }
    }
}

/// Errors of the earlier sets for the forecasts that are made of `now`.
///
/// `truths` and `known` are what was known at the same cutoff. A measurement or a field
/// that has been withdrawn since takes its pair away, an earlier version does not return.
pub fn past_errors(
    now: &OutingInputs,
    place: DriftPlace,
    past: &[Kept],
    truths: &[Truth],
    known: &[Available],
) -> Vec<PastError> {
    let cutoff: UtcInstant = now.cutoff.start().into();
    let id = place.id();
    let truths: Vec<_> = truths.iter().filter(|one| one.point == id).collect();
    let rejected: HashSet<&FieldKey> = known
        .iter()
        .filter(|one| one.record.rejection.is_some())
        .map(|one| &one.record.key)
        .collect();
    let mut errors = Vec::new();
    for kept in past.iter().filter(|one| is_alike(now, one)) {
        let Some(lift) = place.lift(&kept.inputs.surface) else {
            continue;
        };
        for support in &kept.inputs.supports {
            let (OutingQuantity::Temperature, Timing::Instant(time)) =
                (support.quantity, support.target)
            else {
                continue;
            };
            let closed_at = UtcInstant::from(time).shifted(HOUR_IS_OPEN_S);
            let is_closed = closed_at.is_ok_and(|closed_at| closed_at <= cutoff);
            if !is_closed || !is_in_time(kept.inputs.cutoff, kept.frozen_at, time) {
                continue;
            }
            let rows: Vec<_> = kept.inputs.rows_of(support).collect();
            let is_rejected = rows.iter().any(|row| rejected.contains(&row.key.field));
            let values: Vec<f64> = rows
                .iter()
                .filter_map(|row| Some(row.found.as_ref().ok()?.value))
                .collect();
            if is_rejected || values.len() != usize::from(MEMBERS) {
                continue;
            }
            if let Some(measured) = measured(&truths, time, (kept.frozen_at, cutoff)) {
                let mean = values.iter().sum::<f64>() / f64::from(MEMBERS);
                errors.push(PastError {
                    days: support.days,
                    time,
                    error: measured - (mean + lift),
                });
            }
        }
    }
    errors
}

/// Whether the set was made in the same way on an earlier day.
fn is_alike(now: &OutingInputs, kept: &Kept) -> bool {
    let age = |cutoff: UtcHour, run: UtcSecond| cutoff.start().unix() - run.unix();
    let (one, other) = (&now.id, &kept.inputs.id);
    (one.geometry, one.node) == (other.geometry, other.node)
        && age(now.cutoff, one.run) == age(kept.inputs.cutoff, other.run)
        && kept.inputs.cutoff < now.cutoff
}

/// The only temperature of the hour, if it was made after the forecast and was ready.
fn measured(
    truths: &[&Truth],
    time: UtcSecond,
    (frozen_at, cutoff): (UtcInstant, UtcInstant),
) -> Option<f64> {
    let mut found = truths.iter().filter(|one| one.until == time.into());
    let first = found.next().filter(|_| found.next().is_none())?;
    let is_ready = first.ready_at.is_some_and(|ready_at| ready_at <= cutoff);
    let is_later = first.observed_at.is_some_and(|time| time > frozen_at);
    first.value.ok().filter(|_| is_ready && is_later)
}
