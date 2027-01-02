//! Shares of the candidates against those of the model as it is, on the same dates.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ala::core::{
    Brier, DayCase, DayCases, DayPair, MAIN_CUT, SampleKind, Signals, Trial, Verdict, bins,
    day_pairs, either_independent, found_at_quota, judge,
};
use ala::domain::UtcHour;
use ala::ingest::ColdStep;

use super::facts::{STEP, STEPS};
use super::{Findings, MAIN, Row, SLOT_NAMES, Slot, cell, number, short_moments};

/// The model without a correction, from the same evening.
pub const CONTROL: &str = "ifs_ens025/raw";
/// Those that a conclusion is made about.
const CANDIDATES: [&str; 2] = ["ifs_ens025/t21", "ifs_ens025/half21"];
/// All with shares, the control first.
pub const METHODS: [&str; 3] = [CONTROL, CANDIDATES[0], CANDIDATES[1]];
/// Wind and cold as if they had nothing to do with each other.
const INDEPENDENT: &str = "+independent";
/// The other two only show how much depends on the limit.
const CUTS: [f64; 3] = [0.10, MAIN_CUT, 0.30];
/// Only the dates with all measurements, and all whose outcome is known.
const MASKS: [&str; 2] = ["full", "known"];

/// Dates of one event in one slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Series<'a> {
    pub slot: Slot,
    pub event: &'a str,
}

/// Rows of a method by the start of the outing. Those that are not over are left out.
type ByDate<'a> = BTreeMap<UtcHour, &'a Row>;

/// Everything that is compared, prepared once for all the tables.
pub struct Compared<'a> {
    found: &'a Findings,
    rows: BTreeMap<(&'a str, Series<'a>), ByDate<'a>>,
}

impl<'a> Compared<'a> {
    pub fn new(found: &'a Findings) -> Self {
        let mut rows = BTreeMap::<_, ByDate<'a>>::new();
        for row in found.local() {
            if found.facts(row.forecast.target.part).is_none() {
                continue;
            }
            let series = Series {
                slot: row.slot,
                event: row.event(),
            };
            let key = (row.forecast.target.candidate.as_str(), series);
            rows.entry(key).or_default().insert(row.start(), row);
        }
        Self { found, rows }
    }

    pub fn series(&self) -> BTreeSet<Series<'a>> {
        self.rows.keys().map(|(_, series)| *series).collect()
    }

    pub fn row(&self, method: &str, series: Series<'_>, start: UtcHour) -> Option<&'a Row> {
        self.rows.get(&(method, series))?.get(&start).copied()
    }

    /// What a method has told in time. With the suffix it is made of the two factors.
    fn share(&self, method: &str, series: Series<'_>, start: UtcHour) -> Option<f64> {
        let of = |method: &str, event| {
            let row = self.row(method, Series { event, ..series }, start)?;
            row.share.as_ref().ok().copied()
        };
        let Some(method) = method.strip_suffix(INDEPENDENT) else {
            return of(method, series.event);
        };
        let (wind, cold) = (of(method, "wind")?, of(method, "cold")?);
        match series.event {
            "wind_or_cold" => either_independent(wind, cold),
            "wind_and_cold" => Some(wind * cold),
            _ => None,
        }
    }

    pub fn cases(&self, method: &str, series: Series<'_>, step: ColdStep) -> DayCases {
        let control = self.rows.get(&(CONTROL, series)).into_iter().flatten();
        let case = |(start, row): (&UtcHour, &&Row)| {
            let facts = self.found.facts(row.forecast.target.part)?;
            let (truth, is_full) = facts.about(series.event, step);
            let case = DayCase {
                candidate: self.share(method, series, *start),
                control: self.share(CONTROL, series, *start),
                truth,
                is_full,
            };
            Some((*start, case))
        };
        control.filter_map(case).collect()
    }
}

