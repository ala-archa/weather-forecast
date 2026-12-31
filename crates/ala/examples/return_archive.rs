//! Two dates and two lengths of an outing in the archive of the research, J17, by the
//! rules of the product. Prints counts only and compares them with the table of the
//! research.
//!
//! return_archive <directory made by tools/observer_archive.py>

use std::collections::BTreeMap;
use std::path::Path;

use ala::core::{
    Chances, DriftWay, MEMBERS, Onset, Outing, PastError, RainFit, RegionChances, Window, at_least,
    drifts, either_independent, is_second_better,
};
use ala::domain::{UtcHour, UtcSecond};

mod common;

use common::{Result, Row, at, by_time, cell, dates, runs, table};

const HOUR_S: i64 = 3600;
const DAYS: (&str, &str) = ("2026-08-22T00:00:00Z", "2026-12-29T00:00:00Z");
/// Fits for 18 h by the lead, from ALGORITHM §3 of the addendum. Not for the product.
const LONG_FITS: [RainFit; 2] = [
    RainFit {
        bias: -2.094_015_857_973_416,
        slope: 1.589_895_019_279_239,
    },
    RainFit {
        bias: -2.073_708_038_651_250_5,
        slope: 1.567_819_915_476_949_4,
    },
];

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory] = arguments.as_slice() else {
        return Err("give the directory with the tables".into());
    };
    let directory = Path::new(directory);
    let starts = dates(DAYS)?;
    let days = Measured::read(directory)?;
    onsets(&days, &starts)?;

    let models = Models::read(directory)?;
    let mut fits = Vec::new();
    for row in table(directory, "rain_fit.csv")? {
        fits.push(RainFit {
            bias: cell(&row, "bias").parse()?,
            slope: cell(&row, "slope").parse()?,
        });
    }
    let mut shares = BTreeMap::new();
    for (hours, fits) in [(12, fits.as_slice()), (18, LONG_FITS.as_slice())] {
        for (lead, fit) in (1..=2).zip(fits) {
            for (start, one) in models.shares(&days, &starts, lead, hours, fit)? {
                shares.insert((hours, lead, start), one);
            }
        }
    }
    let expected = table(directory, "return.csv")?;
    let mut agreed = 0;
    for (is_region, scope) in [(false, "local"), (true, "regional")] {
        for margin in [0.0, 0.1] {
            let rows = decide(&days, &starts, &shares, is_region, margin)?;
            for (method, counts) in ["fixed", "plan12", "plan18"].iter().zip(rows) {
                println!("{scope} {margin} {method}: {counts:?}");
                let is_ours = |row: &&Row| {
                    cell(row, "scope") == scope
                        && cell(row, "method") == *method
                        && cell(row, "margin").parse() == Ok(margin)
                };
                let row = expected.iter().find(is_ours).ok_or("no such row")?;
                let names = ["n", "moved", "by18", "by24", "shifted", "saved", "lost"];
                let is_same = |(name, count): (&str, usize)| {
                    cell(row, name)
                        .parse::<f64>()
                        .is_ok_and(|one| one == count as f64)
                };
                agreed += usize::from(names.into_iter().zip(counts).all(is_same));
            }
        }
    }
    println!("rows as in the research: {agreed} of {}", expected.len());
    Ok(())
}

/// Everything by its time.
struct Measured {
    temperature: BTreeMap<UtcSecond, Row>,
    wind: BTreeMap<UtcSecond, Row>,
    reports: BTreeMap<UtcSecond, Row>,
}

impl Measured {
    fn read(directory: &Path) -> Result<Self> {
        let stations = table(directory, "stations.csv")?.into_iter();
        let wind = table(directory, "wind.csv")?.into_iter();
        let with_time = wind.map(|mut row| {
            let time = cell(&row, "utc").to_owned();
            row.insert("t".to_owned(), time);
            row
        });
        Ok(Self {
            temperature: by_time(stations.filter(|row| cell(row, "site") == "Adygene"))?,
            wind: by_time(with_time)?,
            reports: by_time(table(directory, "synop.csv")?)?,
        })
    }

