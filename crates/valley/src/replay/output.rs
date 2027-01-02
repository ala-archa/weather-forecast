//! Files of a report. They depend only on the program, its settings, the times that were
//! asked for and what had been known by then, so the same question gives the same bytes.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;
use std::fs;
use std::path::Path;

use serde_json::json;

use ala::config::{Loaded, ValleySettings};
use ala::core::{COLD_C, Case, Errors, Lead, Period, SampleKind, score};
use ala::domain::{Sha256Digest, UtcHour};
use ala::store::IN_TIME_S;

use super::{
    Availability, Findings, Pair, Reproduced, Span, Work, cold, corrections, stations, timely,
    vertical,
};
use crate::hut;

/// An exact lead, or the first and the last one of a group.
pub type Leads = (&'static str, u32, u32);

/// Values of the control by the cutoff and the frame.
pub type Controls = BTreeMap<(UtcHour, u32), Option<f64>>;

/// All usable measurements, and only those of the narrow mask.
const MASKS: [&str; 2] = ["main", "strict"];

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
    // Not a part of the name: the same numbers from another build are the same report.
    let program = fs::read("/proc/self/exe").map_err(|error| format!("this program: {error}"))?;
    manifest["program_sha256"] = json!(Sha256Digest::of(&program));
    save("forecasts.csv", &forecasts)?;
    save("pairs.csv", &pairs)?;
    if matches!(availability, Availability::Operational) {
        save("deliveries.csv", &deliveries(found))?;
    }
    save("coverage.csv", &coverage(run_id, found))?;
    save("scores.csv", &scores((run_id, availability, span), found))?;
    if matches!(availability, Availability::Operational) {
        let vertical = vertical::table(run_id, availability.name(), found)?;
        save("vertical.csv", &vertical)?;
        let corrections = corrections::table(run_id, availability.name(), found);
        save("corrections.csv", &corrections)?;
        for (name, table) in stations::tables((run_id, availability.name()), config, span)? {
            save(name, &table)?;
        }
    }
    let spells = cold::spells(found);
    save("spells.csv", &cold::spells_table(run_id, &spells))?;
    let risks = cold::risks_table((run_id, availability.name()), found, &spells);
    save("cold.csv", &risks)?;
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
    let (delays, later_s, frozen_at) = match availability {
        Availability::Operational => (None, None, "kept in the journal"),
        Availability::Simulated { delays_s, later_s } => {
            let names = delays_s
                .iter()
                .map(|(one, delay)| (one.to_string(), *delay));
            let delays: BTreeMap<_, _> = names.collect();
            (Some(delays), Some(later_s), "assumed to be the cutoff")
        }
    };
    json!({
        "format": "ala-replay-1",
        "availability_mode": availability.name(),
        "assumed_delays_s": delays,
        "all_later_by_s": later_s,
        "frozen_at": frozen_at,
        "in_time_s": IN_TIME_S,
        "main_sample": SampleKind::Service.name(),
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
        "timezone": config.project.timezone,
        "methods": found.methods,
        "cold_c": COLD_C,
        "event_leads_h": cold::EVENT_LEADS,
        "decision": "none, this report has no criteria",
    })
}

pub fn cell(value: Option<impl ToString>) -> String {
    value.map_or_else(String::new, |value| value.to_string())
}

fn code<T, E: ToString>(value: &Result<T, E>) -> String {
    match value {
        Ok(_) => "ok".to_owned(),
        Err(code) => code.to_string(),
    }
}

/// Every cutoff of every variant, with those that have no forecast at all.
fn forecasts(found: &Findings) -> String {
    let by_key: BTreeMap<_, _> = found
        .forecasts
        .iter()
        .map(|one| ((&one.variant, one.cutoff), one))
        .collect();
    let mut text =
        "variant,cutoff,server,state,delay_s,frozen_at,snapshot,sha256,reproduced\n".to_owned();
    for variant in &found.variants {
        for cutoff in &found.cutoffs {
            let server = found.journal.works.get(cutoff).map(|one| match one {
                Work::Closed => "closed",
                Work::Missed => "missed",
            });
            let kept = by_key.get(&(variant, *cutoff)).copied();
            let start = cutoff.start().into();
            let state = kept.map_or("absent", |one| {
                let is_late = timely(*cutoff, one.frozen_at, *cutoff, None).is_err();
                one.refusal
                    .unwrap_or(if is_late { "late" } else { "in_time" })
            });
            let delay = kept.map(|one| one.frozen_at.nanos_since(start) as f64 / 1e9);
            let reproduced = kept.and_then(|one| one.reproduced).map(|one| match one {
                Reproduced::Same => "same",
                Reproduced::OtherInputs => "other_inputs",
                Reproduced::OtherResult => "other_result",
                Reproduced::Failed => "failed",
            });
            let _ = writeln!(
                text,
                "{variant},{cutoff},{},{state},{},{},{},{},{}",
                cell(server),
                cell(delay),
                cell(kept.map(|one| one.frozen_at)),
                cell(kept.and_then(|one| one.snapshot)),
                cell(kept.map(|one| one.sha256)),
                cell(reproduced),
            );
        }
    }
    text
}

/// What happened to the releases of the map. An answer means that a release is active in
/// the hut, whether anybody has looked at it is not known.
fn deliveries(found: &Findings) -> String {
    let mut text = "stream,seq,cutoff,released_at,confirmed_at,refused_at,state\n".to_owned();
    for ((stream, seq), one) in &found.journal.deliveries {
        let state = match (one.confirmed_at, one.refused_at) {
            (Some(_), _) => "confirmed",
            (None, Some(_)) => "refused",
            (None, None) => "unconfirmed",
        };
        let _ = writeln!(
            text,
            "{stream},{seq},{},{},{},{},{state}",
            cell(one.cutoff),
            cell(one.released_at),
            cell(one.confirmed_at),
            cell(one.refused_at),
        );
    }
    text
}