/// The corrected ones, then what the factors give when they are put together apart.
pub fn methods(event: &str) -> Vec<String> {
    let mut found: Vec<_> = CANDIDATES.map(str::to_owned).to_vec();
    if ["wind_or_cold", "wind_and_cold"].contains(&event) {
        found.extend(METHODS.map(|name| format!("{name}{INDEPENDENT}")));
    }
    found
}

pub fn verdicts(found: &Findings) -> Vec<(String, Verdict)> {
    let compared = Compared::new(found);
    let verdict = |name: &str| {
        let cases = |days, event| {
            let slot = MAIN.on(days);
            compared.cases(name, Series { slot, event }, STEP)
        };
        let verdict = judge(&Trial {
            // This command cannot know what was fixed before the period.
            is_registered: false,
            main: &cases(1, "wind_or_cold"),
            wind: &cases(1, "wind"),
            cold: &cases(1, "cold"),
            later: [&cases(2, "wind_or_cold"), &cases(3, "wind_or_cold")],
            local: found.offset,
        });
        (name.to_owned(), verdict)
    };
    CANDIDATES.into_iter().map(verdict).collect()
}

/// How many planned forecasts there are and why the others are absent.
pub fn coverage(found: &Findings) -> String {
    let mut counts = BTreeMap::<_, usize>::new();
    for row in &found.rows {
        let code = row.share.as_ref().err().map_or("ok", |one| one.code());
        let truth = match found.facts(row.forecast.target.part) {
            None => "not_over",
            Some(facts) => match facts.about(row.event(), STEP) {
                (None, _) => "unknown",
                (Some(_), false) => "known_with_gaps",
                (Some(_), true) => "full",
            },
        };
        let candidate = &row.forecast.target.candidate;
        let key = |side, code| (candidate, row.event(), row.slot, side, code);
        *counts.entry(key("forecast", code)).or_default() += 1;
        *counts.entry(key("truth", truth)).or_default() += 1;
    }
    let mut text = format!("candidate,event,{SLOT_NAMES},side,code,n\n");
    for ((candidate, event, slot, side, code), count) in counts {
        let slot = slot.cells();
        let _ = writeln!(text, "{candidate},{event},{slot},{side},{code},{count}");
    }
    text
}

/// From the evening to the time when each candidate was fixed, that of one never stands
/// for that of another.
pub fn delays(found: &Findings) -> String {
    let mut delays = BTreeMap::<_, BTreeSet<_>>::new();
    for row in &found.rows {
        if let Some(fixed_at) = row.fixed_at {
            let cutoff = row.forecast.cutoff;
            let delay = fixed_at.nanos_since(cutoff.start().into());
            let candidate = &row.forecast.target.candidate;
            delays.entry(candidate).or_default().insert((delay, cutoff));
        }
    }
    let mut text = "candidate,evenings,late,least_s,median_s,most_s\n".to_owned();
    for (candidate, delays) in delays {
        let seconds: Vec<f64> = delays.iter().map(|one| one.0 as f64 / 1e9).collect();
        let late = seconds
            .iter()
            .filter(|one| **one > ala::store::IN_TIME_S as f64)
            .count();
        let _ = writeln!(
            text,
            "{candidate},{},{late},{},{},{}",
            seconds.len(),
            cell(seconds.first()),
            cell(ala::core::median(&mut seconds.clone())),
            cell(seconds.last()),
        );
    }
    text
}

/// Every group of pairs that the errors are counted of.
fn for_each_sample(
    found: &Findings,
    mut told: impl FnMut(&str, (&Compared<'_>, &str, Series<'_>), &DayCases, &[DayPair]),
) {
    let compared = Compared::new(found);
    for series in compared.series() {
        for method in methods(series.event) {
            for (step, definition) in STEPS {
                let cases = compared.cases(&method, series, step);
                for mask in MASKS {
                    for sample in SampleKind::ALL {
                        let mut pairs = day_pairs(sample, &cases);
                        pairs.retain(|one| one.truth.is_some() && (one.is_full || mask != "full"));
                        let name = format!(
                            "{method},{CONTROL},{},{},{definition},{mask},{}",
                            series.event,
                            series.slot.cells(),
                            sample.name()
                        );
                        told(&name, (&compared, &method, series), &cases, &pairs);
                    }
                }
            }
        }
    }
}

