use std::path::Path;

use serde::Deserialize;

use super::Problem;
use super::check::Check;

/// Whether candidates of the temperature are calculated beside the forecast.
/// It has nothing to do with the mode of delivery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvalMode {
    Off,
    Shadow,
}

/// Settings of the temperature evaluation. The method itself is fixed by its version,
/// so only the mode and the time of storage can differ.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TempEval {
    schema_version: u32,
    pub mode: EvalMode,
    pub experiment_id: String,
    pub station_id: String,
    pub retain_days: u32,
    pub qc_version: String,
    pub history: EvalHistory,
    pub evaluation: EvalReport,
}

/// Window and least amount of the errors that a correction is made of.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvalHistory {
    pub gap_hours: u32,
    pub days: u32,
    pub hour_min_dates: u32,
    pub month_min_hours: u32,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvalReport {
    pub thresholds_c: Vec<f64>,
    pub block_days: u32,
    pub bootstrap_draws: u32,
    pub seed: u64,
}

pub(super) fn check(file: &Path, raw: TempEval) -> Result<TempEval, Vec<Problem>> {
    let mut check = Check::new(file);
    check.equal("schema_version", raw.schema_version, 1);
    check.equal(
        "experiment_id",
        raw.experiment_id.as_str(),
        "temperature-t1",
    );
    check.equal("station_id", raw.station_id.as_str(), "hut");
    check.range("retain_days", raw.retain_days, 40..=3660);
    check.equal("qc_version", raw.qc_version.as_str(), "hut-t1");
    let history = &raw.history;
    check.equal("history.gap_hours", history.gap_hours, 96);
    check.equal("history.days", history.days, 30);
    check.equal("history.hour_min_dates", history.hour_min_dates, 10);
    check.equal("history.month_min_hours", history.month_min_hours, 240);
    let report = &raw.evaluation;
    check.ensure(
        report.thresholds_c == [0.0, -10.0, -15.0],
        "evaluation.thresholds_c",
        "must be [0, -10, -15]",
    );
    check.equal("evaluation.block_days", report.block_days, 5);
    check.equal("evaluation.bootstrap_draws", report.bootstrap_draws, 2500);
    check.equal("evaluation.seed", report.seed, 3370);
    check.finish(Some(raw))
}