    fn temperature(&self, time: &UtcSecond) -> Option<f64> {
        cell(self.temperature.get(time)?, "temp_c").parse().ok()
    }

    /// Wind, cold and the mark in every block of the hours from the start of the day.
    /// `None` is for what is not measured.
    fn answers(&self, start: UtcSecond, (from, to): (i64, i64)) -> Result<[Vec<Option<bool>>; 3]> {
        let ask = |hours: Vec<i64>, is_met: &dyn Fn(&UtcSecond) -> Option<bool>| {
            Ok::<_, Box<dyn std::error::Error>>(at(start, hours)?.iter().map(is_met).collect())
        };
        let wind = |time: &UtcSecond| {
            let gust = cell(self.wind.get(time)?, "gust").parse::<f64>();
            Some(gust.ok()? >= 15.0)
        };
        let mark = |time: &UtcSecond| {
            // The long reports are about 6 h, the others tell of the last hours apart.
            let is_long = time.unix() % (6 * HOUR_S) == 0;
            let name = if is_long { "mark" } else { "now_recent" };
            Some(cell(self.reports.get(time)?, name).parse::<f64>().ok()? > 0.0)
        };
        Ok([
            ask((from + 1..=to).collect(), &wind)?,
            ask((from..=to).step_by(3).collect(), &|time| {
                Some(self.temperature(time)? <= -10.0)
            })?,
            ask((from + 3..=to).step_by(3).collect(), &mark)?,
        ])
    }

    /// Only of what is measured whole.
    fn truth(&self, start: UtcSecond, hours: (i64, i64), is_region: bool) -> Result<Option<bool>> {
        let answers = self.answers(start, hours)?;
        let count = if is_region { 3 } else { 2 };
        let all: Vec<_> = answers.into_iter().take(count).flatten().collect();
        let is_full = all.iter().all(Option::is_some);
        Ok(at_least(1, &all).filter(|_| is_full))
    }
}

/// Bad weather after noon and after 18 of the local time.
fn onsets(days: &Measured, starts: &[UtcSecond]) -> Result<()> {
    for (name, whole, passed, last) in [
        ("after 12", (0, 12), (0, 6), (6, 12)),
        ("after 18", (0, 18), (0, 12), (12, 18)),
        (
            "after 18, the morning is forgotten",
            (0, 18),
            (6, 12),
            (12, 18),
        ),
    ] {
        let mut found = Vec::new();
        for &start in starts {
            if days.truth(start, whole, true)?.is_some() {
                let truth = |hours| days.truth(start, hours, true);
                found.push(Onset::of(truth(passed)?, truth(last)?));
            }
        }
        let count = |wanted| found.iter().filter(|one| **one == wanted).count();
        let (began, quiet) = (count(Onset::Began), count(Onset::Quiet));
        println!("{name}: {began} of {}", began + quiet);
    }
    Ok(())
}

/// Shares of wind or cold, and of these or the mark.
#[derive(Clone, Copy)]
struct Shares {
    local: f64,
    region: f64,
}

struct Models {
    fields: [BTreeMap<UtcSecond, Vec<Vec<f64>>>; 3],
}

impl Models {
    fn read(directory: &Path) -> Result<Self> {
        let read = |name| runs(directory, name);
        Ok(Self {
            fields: [read("T.csv")?, read("W.csv")?, read("P.csv")?],
        })
    }

    fn outing(&self, start: UtcSecond, lead: u32, hours: u32) -> Result<Outing> {
        let run = start.checked_add(-i64::from(lead) * 24 * HOUR_S)?;
        let cutoff = UtcHour::try_from(run.checked_add(12 * HOUR_S)?)?;
        // The first lead is of 3 h, and the outing begins at 00 UTC.
        let first = usize::try_from(lead)? * 8 - 1;
        let blocks = usize::try_from(hours)? / 3;
        let [temperature, wind, water] = &self.fields;
        let cut = |field: &BTreeMap<_, Vec<Vec<f64>>>, first: usize, count: usize, unit: f64| {
            let leads = field.get(&run)?.get(first..first + count)?;
            let member = |number: usize| -> Option<Vec<f64>> {
                let values = leads.iter().map(|lead| Some(lead.get(number)? * unit));
                values.collect()
            };
            (0..usize::from(MEMBERS))
                .map(member)
                .collect::<Option<Vec<_>>>()
        };
        let absent = "a run without a field";
        Ok(Outing {
            window: Window::after(cutoff, lead, 6, hours).ok_or("no such window")?,
            temperature: Ok(cut(temperature, first, blocks + 1, 1.0).ok_or(absent)?),
            gust: Ok(cut(wind, first + 1, blocks, 1.0).ok_or(absent)?),
            water: Ok(cut(water, first + 1, blocks, 10_800.0).ok_or(absent)?),
        })
    }

