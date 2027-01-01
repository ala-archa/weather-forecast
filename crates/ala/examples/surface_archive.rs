//! The three guesses of the snow on the pictures of the research, by the rules of the
//! product. Prints summary numbers only.
//!
//! surface_archive <directory made by tools/surface_archive.py>

use std::collections::BTreeMap;
use std::fs;
use std::ops::Range;
use std::path::Path;

use ala::core::stations::{Drawing, interval_by};
use ala::core::surface::{
    Available, DAYS, Day, Outcome, Sight, Sights, Trial, compare, guessed_at, last_seen,
};
use ala::core::{Areas, ClassMap};
use ala::domain::{UtcHour, UtcInstant};
use ala::geo::{Frame, Grid, Zone};

mod common;

use common::{Result, Row, cell, table};

const CUT: Frame = Frame {
    west: 460_540,
    north: 4_709_820,
    cols: 252,
    rows: 252,
};
const GRID: (u32, u32) = (459_531, 4_710_825);
/// Rows and columns of the grid that the pictures cover, the area of the research.
const COVERED: Range<u32> = 34..201;
const FROZEN: &str = "2026-01-01T00:00:00Z";
const TRIED: (&str, &str) = ("2026-01-05T00:00:00Z", "2026-12-30T00:00:00Z");
const AS_OF: &str = "2026-12-31T00:00:00Z";
const BLOCK_DAYS: i64 = 10;
/// Numbers of the guesses in the errors.
const GUESSES: [&str; 3] = ["season", "last", "half"];
const PAIRS: [(usize, usize); 3] = [(2, 0), (2, 1), (1, 0)];

type Measure = fn(&ClassMap, Grid) -> Vec<Areas>;

fn main() -> Result<()> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [directory] = arguments.as_slice() else {
        return Err("give the directory with the pictures".into());
    };
    let directory = Path::new(directory);
    let measures: [(&str, Measure); 2] = [("area", ClassMap::areas), ("centre", ClassMap::centres)];
    for (measure, cells) in measures {
        for delay_h in [0, 2] {
            let all = sights(directory, cells, delay_h)?;
            println!("{measure}, simulated_available + {delay_h} h");
            if measure == "centre" && delay_h == 0 {
                repeat_research(directory, &all)?;
            }
            let sights = Sights::new(all)?;
            let (first, last) = (TRIED.0.parse()?, TRIED.1.parse()?);
            let days = compare(&sights, FROZEN.parse()?, (first, last), AS_OF.parse()?)?;
            tell(&days)?;
        }
    }
    Ok(())
}

/// Everything around them is unknown in every picture and would only dilute the shares.
fn covered(cells: Vec<Areas>) -> Vec<Areas> {
    let cells = Grid::cells().zip(cells);
    cells
        .filter(|(cell, _)| COVERED.contains(&cell.row()) && COVERED.contains(&cell.col()))
        .map(|(_, areas)| areas)
        .collect()
}

fn sights(directory: &Path, cells: Measure, delay_h: i64) -> Result<Vec<Sight>> {
    let grid = Grid::new(Zone::DEFAULT, GRID.0, GRID.1);
    let sight = |row: &Row| -> Result<Sight> {
        let codes = fs::read(directory.join(cell(row, "file")))?;
        let created: UtcInstant = cell(row, "created").parse()?;
        let id = cell(row, "id");
        let satellite = id.split('_').next().unwrap_or_default();
        Ok(Sight {
            // The catalog of the research has no name of the flight.
            picture: format!("{satellite} {}", cell(row, "t")),
            id: id.to_owned(),
            taken_at: cell(row, "t").parse()?,
            made_at: created,
            available: Available::Simulated(created.shifted(delay_h * 3600)?),
            cells: Some(covered(cells(&ClassMap::new(CUT, codes)?, grid))),
        })
    };
    let rows = table(directory, "scenes.csv")?;
    rows.iter().map(sight).collect()
}

