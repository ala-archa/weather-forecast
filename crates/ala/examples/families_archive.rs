//! Compares the mix of three families with the same mix and one more of them, at the hut
//! and by the rules of reports/61-protocol.md.
//!
//! cargo run --release -p ala --example families_archive -- \
//!     <reference of the addendum> <directory with answers of Previous Runs>

use std::collections::{BTreeMap, VecDeque};
use std::env;
use std::error::Error;
use std::fs;
use std::path::Path;

use ala::core::stations::{Drawing, interval, interval_by};
use ala::core::{ColdCase, Learned, PastPair, Period, cold_risk, cold_spells, learned};
use ala::domain::{UtcHour, UtcOffset, UtcSecond};
use serde::Deserialize;

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

type Result<T> = std::result::Result<T, Box<dyn Error>>;
type Series = BTreeMap<UtcHour, f64>;

const HUT_M: f64 = 3370.0;
const LAPSE_C_M: f64 = 0.0065;
const COLD_C: f64 = -10.0;
const DAYS: [i64; 3] = [1, 2, 3];
/// Five candidates are tried at once.
const SURE: f64 = 0.99;
const FAMILIES: [&str; 5] = [
    "gem_global",
    "meteofrance_arpege_world",
    "ukmo_global_deterministic_10km",
    "cma_grapes_global",
    "jma_gsm",
];
/// Columns of the addendum: GFS, ICON, IFS 0.25, IFS 9 km, AIFS.
const BASE: [usize; 3] = [0, 1, 3];
const AIFS: usize = 4;
/// Everything that the archive of the addendum can compare.
const MIXES: [(&str, &[usize]); 7] = [
    ("GFS", &[0]),
    ("ICON", &[1]),
    ("IFS25", &[2]),
    ("IFS9", &[3]),
    ("AIFS", &[AIFS]),
    ("Trio", &BASE),
    ("TrioAI", &[0, 1, AIFS]),
];

#[derive(Deserialize)]
struct Answer {
    elevation: f64,
    hourly: BTreeMap<String, Vec<serde_json::Value>>,
}

struct Archive {
    truth: Series,
    /// By the day and the column, reduced to the hut.
    models: BTreeMap<(i64, usize), Series>,
}

struct Case {
    truth: f64,
    base: f64,
    candidate: f64,
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let [reference, answers] = args.as_slice() else {
        return Err("a directory with the reference and one with the answers are needed".into());
    };
    let archive = archive(Path::new(reference))?;
    let answers = Path::new(answers);
    check_time(&archive, answers)?;

    println!("family,way,day,hours,share,base,candidate,gain,low,high,blocks,missed_base,missed");
    for family in FAMILIES {
        let series = family_series(&answers.join(format!("{family}.json")))?;
        report(family, &archive, &series)?;
    }
    let of_aifs = |day| Some((day, archive.models.get(&(day, AIFS))?.clone()));
    report(
        "aifs025",
        &archive,
        &DAYS.into_iter().filter_map(of_aifs).collect(),
    )?;
    mixes(&archive)
}