    /// The temperature after the last three weeks and the mark by the fit of the length.
    fn shares(
        &self,
        days: &Measured,
        starts: &[UtcSecond],
        lead: u32,
        hours: u32,
        fit: &RainFit,
    ) -> Result<BTreeMap<UtcSecond, Shares>> {
        let mut past = Vec::new();
        let mut outings = Vec::new();
        for &start in starts {
            let outing = self.outing(start, lead, hours)?;
            let members = outing
                .temperature
                .as_deref()
                .map_err(|_| "no temperature")?;
            for (slot, time) in outing.window.moments().into_iter().enumerate() {
                let sum: f64 = members.iter().filter_map(|member| member.get(slot)).sum();
                past.extend(days.temperature(&time).map(|measured| PastError {
                    days: lead,
                    time,
                    error: measured - sum / f64::from(MEMBERS),
                }));
            }
            outings.push((start, outing));
        }
        let mut found = BTreeMap::new();
        for (start, outing) in outings {
            let drifts = drifts(outing.window, lead, &past);
            let outing = outing.with_drift(0.0, &drifts, DriftWay::T21);
            let outing = outing.ok_or("no temperature")?;
            let votes = Chances::of(&outing).wind_or_cold.ok_or("no votes")?;
            let mark = RegionChances::of(&outing, fit).ok_or("no mark")?.mark;
            let local = votes.share();
            let region = either_independent(local, mark).ok_or("not a share")?;
            found.insert(start, Shares { local, region });
        }
        Ok(found)
    }
}

/// Pairs, second dates, bad outings until 18 and until midnight, choices unlike that for
/// 12 h, better and worse of them. For the first date, and the choices for 12 and 18 h.
fn decide(
    days: &Measured,
    starts: &[UtcSecond],
    shares: &BTreeMap<(u32, u32, UtcSecond), Shares>,
    is_region: bool,
    margin: f64,
) -> Result<[[usize; 7]; 3]> {
    let mut counts = [[0; 7]; 3];
    for pair in starts.windows(2) {
        let [first, second] = pair else { continue };
        let truth = |start: &UtcSecond, hours| days.truth(*start, (0, hours), is_region);
        let (Some(a), Some(b)) = (truth(first, 18)?, truth(second, 18)?) else {
            continue;
        };
        let (Some(c), Some(d)) = (truth(first, 12)?, truth(second, 12)?) else {
            return Err("the long outing is known and the short one is not".into());
        };
        let (long, short) = ([a, b], [c, d]);
        let choose = |hours: u32| {
            let share = |(lead, start): (u32, &UtcSecond)| {
                let one = shares.get(&(hours, lead, *start))?;
                Some(if is_region { one.region } else { one.local })
            };
            let pair = [(1, first), (2, second)].map(share);
            is_second_better(pair, margin).ok_or("not a pair")
        };
        let (by_12, by_18) = (choose(12)?, choose(18)?);
        let of = |truth: [bool; 2], is_second: bool| if is_second { truth[1] } else { truth[0] };
        for (counts, chosen) in counts.iter_mut().zip([false, by_12, by_18]) {
            let (ours, control) = (of(long, chosen), of(long, by_12));
            let tests = [
                true,
                chosen,
                of(short, chosen),
                ours,
                chosen != by_12,
                !ours && control,
                ours && !control,
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += usize::from(test);
            }
        }
    }
    Ok(counts)
}