const SAMPLE_NAMES: &str = "method,control,event,days,outing_h,from_h,to_h,cold,mask,sample";

/// Of the pairs, the control is on the second place.
fn told(pairs: &[DayPair]) -> [Vec<(UtcHour, f64, bool)>; 2] {
    [|one: &DayPair| one.candidate, |one: &DayPair| one.control].map(|share| {
        let pairs = pairs.iter();
        pairs
            .filter_map(|one| Some((one.start, share(one), one.truth?)))
            .collect()
    })
}

pub fn scores(found: &Findings) -> String {
    let mut text = format!(
        "{SAMPLE_NAMES},n_dates,n_truth,n_method,n_control,n_pairs,n_control_return,\
         n_short_history,n_short_moments,brier,brier_control,delta,gain\n"
    );
    for_each_sample(found, |name, (compared, method, series), cases, pairs| {
        let count =
            |is_there: fn(&DayCase) -> bool| cases.values().filter(|one| is_there(one)).count();
        let own = pairs.iter().filter(|one| !one.is_returned);
        let rows = own.filter_map(|one| compared.row(method, series, one.start));
        let short: Vec<_> = rows.map(short_moments).filter(|one| *one > 0).collect();
        let brier = Brier::of(pairs);
        let _ = writeln!(
            text,
            "{name},{},{},{},{},{},{},{},{},{},{},{},{}",
            cases.len(),
            count(|one| one.truth.is_some()),
            count(|one| one.candidate.is_some()),
            count(|one| one.control.is_some()),
            pairs.len(),
            pairs.iter().filter(|one| one.is_returned).count(),
            short.len(),
            short.iter().sum::<usize>(),
            number(brier.map(|one| one.candidate)),
            number(brier.map(|one| one.control)),
            number(brier.map(|one| one.delta())),
            number(brier.and_then(|one| one.gain())),
        );
    });
    text
}

/// The quota is the number of the signals of the control on the same dates.
pub fn signals(found: &Findings) -> String {
    let mut text = format!(
        "{SAMPLE_NAMES},cut,side,hits,false_alarms,misses,quiet,missed_share,false_share,\
         quota,found_at_quota\n"
    );
    for_each_sample(found, |name, _, _, pairs| {
        let sides = told(pairs);
        for cut in CUTS {
            let of = |told: &[(UtcHour, f64, bool)]| {
                Signals::of(told.iter().map(|one| (one.1, one.2)), cut)
            };
            let [_, control] = &sides;
            let control = of(control);
            let quota = control.hits + control.false_alarms;
            for (side, told) in ["method", "control"].iter().zip(&sides) {
                let one = of(told);
                let _ = writeln!(
                    text,
                    "{name},{cut:.2},{side},{},{},{},{},{},{},{quota},{}",
                    one.hits,
                    one.false_alarms,
                    one.misses,
                    one.quiet,
                    number(one.missed_share()),
                    number(one.false_share()),
                    found_at_quota(told, quota),
                );
            }
        }
    });
    text
}

pub fn bins_table(found: &Findings) -> String {
    let mut text = format!("{SAMPLE_NAMES},side,from,to,n,mean_share,frequency\n");
    for_each_sample(found, |name, _, _, pairs| {
        for (side, told) in ["method", "control"].iter().zip(told(pairs)) {
            let bins = bins(told.iter().map(|one| (one.1, one.2)));
            for (place, one) in bins.iter().enumerate() {
                let _ = writeln!(
                    text,
                    "{name},{side},{:.1},{:.1},{},{},{}",
                    place as f64 / 10.0,
                    (place + 1) as f64 / 10.0,
                    one.count,
                    number(one.mean()),
                    number(one.frequency()),
                );
            }
        }
    });
    text
}