/// Every model and mix of the addendum against Trio with the same correction, on the
/// hours of 2026 that have all of them. The coverage is that of the series alone.
fn mixes(archive: &Archive) -> Result<()> {
    let from: UtcHour = "2026-01-01T00:00:00Z".parse()?;
    let spells = cold_spells(&archive.truth, COLD_C);
    let measured = archive.truth.range(from..).count();
    println!(
        "\nmix,way,day,covered,hours,mae,bias,to_trio,low,high,cold,missed,made_up,\
         spells,spells_missed"
    );
    for way in [None, Some(Learned::Month), Some(Learned::Hour30d)] {
        for day in DAYS {
            let series = |columns: &[usize]| {
                let parts = columns.iter().map(|one| archive.models.get(&(day, *one)));
                let parts: Option<Vec<&Series>> = parts.collect();
                let parts = parts.ok_or("a model is absent")?;
                mix(&parts, &archive.truth, way.map(|way| (way, day)))
            };
            let all: Vec<Series> = MIXES
                .iter()
                .map(|(_, columns)| series(columns))
                .collect::<Result<_>>()?;
            let trio = series(&BASE)?;
            let common = archive.truth.range(from..);
            let common = common.filter(|(hour, _)| all.iter().all(|one| one.contains_key(hour)));
            let common: Series = common.map(|(hour, truth)| (*hour, *truth)).collect();
            for ((name, _), own) in MIXES.iter().zip(&all) {
                let covered = own.range(from..);
                let covered = covered.filter(|(hour, _)| archive.truth.contains_key(hour));
                let covered = covered.count() as f64 / measured as f64;
                let case = |(hour, truth): (&UtcHour, &f64)| {
                    let (base, candidate) = (*trio.get(hour)?, *own.get(hour)?);
                    let truth = *truth;
                    let case = Case {
                        truth,
                        base,
                        candidate,
                    };
                    Some((*hour, case))
                };
                let cases: Vec<(UtcHour, Case)> = common.iter().filter_map(case).collect();
                let refs: Vec<&Case> = cases.iter().map(|one| &one.1).collect();
                let (base, mae) = maes(&refs).ok_or("no common hours")?;
                let bias = refs
                    .iter()
                    .map(|one| one.candidate - one.truth)
                    .sum::<f64>();
                let bias = bias / refs.len() as f64;
                let gain = |cases: &[&Case]| maes(cases).map(|(base, own)| own - base);
                let bounds = interval(from, &cases, gain).1;
                let (low, high) = bounds.unwrap_or((f64::NAN, f64::NAN));
                let cold = cases.iter().map(|(target, one)| ColdCase {
                    target: *target,
                    forecast: Some(one.candidate),
                    truth: Some(one.truth),
                });
                let risk = cold_risk(&cold.collect::<Vec<_>>(), &spells, COLD_C);
                println!(
                    "{name},{},{day},{covered:.3},{},{mae:.3},{bias:.3},{:.3},{low:.3},{high:.3},\
                     {},{},{},{},{}",
                    way.map_or("static", Learned::id),
                    cases.len(),
                    mae - base,
                    risk.cold,
                    risk.missed,
                    risk.made_up,
                    risk.spells,
                    risk.spells_missed,
                );
            }
        }
    }
    Ok(())
}

fn archive(dir: &Path) -> Result<Archive> {
    let heights = fs::read_to_string(dir.join("grid.csv"))?;
    let heights = heights.lines().skip(1).map(|line| {
        let cell = line.split(',').nth(3).ok_or("a height is absent")?;
        Ok(cell.parse()?)
    });
    let heights: Vec<f64> = heights.collect::<Result<_>>()?;
    let mut found = Archive {
        truth: Series::new(),
        models: BTreeMap::new(),
    };
    for line in fs::read_to_string(dir.join("days.csv"))?.lines().skip(1) {
        let cells: Vec<&str> = line.split(',').collect();
        let [hour, day, truth, models @ ..] = cells.as_slice() else {
            return Err("a row is too short".into());
        };
        let hour: UtcHour = UtcSecond::from_unix(hour.parse::<i64>()? * 3600)?.try_into()?;
        if !truth.is_empty() {
            found.truth.insert(hour, truth.parse()?);
        }
        for (column, (cell, height)) in models.iter().zip(&heights).enumerate() {
            if !cell.is_empty() {
                let of_model = found.models.entry((day.parse()?, column)).or_default();
                of_model.insert(hour, at_hut(cell.parse()?, *height));
            }
        }
    }
    Ok(found)
}

fn at_hut(value: f64, height: f64) -> f64 {
    value - LAPSE_C_M * (HUT_M - height)
}

