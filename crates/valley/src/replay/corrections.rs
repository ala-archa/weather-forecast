//! Compares the corrections of one series with its uncorrected forecast and with each
//! other. Another model has no place here: that is another question.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ala::core::{Case, Period, SampleKind, score};
use ala::domain::UtcOffset;

use super::output::{Leads, cell, errors, groups};
use super::{Findings, Pair};

/// Every one is compared with those before it.
const METHODS: [&str; 4] = ["static", "month", "hour30d", "short"];

/// Case with the marks of the method and of the control, whether each was corrected.
type Marked = (Case, bool, bool);

pub fn table(run_id: &str, availability: &str, found: &Findings) -> String {
    let mut text = "run_id,availability_mode,sample,series,method,control,period,lead_axis,\
                    lead_from,lead_to,n_planned,n_pairs,n_applied,n_raw_return,n_targets,n_days,\
                    mae,bias,p90_abs,rmse,mae_control,delta_mae,bias_control\n"
        .to_owned();
    let mut by_method = BTreeMap::<&str, Vec<&Pair>>::new();
    for pair in &found.pairs {
        by_method.entry(&pair.method).or_default().push(pair);
    }
    let of = |series: &str, method: &str| match method {
        "static" => by_method.get(series),
        _ => by_method.get(format!("{series}/{method}").as_str()),
    };
    for series in &found.methods {
        for (number, method) in METHODS.iter().enumerate() {
            for control in METHODS.iter().take(number) {
                let (Some(own), Some(common)) = (of(series, method), of(series, control)) else {
                    continue;
                };
                for (((period, leads), sample), cases) in grouped(own, common, found.local) {
                    let name = format!("{sample},{series},{method},{control},{}", period.name());
                    let _ = writeln!(
                        text,
                        "{run_id},{availability},{name},{}",
                        numbers(leads, &cases, found.local)
                    );
                }
            }
        }
    }
    text
}

type Key = ((Period, Leads), &'static str);

/// All hours, and only those where every correction of the comparison was applied.
fn grouped(own: &[&Pair], common: &[&Pair], local: UtcOffset) -> BTreeMap<Key, Vec<Marked>> {
    let common = common.iter().map(|pair| ((pair.cutoff, pair.frame), *pair));
    let common: BTreeMap<_, _> = common.collect();
    let mut found = BTreeMap::<Key, Vec<Marked>>::new();
    for pair in own {
        let Some(control) = common.get(&(pair.cutoff, pair.frame)) else {
            continue;
        };
        let case = Case {
            target: pair.target,
            forecast: pair.forecast.ok(),
            control: control.forecast.ok(),
            truth: pair.truth.as_ref().ok().copied(),
        };
        // An uncorrected forecast has no mark.
        let is_applied = |pair: &Pair| pair.is_corrected.unwrap_or(true);
        let marked = (case, is_applied(pair), is_applied(control));
        for leads in groups(pair) {
            for period in Period::of(pair.target, local) {
                let mut put = |sample| {
                    let cases = found.entry(((period, leads), sample)).or_default();
                    cases.push(marked);
                };
                put("all");
                if marked.1 && marked.2 {
                    put("applied");
                }
            }
        }
    }
    found
}

fn numbers((axis, first, last): Leads, marked: &[Marked], local: UtcOffset) -> String {
    let cases: Vec<Case> = marked.iter().map(|(case, ..)| *case).collect();
    let one = score(SampleKind::Paired, &cases, local);
    let is_pair =
        |case: &Case| case.forecast.is_some() && case.control.is_some() && case.truth.is_some();
    let applied = marked
        .iter()
        .filter(|(case, is_applied, _)| is_pair(case) && *is_applied)
        .count();
    format!(
        "{axis},{first},{last},{},{},{applied},{},{},{},{},{}",
        one.planned,
        one.pairs,
        one.pairs - applied,
        one.targets,
        one.days,
        errors(one.errors, one.control_errors),
        cell(one.control_errors.map(|one| format!("{:.6}", one.bias))),
    )
}