/// The research has counted the cells that were seen within 240 hours before each guess.
/// It has done it by the centres, with the first picture of each date from May to October.
fn repeat_research(directory: &Path, all: &[Sight]) -> Result<()> {
    let mut first: BTreeMap<String, &Sight> = BTreeMap::new();
    for one in all {
        let date = one.taken_at.to_string()[..10].to_owned();
        if !("05"..="10").contains(&&date[5..7]) {
            continue;
        }
        let place = first.entry(date).or_insert(one);
        if (one.taken_at, &one.id) < (place.taken_at, &place.id) {
            *place = one;
        }
    }
    let sights = Sights::new(first.into_values().cloned().collect())?;
    let (mut same, mut all) = (0, 0);
    for row in table(directory, "runs.csv")? {
        let day: UtcHour = format!("{}T06:00:00Z", cell(&row, "date")).parse()?;
        let at = guessed_at(day, cell(&row, "d").parse()?)?;
        let last = last_seen(&sights.known(at), at);
        let share = last.iter().flatten().count() as f64 / COVERED.len().pow(2) as f64;
        let known: f64 = cell(&row, "known").parse()?;
        all += 1;
        same += usize::from((share - known).abs() < 1e-7);
    }
    println!("  cells seen lately as in the research: {same} of {all}");
    Ok(())
}

fn tell(days: &[Day]) -> Result<()> {
    let mut outcomes: BTreeMap<&str, usize> = BTreeMap::new();
    for day in days {
        *outcomes.entry(name(&day.outcome)).or_default() += 1;
    }
    println!("  days {}: {outcomes:?}", days.len());
    let judged: Vec<(UtcHour, &[Trial; 3])> = days
        .iter()
        .filter_map(|day| match &day.outcome {
            Outcome::Judged(trials) => Some((day.target, trials)),
            _ => None,
        })
        .collect();
    let mut pictures: Vec<_> = days
        .iter()
        .filter(|day| matches!(day.outcome, Outcome::Judged(_)))
        .filter_map(|day| day.id.as_deref())
        .collect();
    pictures.sort_unstable();
    pictures.dedup();
    let Some((first, _)) = judged.first() else {
        return Ok(());
    };
    println!("  judged pictures {}", pictures.len());
    for (number, lead) in DAYS.into_iter().enumerate() {
        let trials: Vec<(UtcHour, Trial)> = judged
            .iter()
            .filter_map(|(day, trials)| Some((*day, *trials.get(number)?)))
            .collect();
        let errors = mean_of(&trials, |trial| trial.errors);
        let replaced = mean(trials.iter().map(|(_, one)| one.replaced));
        let common = mean(trials.iter().map(|(_, one)| f64::from(one.common_m2) / 1e6));
        println!("  D{lead}: {errors:.5?}, replaced {replaced:.4}, common {common:.2} km2");
        for (one, other) in PAIRS {
            let of = |trial: &Trial| trial.errors[one] - trial.errors[other];
            let cases: Vec<_> = trials.iter().map(|(day, one)| (*day, of(one))).collect();
            let drawing = Drawing {
                days: BLOCK_DAYS,
                ..Drawing::default()
            };
            let (blocks, bounds) = interval_by(&drawing, *first, &cases, |cases| {
                (!cases.is_empty()).then(|| mean(cases.iter().map(|one| **one)))
            });
            let wins = cases.iter().filter(|(_, delta)| *delta < 0.0).count();
            println!(
                "    {} - {}: {:+.5} {bounds:+.5?}, better on {wins} of {} dates, {blocks} blocks",
                GUESSES[one],
                GUESSES[other],
                mean(cases.iter().map(|(_, delta)| *delta)),
                cases.len()
            );
        }
        let mut months: BTreeMap<String, Vec<(UtcHour, Trial)>> = BTreeMap::new();
        for (day, trial) in trials {
            let month = day.start().to_string()[5..7].to_owned();
            months.entry(month).or_default().push((day, trial));
        }
        for (month, trials) in months {
            let errors = mean_of(&trials, |trial| trial.errors);
            println!("    month {month}: {} dates, {errors:.4?}", trials.len());
        }
    }
    Ok(())
}

fn name(outcome: &Outcome) -> &'static str {
    match outcome {
        Outcome::NoPicture => "no picture",
        Outcome::Unusable => "unusable",
        Outcome::Hidden => "hidden",
        Outcome::NoSeason => "no usual share",
        Outcome::Judged(_) => "judged",
    }
}

fn mean(values: impl ExactSizeIterator<Item = f64>) -> f64 {
    let count = values.len() as f64;
    values.sum::<f64>() / count
}

fn mean_of(trials: &[(UtcHour, Trial)], of: fn(&Trial) -> [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|guess| mean(trials.iter().map(|(_, one)| of(one)[guess])))
}
