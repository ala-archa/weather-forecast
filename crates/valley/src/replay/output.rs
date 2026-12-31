//! Files of a report. They depend only on the settings, the times that were asked for and
//! what had been known by then, so the same question gives the same bytes.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde_json::json;

use ala::config::{Loaded, ValleySettings};
use ala::core::{Case, Errors, Lead, Period, score};
use ala::domain::Sha256Digest;

use super::{Availability, Findings, Pair, Reproduced, Span};
use crate::hut;

/// An exact lead, or the first and the last one of a group.
type Leads = (&'static str, u32, u32);

/// Writes the report into a new directory and returns the lines for the operator. The
/// manifest comes last: a report without it is not complete.
pub fn write(
    dir: &Path,
    config: &Loaded<ValleySettings>,
    availability: &Availability,
    span: Span,
    found: &Findings,
) -> Result<Vec<String>, Box<dyn Error>> {
    fs::create_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
    let save = |name: &str, text: &str| {
        fs::write(dir.join(name), text).map_err(|error| format!("{name}: {error}"))
    };
    let forecasts = forecasts(found);
    let pairs = pairs(found);
    let mut manifest = manifest(config, availability, span, found);
    manifest["forecasts_sha256"] = json!(Sha256Digest::of(forecasts.as_bytes()));
    manifest["pairs_sha256"] = json!(Sha256Digest::of(pairs.as_bytes()));
    let run_id = Sha256Digest::of(manifest.to_string().as_bytes()).to_string();
    let run_id = run_id.get(..16).unwrap_or_default();
    manifest["run_id"] = json!(run_id);
    save("forecasts.csv", &forecasts)?;
    save("pairs.csv", &pairs)?;
    save("coverage.csv", &coverage(run_id, found))?;
    save("scores.csv", &scores((run_id, availability, span), found))?;
    save(
        "manifest.json",
        &(serde_json::to_string_pretty(&manifest)? + "\n"),
    )?;
    Ok(summary(run_id, availability, found))
}

fn manifest(
    config: &Loaded<ValleySettings>,
    availability: &Availability,
    span: Span,
    found: &Findings,
) -> serde_json::Value {
    let place = hut::key(&config.project.station, span.from, String::new());
    let (delays, frozen_at) = match availability {
        Availability::Operational => (None, "kept in the journal"),
        Availability::Simulated { delays_s } => {
            let names = delays_s
                .iter()
                .map(|(one, delay)| (one.to_string(), *delay));
            let delays: BTreeMap<_, _> = names.collect();
            (Some(delays), "assumed to be the cutoff")
        }
    };
    json!({
        "format": "ala-replay-1",
        "availability_mode": availability.name(),
        "assumed_delays_s": delays,
        "frozen_at": frozen_at,
        "program": env!("CARGO_PKG_VERSION"),
        "mode": config.node.mode.to_string(),
        "project_sha256": config.project_digest,
        "valley_sha256": config.node_digest,
        "site": place.site,
        "site_version": place.site_version,
        "start_utc": span.from,
        "end_utc": span.to,
        "every_h": 1,
        "eval_as_of": span.as_of,
        "timezone": "Asia/Bishkek",
        "methods": found.methods,
        "decision": "none, this report has no criteria",
    })
}

fn cell(value: Option<impl ToString>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn code<T, E: ToString>(value: &Result<T, E>) -> String {
    match value {
        Ok(_) => "ok".to_owned(),
        Err(code) => code.to_string(),
    }
}

fn forecasts(found: &Findings) -> String {
    let mut text = "variant,cutoff,frozen_at,snapshot,sha256,reproduced\n".to_owned();
    for one in &found.forecasts {
        let reproduced = one.reproduced.map(|one| match one {
            Reproduced::Same => "same",
            Reproduced::OtherInputs => "other_inputs",
            Reproduced::OtherResult => "other_result",
            Reproduced::Failed => "failed",
        });
        let _ = writeln!(
            text,
            "{},{},{},{},{},{}",
            one.variant,
            one.cutoff,
            one.frozen_at,
            cell(one.snapshot),
            one.sha256,
            cell(reproduced),
        );
    }
    text
}

fn pairs(found: &Findings) -> String {
    let mut text = "method,cutoff,i,target,run,frozen_at,forecast_c,forecast_code,\
                    observed_at,truth_c,truth_code\n"
        .to_owned();
    for one in &found.pairs {
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{},{},{},{}",
            one.method,
            one.cutoff,
            one.frame,
            one.target,
            cell(one.run),
            cell(one.frozen_at),
            cell(one.forecast.ok()),
            code(&one.forecast),
            cell(one.observed_at),
            cell(one.truth.as_ref().ok()),
            code(&one.truth),
        );
    }
    text
}

fn case(pair: &Pair) -> Case {
    Case {
        target: pair.target,
        forecast: pair.forecast.ok(),
        truth: pair.truth.as_ref().ok().copied(),
    }
}

/// The current hour is only a diagnosis and has no place among the leads of a run.
fn leads(pair: &Pair) -> Vec<Lead> {
    let of_run = pair.run.filter(|_| pair.frame > 0).and_then(|run| {
        let hours = (pair.target.start().unix() - run.unix()) / 3600;
        u32::try_from(hours).ok().map(Lead::Model)
    });
    [Some(Lead::Frame(pair.frame)), of_run]
        .into_iter()
        .flatten()
        .collect()
}

fn groups(pair: &Pair) -> impl Iterator<Item = Leads> {
    leads(pair).into_iter().flat_map(|lead| {
        let groups = lead.groups().into_iter();
        groups.map(move |(first, last)| (lead.axis(), first, last))
    })
}

/// How many values each method has given or not given, with the reasons.
fn coverage(run_id: &str, found: &Findings) -> String {
    let mut text = "run_id,method,lead_axis,lead_from,lead_to,side,code,n\n".to_owned();
    for method in &found.methods {
        let mut counts = BTreeMap::<(Leads, &str, String), usize>::new();
        for pair in found.pairs.iter().filter(|pair| pair.method == *method) {
            for leads in groups(pair) {
                for (side, code) in [
                    ("forecast", code(&pair.forecast)),
                    ("truth", code(&pair.truth)),
                ] {
                    *counts.entry((leads, side, code)).or_default() += 1;
                }
            }
        }
        for (((axis, first, last), side, code), count) in counts {
            let _ = writeln!(
                text,
                "{run_id},{method},{axis},{first},{last},{side},{code},{count}"
            );
        }
    }
    text
}

fn scores((run_id, availability, span): (&str, &Availability, Span), found: &Findings) -> String {
    let mut text = "run_id,availability_mode,method,lead_axis,lead_from,lead_to,period,\
                    start_utc,end_utc,n_planned,n_truth,n_forecast,n_paired,n_targets,n_days,\
                    mae,bias,p90_abs,rmse\n"
        .to_owned();
    for method in &found.methods {
        let mut groups_of = BTreeMap::<(Leads, Period), Vec<Case>>::new();
        for pair in found.pairs.iter().filter(|pair| pair.method == *method) {
            let case = case(pair);
            for leads in groups(pair) {
                for period in Period::of(pair.target) {
                    groups_of.entry((leads, period)).or_default().push(case);
                }
            }
            // The current hour is a group by itself already.
            if pair.frame > 0 {
                let exact = (Lead::Frame(pair.frame).axis(), pair.frame, pair.frame);
                let cases = groups_of.entry((exact, Period::All)).or_default();
                cases.push(case);
            }
        }
        for (((axis, first, last), period), cases) in groups_of {
            let one = score(&cases);
            let _ = writeln!(
                text,
                "{run_id},{},{method},{axis},{first},{last},{},{},{},{},{},{},{},{},{},{}",
                availability.name(),
                period.name(),
                span.from,
                span.to,
                one.planned,
                one.truths,
                one.forecasts,
                one.pairs,
                one.targets,
                one.days,
                errors(one.errors),
            );
        }
    }
    text
}

fn errors(errors: Option<Errors>) -> String {
    let cells = errors.map(|one| [one.mae, one.bias, one.p90, one.rmse]);
    let cells = cells.map(|cells| cells.map(|value| format!("{value:.6}")));
    cells.unwrap_or_default().join(",")
}

fn summary(run_id: &str, availability: &Availability, found: &Findings) -> Vec<String> {
    let mut lines = vec![format!("{} report {run_id}", availability.name())];
    let checked = found.forecasts.iter().filter_map(|one| one.reproduced);
    let (mut same, mut other) = (0, 0);
    for one in checked {
        if one == Reproduced::Same {
            same += 1;
        } else {
            other += 1;
        }
    }
    if same + other > 0 {
        lines.push(format!(
            "calculated again: {same} forecasts are the same, {other} are not"
        ));
    }
    for method in &found.methods {
        let ahead = |pair: &&Pair| pair.method == *method && (1..=71).contains(&pair.frame);
        let cases: Vec<Case> = found.pairs.iter().filter(ahead).map(case).collect();
        let one = score(&cases);
        let errors = one.errors.map_or("no errors yet".to_owned(), |errors| {
            format!("MAE {:.2} C, bias {:+.2} C", errors.mae, errors.bias)
        });
        lines.push(format!(
            "{method}, 1 to 71 h: {} pairs of {} planned, {errors}",
            one.pairs, one.planned
        ));
    }
    lines
}