fn family_series(path: &Path) -> Result<BTreeMap<i64, Series>> {
    let answer: Answer = serde_json::from_slice(&fs::read(path)?)?;
    let column = |name: &str| answer.hourly.get(name).ok_or("a column is absent");
    let times = column("time")?.iter().map(|time| {
        let time = time.as_str().ok_or("a time is not a text")?;
        Ok(format!("{time}:00Z").parse()?)
    });
    let times: Vec<UtcHour> = times.collect::<Result<_>>()?;
    let of_day = |day| {
        let values = column(&format!("temperature_2m_previous_day{day}"))?;
        if values.len() != times.len() {
            return Err("the columns are not alike".into());
        }
        let known = times.iter().zip(values);
        let known = known
            .filter_map(|(hour, value)| Some((*hour, at_hut(value.as_f64()?, answer.elevation))));
        Ok((day, known.collect()))
    };
    DAYS.into_iter().map(of_day).collect()
}

/// The model that both archives have tells whether their hours are the same.
fn check_time(archive: &Archive, answers: &Path) -> Result<()> {
    let again = family_series(&answers.join("gfs_global.json"))?;
    for day in DAYS {
        let known = archive.models.get(&(day, 0)).ok_or("GFS is absent")?;
        let again = again.get(&day).ok_or("GFS is absent")?;
        let both = known
            .iter()
            .filter_map(|(hour, one)| Some((one - again.get(hour)?).abs()));
        let both: Vec<f64> = both.collect();
        let same = both.iter().filter(|one| **one < 0.051).count();
        eprintln!("GFS D{day}: {same} of {} hours are the same", both.len());
        if both.is_empty() || same * 100 < both.len() * 99 {
            return Err("the archives do not match".into());
        }
    }
    Ok(())
}

/// The mean of the series, corrected by the median of its own errors of 30 days.
fn mix(parts: &[&Series], truth: &Series, way: Option<(Learned, i64)>) -> Result<Series> {
    let Some((first, others)) = parts.split_first() else {
        return Err("nothing to mix".into());
    };
    let mut past: VecDeque<PastPair> = VecDeque::new();
    let mut found = Series::new();
    for (hour, value) in *first {
        let others: Option<f64> = others.iter().map(|one| one.get(hour)).sum();
        let Some(others) = others else { continue };
        let raw = (value + others) / parts.len() as f64;
        while past
            .front()
            .is_some_and(|one| hour.hours_since(one.valid) > 815)
        {
            past.pop_front();
        }
        match way {
            None => {
                found.insert(*hour, raw);
            }
            Some((way, day)) => {
                let cutoff = hour.checked_add(-24 * day)?;
                // Without enough of the past there is nothing to compare.
                if let Some(bias) = learned(way, *hour, cutoff, past.make_contiguous()).bias {
                    found.insert(*hour, raw - bias);
                }
            }
        }
        if let Some(measured) = truth.get(hour) {
            past.push_back(PastPair {
                valid: *hour,
                ready_at: hour.start().into(),
                forecast: raw,
                measured: *measured,
            });
        }
    }
    Ok(found)
}

fn maes(cases: &[&Case]) -> Option<(f64, f64)> {
    let count = cases.len() as f64;
    let mean = |of: &dyn Fn(&Case) -> f64| {
        cases
            .iter()
            .map(|one| (of(one) - one.truth).abs())
            .sum::<f64>()
            / count
    };
    (count > 0.0).then(|| (mean(&|one| one.base), mean(&|one| one.candidate)))
}

