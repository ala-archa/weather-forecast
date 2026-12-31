//! Cold hours and spells at the hut: those that were measured, and what every method has
//! made of them at every lead.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use ala::core::{COLD_C, ColdCase, Risk, SampleKind, Spell, cold_risk, cold_spells};
use ala::domain::UtcHour;

use super::output::{Controls, cell, controls};
use super::{Findings, Pair};

/// Leads whose spells are to be judged, fixed in advance.
pub const EVENT_LEADS: [u32; 5] = [3, 12, 24, 48, 71];

/// Spells of every threshold. The forecasts have no part in them.
pub type Spells = Vec<(f64, Vec<Spell>)>;

pub fn spells(found: &Findings) -> Spells {
    let measured = found
        .pairs
        .iter()
        .filter_map(|pair| Some((pair.target, *pair.truth.as_ref().ok()?)));
    let measured: BTreeMap<UtcHour, f64> = measured.collect();
    let of = |limit| (limit, cold_spells(&measured, limit));
    COLD_C.map(of).into()
}

pub fn spells_table(run_id: &str, spells: &Spells) -> String {
    let mut text = "run_id,threshold_c,first,last,n_hours,state\n".to_owned();
    for (limit, spells) in spells {
        for one in spells {
            let state = if one.is_complete {
                "complete"
            } else {
                "incomplete"
            };
            let hours = one.hours();
            let _ = writeln!(
                text,
                "{run_id},{limit},{},{},{hours},{state}",
                one.first, one.last
            );
        }
    }
    text
}

/// Every exact lead by itself: a spell is told by one forecast of each hour. Both methods
/// are judged by the same hours.
pub fn risks_table(
    (run_id, availability): (&str, &str),
    found: &Findings,
    spells: &Spells,
) -> String {
    let mut text = "run_id,availability_mode,sample,method,control,threshold_c,lead_axis,lead,\
                    event_lead,n_planned,n_pairs,n_cold,n_cold_unknown,spells_measured,\
                    spells_incomplete,spells_unknown,n_spells,"
        .to_owned();
    let of_method = "n_missed,missed_share,n_told_cold,n_false,false_share,spells_missed,\
                     starts_missed,start_delay_mean_h,start_delay_max_h";
    let of_control = of_method.replace(',', "_control,");
    let _ = writeln!(text, "{of_method},{of_control}_control");
    let controls = controls(found);
    let mut by_lead = BTreeMap::<(&str, u32), Vec<&Pair>>::new();
    for pair in &found.pairs {
        by_lead
            .entry((&pair.method, pair.frame))
            .or_default()
            .push(pair);
    }
    for method in &found.methods {
        // The current hour is not a forecast.
        for ((_, lead), pairs) in by_lead.range((method.as_str(), 1)..=(method.as_str(), u32::MAX))
        {
            for sample in SampleKind::ALL {
                let (own, common) = cases(sample, pairs, &controls);
                for (limit, spells) in spells {
                    let risk = cold_risk(&own, spells, *limit);
                    let control = cold_risk(&common, spells, *limit);
                    let incomplete = spells.iter().filter(|one| !one.is_complete).count();
                    let _ = writeln!(
                        text,
                        "{run_id},{availability},{},{method},{},{limit},frame,{lead},{},{},{},{},\
                         {},{},{incomplete},{},{},{},{}",
                        sample.name(),
                        cell(found.methods.first()),
                        EVENT_LEADS.contains(lead),
                        pairs.len(),
                        risk.pairs,
                        risk.cold,
                        risk.cold_unknown,
                        spells.len(),
                        risk.spells_unknown,
                        risk.spells,
                        numbers(&risk),
                        numbers(&control),
                    );
                }
            }
        }
    }
    text
}

/// Of the method and of the control. An hour that may not be compared has no forecast in
/// either of them.
fn cases(
    sample: SampleKind,
    pairs: &[&Pair],
    controls: &Controls,
) -> (Vec<ColdCase>, Vec<ColdCase>) {
    let of = |pair: &&Pair| {
        let control = controls.get(&(pair.cutoff, pair.frame)).copied().flatten();
        let own = pair.forecast.ok();
        let own = match sample {
            SampleKind::Service => own.or(control),
            SampleKind::Paired => own,
        };
        let both = own.zip(control);
        let case = |forecast| ColdCase {
            target: pair.target,
            forecast,
            truth: pair.truth.as_ref().ok().copied(),
        };
        (
            case(both.map(|(own, _)| own)),
            case(both.map(|(_, control)| control)),
        )
    };
    pairs.iter().map(of).unzip()
}

fn numbers(risk: &Risk) -> String {
    let share = |share: Option<f64>| cell(share.map(|share| format!("{share:.6}")));
    let count = risk.delays_h.len() as f64;
    let mean = risk.delays_h.iter().sum::<i64>() as f64 / count;
    let mean = (count > 0.0).then(|| format!("{mean:.3}"));
    format!(
        "{},{},{},{},{},{},{},{},{}",
        risk.missed,
        share(risk.missed_share()),
        risk.told,
        risk.made_up,
        share(risk.made_up_share()),
        risk.spells_missed,
        risk.starts_missed,
        cell(mean),
        cell(risk.delays_h.iter().max()),
    )
}