fn pairs(found: &Findings) -> String {
    let mut text = "method,cutoff,i,target,run,frozen_at,forecast_c,forecast_code,\
                    observed_at,truth_c,truth_code,pair_ready_at,strict,correction\n"
        .to_owned();
    for one in &found.pairs {
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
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
            cell(one.ready_at),
            cell(one.is_strict),
            cell(one.correction.as_ref()),
        );
    }
    text
}

pub fn controls(found: &Findings) -> Controls {
    let is_control = |pair: &&Pair| Some(&pair.method) == found.methods.first();
    let pairs = found.pairs.iter().filter(is_control);
    pairs
        .map(|pair| ((pair.cutoff, pair.frame), pair.forecast.ok()))
        .collect()
}

fn case(pair: &Pair, controls: &Controls) -> Case {
    Case {
        target: pair.target,
        forecast: pair.forecast.ok(),
        control: controls.get(&(pair.cutoff, pair.frame)).copied().flatten(),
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

pub fn groups(pair: &Pair) -> impl Iterator<Item = Leads> {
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

/// Every group twice: the whole service and the cases that both methods have. Then the
/// same again for the hours of the narrow mask only.
fn scores((run_id, availability, span): (&str, &Availability, Span), found: &Findings) -> String {
    let mut text = "run_id,availability_mode,sample,mask,method,control,lead_axis,lead_from,\
                    lead_to,period,start_utc,end_utc,n_planned,n_truth,n_forecast,n_control,\
                    n_paired,n_applied,n_raw_return,n_baseline_return,n_targets,n_days,mae,bias,p90_abs,rmse,\
                    mae_control,delta_mae\n"
        .to_owned();
    let controls = controls(found);
    for method in &found.methods {
        let mut groups_of = BTreeMap::<(Leads, Period), Vec<(Case, bool, Option<bool>)>>::new();
        for pair in found.pairs.iter().filter(|pair| pair.method == *method) {
            let is_strict = pair.is_strict == Some(true);
            let case = (case(pair, &controls), is_strict, pair.is_corrected);
            for leads in groups(pair) {
                for period in Period::of(pair.target, found.local) {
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
            for (mask, sample) in MASKS
                .iter()
                .flat_map(|mask| SampleKind::ALL.iter().map(move |sample| (*mask, *sample)))
            {
                let is_asked = |is_strict: bool| mask == "main" || is_strict;
                let masked = cases.iter().map(|(case, is_strict, _)| Case {
                    truth: case.truth.filter(|_| is_asked(*is_strict)),
                    ..*case
                });
                let one = score(sample, &masked.collect::<Vec<_>>(), found.local);
                // Those that really were compared, by what has become of the correction.
                let corrected = |is_applied: bool| {
                    let of = |(case, is_strict, mark): &&(Case, bool, Option<bool>)| {
                        let values = [case.forecast, case.control, case.truth];
                        *mark == Some(is_applied)
                            && is_asked(*is_strict)
                            && values.iter().all(Option::is_some)
                    };
                    let has_marks = cases.iter().any(|(.., mark)| mark.is_some());
                    cell(has_marks.then(|| cases.iter().filter(of).count()))
                };
                let _ = writeln!(
                    text,
                    "{run_id},{},{},{mask},{method},{},{axis},{first},{last},{},{},{},{},{},{},\
                     {},{},{},{},{},{},{},{}",
                    availability.name(),
                    sample.name(),
                    cell(found.methods.first()),
                    period.name(),
                    span.from,
                    span.to,
                    one.planned,
                    one.truths,
                    one.forecasts,
                    one.controls,
                    one.pairs,
                    corrected(true),
                    corrected(false),
                    one.control_returns,
                    one.targets,
                    one.days,
                    errors(one.errors, one.control_errors),
                );
            }
        }
    }
    text
}

pub fn errors(errors: Option<Errors>, control: Option<Errors>) -> String {
    let cells = errors.zip(control).map(|(one, control)| {
        let delta = one.mae - control.mae;
        [one.mae, one.bias, one.p90, one.rmse, control.mae, delta]
            .map(|value| format!("{value:.6}"))
    });
    cells.unwrap_or_default().join(",")
}

fn summary(run_id: &str, availability: &Availability, found: &Findings) -> Vec<String> {
    let mut lines = vec![format!("{} report {run_id}", availability.name())];
    let checked = found.forecasts.iter().filter_map(|one| one.reproduced);
    let (same, other): (Vec<_>, Vec<_>) = checked.partition(|one| *one == Reproduced::Same);
    if !same.is_empty() || !other.is_empty() {
        lines.push(format!(
            "calculated again: {} forecasts are the same, {} are not",
            same.len(),
            other.len()
        ));
    }
    let controls = controls(found);
    for method in &found.methods {
        let ahead = |pair: &&Pair| pair.method == *method && (1..=71).contains(&pair.frame);
        let ahead = found.pairs.iter().filter(ahead);
        let cases: Vec<Case> = ahead.map(|pair| case(pair, &controls)).collect();
        for sample in SampleKind::ALL {
            let one = score(sample, &cases, found.local);
            let errors = one.errors.map_or("no errors yet".to_owned(), |errors| {
                format!("MAE {:.2} C, bias {:+.2} C", errors.mae, errors.bias)
            });
            lines.push(format!(
                "{method}, 1 to 71 h, {}: {} pairs of {} planned, {} of them returned to the \
                 control, {errors}",
                sample.name(),
                one.pairs,
                one.planned,
                one.control_returns,
            ));
        }
    }
    lines
}
