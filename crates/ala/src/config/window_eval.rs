use std::path::Path;

use serde::Deserialize;

use super::check::Check;
use super::{EvalMode, Problem};
use crate::core::EventLimits;

const EXPERIMENT: &str = "window-w1-hut";

/// Settings of the experiment with the weather of a whole outing. It does not depend on
/// the evaluation of the temperature or on the mode of delivery.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowEval {
    schema_version: u32,
    pub mode: EvalMode,
    pub experiment_id: String,
    pub native_retention_days: u32,
    pub experiment: WindowExperiment,
}

/// The geometry, the run and the history are fixed by the experiment. The limits of the
/// events make a series of their own each, those of a decision and the calibration do not.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowExperiment {
    pub anchor_utc_hour: u32,
    pub init_utc_hour: u32,
    pub start_local_hour: u32,
    pub duration_hours: u32,
    pub split_after_hours: u32,
    pub reserve_hours: u32,
    pub min_gust_ms: f64,
    /// Of the air at the hut, in °C. The limit itself is cold.
    pub max_cold_c: f64,
    pub min_water_mm: f64,
    pub alert_cut: f64,
    pub move_margin: f64,
    pub abstain_limit: f64,
    pub history_days: u32,
    pub min_history_dates: u32,
    /// Name in the local registry, never a path. The key has to be there even without
    /// a calibration, by itself `Option` would also accept its absence.
    #[serde(deserialize_with = "Option::deserialize")]
    pub region_fit_id: Option<String>,
}

pub(super) fn check(file: &Path, raw: WindowEval) -> Result<WindowEval, Vec<Problem>> {
    let mut check = Check::new(file);
    check.equal("schema_version", raw.schema_version, 1);
    // The former name meant the cold of another place. The limits can stay as they were
    // there without being refused, so this is the only word about them.
    check.ensure(
        raw.experiment_id == EXPERIMENT,
        "experiment_id",
        format_args!(
            "must be {EXPERIMENT}, got {}: the cold is that of the hut now, look at \
             experiment.max_cold_c as well",
            raw.experiment_id
        ),
    );
    check.range("native_retention_days", raw.native_retention_days, 25..=365);
    let one = &raw.experiment;
    for (field, value, expected) in [
        ("anchor_utc_hour", one.anchor_utc_hour, 12),
        ("init_utc_hour", one.init_utc_hour, 0),
        ("start_local_hour", one.start_local_hour, 6),
        ("duration_hours", one.duration_hours, 12),
        ("split_after_hours", one.split_after_hours, 6),
        ("reserve_hours", one.reserve_hours, 6),
        ("history_days", one.history_days, 21),
        ("min_history_dates", one.min_history_dates, 8),
    ] {
        check.equal(&format!("experiment.{field}"), value, expected);
    }
    check_limits(&mut check, "experiment", one.limits());
    for (field, value) in [
        ("alert_cut", one.alert_cut),
        ("move_margin", one.move_margin),
        ("abstain_limit", one.abstain_limit),
    ] {
        check.range(&format!("experiment.{field}"), value, 0.0..=1.0);
    }
    check.ensure(
        one.region_fit_id.as_deref().is_none_or(is_fit_set_name),
        "experiment.region_fit_id",
        "must be null or 1-64 letters, digits, '_', '.' and '-'",
    );
    check.finish(Some(raw))
}

/// Outside of these the event would be always there or never: a gust below a fresh breeze
/// and above a hurricane, a thaw and a cold that the hut does not have, less than a gauge
/// tells and more than half a day brings.
pub(super) fn check_limits(check: &mut Check<'_>, section: &str, limits: EventLimits) {
    for (field, value, allowed) in [
        ("min_gust_ms", limits.min_gust_ms, 5.0..=40.0),
        ("max_cold_c", limits.max_cold_c, -40.0..=0.0),
        ("min_water_mm", limits.min_water_mm, 0.1..=50.0),
    ] {
        check.range(&format!("{section}.{field}"), value, allowed);
    }
}

impl WindowExperiment {
    pub fn limits(&self) -> EventLimits {
        EventLimits {
            min_gust_ms: self.min_gust_ms,
            max_cold_c: self.max_cold_c,
            min_water_mm: self.min_water_mm,
        }
    }
}

/// Whether the settings can name a set of calibrations so.
pub fn is_fit_set_name(text: &str) -> bool {
    let is_allowed = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
    (1..=64).contains(&text.len()) && text.bytes().all(is_allowed)
}