fn report(name: &str, archive: &Archive, family: &BTreeMap<i64, Series>) -> Result<()> {
    let from: UtcHour = "2026-01-01T00:00:00Z".parse()?;
    let mut problems = Vec::new();
    for way in [None, Some(Learned::Month)] {
        for day in DAYS {
            let base = BASE.map(|column| archive.models.get(&(day, column)));
            let [Some(gfs), Some(icon), Some(ifs)] = base else {
                return Err("the base is absent".into());
            };
            let one = family.get(&day).ok_or("a day is absent")?;
            let way_of_day = way.map(|way| (way, day));
            let base = mix(&[gfs, icon, ifs], &archive.truth, way_of_day)?;
            let candidate = mix(&[gfs, icon, ifs, one], &archive.truth, way_of_day)?;
            let judged = |hour: &UtcHour| *hour >= from && archive.truth.contains_key(hour);
            let of_base = base.keys().filter(|hour| judged(hour)).count();
            let cases = base.iter().filter(|(hour, _)| judged(hour));
            let cases = cases.filter_map(|(hour, base)| {
                let case = Case {
                    truth: *archive.truth.get(hour)?,
                    base: *base,
                    candidate: *candidate.get(hour)?,
                };
                Some((*hour, case))
            });
            let cases: Vec<(UtcHour, Case)> = cases.collect();
            let label = way.map_or("static", Learned::id);
            let all: Vec<&Case> = cases.iter().map(|one| &one.1).collect();
            let Some((mae_base, mae)) = maes(&all) else {
                println!("{name},{label},{day},0,0,,,,,,,,");
                problems.push(format!("D{day} {label}: no hours"));
                continue;
            };
            let gain = |cases: &[&Case]| maes(cases).map(|(base, own)| own - base);
            let drawing = Drawing {
                share: SURE,
                ..Drawing::default()
            };
            let (blocks, bounds) = interval_by(&drawing, from, &cases, gain);
            let (low, high) = bounds.unwrap_or((f64::NAN, f64::NAN));
            let missed = |of: &dyn Fn(&Case) -> f64| {
                let cold = all.iter().filter(|one| one.truth <= COLD_C);
                cold.filter(|one| of(one) > COLD_C).count()
            };
            let (missed_base, missed) = (missed(&|one| one.base), missed(&|one| one.candidate));
            println!(
                "{name},{label},{day},{},{:.3},{mae_base:.3},{mae:.3},{:.1}%,{low:.3},{high:.3},\
                 {blocks},{missed_base},{missed}",
                cases.len(),
                cases.len() as f64 / of_base as f64,
                100.0 * (1.0 - mae / mae_base),
            );
            if way.is_none() {
                continue;
            }
            let mut need = |is_met: bool, what: String| {
                if !is_met {
                    problems.push(format!("D{day}: {what}"));
                }
            };
            if day > 1 {
                need(mae <= mae_base, "worse than the base".to_owned());
                continue;
            }
            need(blocks >= 30, format!("{blocks} blocks"));
            need(mae <= 0.97 * mae_base, "the gain is below 3 %".to_owned());
            need(high < 0.0, "the gain is not certain".to_owned());
            need(
                missed <= missed_base,
                "more of the cold is missed".to_owned(),
            );
            for (part, hours) in parts(&cases) {
                if let Some((base, own)) = maes(&hours) {
                    need(own <= 1.05 * base, format!("{part}: {base:.3} to {own:.3}"));
                }
            }
        }
    }
    let verdict = if problems.is_empty() {
        "passed".to_owned()
    } else {
        format!("refused: {}", problems.join("; "))
    };
    eprintln!("{name}: {verdict}");
    Ok(())
}

/// Months with enough hours, the day and the night as in all reports.
fn parts(cases: &[(UtcHour, Case)]) -> Vec<(String, Vec<&Case>)> {
    let mut found: BTreeMap<String, Vec<&Case>> = BTreeMap::new();
    for (hour, case) in cases {
        let month: String = hour.to_string().chars().take(7).collect();
        found.entry(month).or_default().push(case);
        for part in Period::of(*hour, BISHKEK) {
            if matches!(part, Period::Day | Period::Night) {
                found.entry(part.name().to_owned()).or_default().push(case);
            }
        }
    }
    found.retain(|name, hours| hours.len() >= 200 || !name.starts_with("20"));
    found.into_iter().collect()
}
