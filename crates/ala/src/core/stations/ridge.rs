//! Regularized linear model of the errors that a forecast has at one station. It is
//! learned apart from the forecasts and changes none of them.

use std::collections::{BTreeMap, BTreeSet};
use std::f64::consts::TAU;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::control::{Control, controls};
use super::site::Site;
use super::trial::{Duel, Judged, judge};
use super::{GAP_H, LEADS, is_enough};
use crate::domain::{Sha256Digest, UtcHour, UtcOffset};

/// Changes whenever a fact is added, moved or found in another way.
pub const FACTS_VERSION: u32 = 1;
/// Facts of a row, all known at its cutoff.
pub const FACTS: [&str; 5] = [
    "day_sin",
    "day_cos",
    "told_c",
    "month_error_c",
    "fresh_error_c",
];
const COUNT: usize = FACTS.len();

/// Strengths that are tried, from the weakest one. Per row, so they do not depend on the
/// length of the training.
pub const STRENGTHS: [f64; 4] = [0.001, 0.01, 0.1, 1.0];
/// Per cent of the cutoffs that the strength is tried with, the last ones.
const TRIED_PER_CENT: usize = 25;

/// One hour of the past.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Row {
    pub cutoff: UtcHour,
    pub facts: [f64; COUNT],
    /// Measurement minus the forecast.
    pub rest: f64,
    /// Of the forecast.
    pub series: Sha256Digest,
}

/// Facts at a cutoff out of what was known then. Absent when any of them is: a missing
/// error is not an error of zero.
pub fn facts(site: &Site, lead: u32, cutoff: UtcHour) -> Option<[f64; COUNT]> {
    let target = cutoff.checked_add(i64::from(lead)).ok()?;
    let told = site.told(lead, target)?;
    let part = target.start().unix().rem_euclid(86_400) as f64 / 86_400.0;
    let (sin, cos) = (part * TAU).sin_cos();
    let month = site.month(lead, cutoff, cutoff)?;
    let fresh = site.fresh(cutoff, cutoff)?.value;
    Some([sin, cos, told.value, month, fresh])
}

/// Rows whose measurements were known by the end of the training.
pub fn rows(site: &Site, lead: u32, cutoffs: &[UtcHour], until: UtcHour) -> Vec<Row> {
    let row = |&cutoff: &UtcHour| {
        let target = cutoff.checked_add(i64::from(lead)).ok()?;
        let truth = site.known(target, until)?.value;
        Some(Row {
            cutoff,
            facts: facts(site, lead, cutoff)?,
            rest: truth - site.told(lead, target)?.value,
            series: site.told(lead, target)?.series,
        })
    };
    let past = cutoffs.iter().filter(|cutoff| **cutoff < until);
    past.filter_map(row).collect()
}

/// Model of one lead.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Line {
    /// Mean and spread of every fact in the training.
    pub means: [f64; COUNT],
    pub spreads: [f64; COUNT],
    pub weights: [f64; COUNT],
    /// Mean of what is left of the measurements without the forecast.
    pub level: f64,
    /// The largest correction, as large as the largest error of the training.
    pub limit: f64,
    pub strength: f64,
    pub rows: usize,
    /// Series of forecasts that it was learned from. Errors of another one are unknown.
    pub series: BTreeSet<Sha256Digest>,
}

impl Line {
    /// To be added to the forecast.
    pub fn correction(&self, facts: &[f64; COUNT]) -> Option<f64> {
        let parts = self.means.iter().zip(&self.spreads).zip(&self.weights);
        let sum: f64 = facts
            .iter()
            .zip(parts)
            .map(|(fact, ((mean, spread), weight))| (fact - mean) / spread * weight)
            .sum();
        let found = self.level + sum;
        found
            .is_finite()
            .then(|| found.clamp(-self.limit, self.limit))
    }
}

#[derive(Debug, Clone, PartialEq, Error)]
pub enum FitError {
    #[error("{0} rows are too few")]
    TooFew(usize),
    /// Nothing can be learned from it, and in the forecast it could be anything.
    #[error("{0} is always the same")]
    Constant(&'static str),
    #[error("the numbers do not allow an answer")]
    Unsolvable,
}

/// Learns from all rows with the strength that was the best in the last quarter of them.
/// Nothing but the rows takes part.
pub fn fit(rows: &[Row]) -> Result<Line, FitError> {
    let cutoffs: BTreeSet<UtcHour> = rows.iter().map(|row| row.cutoff).collect();
    if !is_enough(&cutoffs) {
        return Err(FitError::TooFew(cutoffs.len()));
    }
    let place = cutoffs.len() * (100 - TRIED_PER_CENT) / 100;
    let from = cutoffs.iter().nth(place).ok_or(FitError::Unsolvable)?;
    let is_early = |row: &&Row| from.hours_since(row.cutoff) >= GAP_H;
    let early: Vec<Row> = rows.iter().filter(is_early).copied().collect();
    let late: Vec<Row> = rows
        .iter()
        .filter(|row| row.cutoff >= *from)
        .copied()
        .collect();
    let mut best: Option<(f64, f64)> = None;
    for strength in STRENGTHS {
        let line = solve(&early, strength)?;
        let errors: Option<Vec<f64>> = late
            .iter()
            .map(|row| Some((row.rest - line.correction(&row.facts)?).abs()))
            .collect();
        let errors = errors.ok_or(FitError::Unsolvable)?;
        let mae = errors.iter().sum::<f64>() / errors.len() as f64;
        // Of equal ones the stronger is the simpler model.
        if best.is_none_or(|(least, _)| mae <= least) {
            best = Some((mae, strength));
        }
    }
    let (_, strength) = best.ok_or(FitError::Unsolvable)?;
    solve(rows, strength)
}

fn solve(rows: &[Row], strength: f64) -> Result<Line, FitError> {
    let count = rows.len() as f64;
    let mean = |value: &dyn Fn(&Row) -> f64| rows.iter().map(value).sum::<f64>() / count;
    let of = |number: usize| move |row: &Row| row.facts.get(number).copied().unwrap_or(f64::NAN);
    let level = mean(&|row| row.rest);
    let (mut means, mut spreads) = ([0.0; COUNT], [0.0; COUNT]);
    for (number, name) in FACTS.into_iter().enumerate() {
        let fact = of(number);
        let middle = mean(&fact);
        let spread = mean(&|row| (fact(row) - middle).powi(2)).sqrt();
        // Also when it is not a number.
        if !(spread > 1e-9 && spread.is_finite()) {
            return Err(FitError::Constant(name));
        }
        means[number] = middle;
        spreads[number] = spread;
    }
    let scaled = |row: &Row, number: usize| (of(number)(row) - means[number]) / spreads[number];
    // Normal equations with the right side in the last column.
    let mut table = [[0.0; COUNT + 1]; COUNT];
    for (line, cells) in table.iter_mut().enumerate() {
        for (column, cell) in cells.iter_mut().enumerate() {
            *cell = if column < COUNT {
                mean(&|row| scaled(row, line) * scaled(row, column))
            } else {
                mean(&|row| scaled(row, line) * (row.rest - level))
            };
        }
        cells[line] += strength;
    }
    let weights = eliminate(table).ok_or(FitError::Unsolvable)?;
    let limit = rows.iter().map(|row| row.rest.abs()).fold(0.0, f64::max);
    let line = Line {
        means,
        spreads,
        weights,
        level,
        limit,
        strength,
        rows: rows.len(),
        series: rows.iter().map(|row| row.series).collect(),
    };
    let is_known = level.is_finite() && weights.iter().all(|one| one.is_finite());
    if is_known {
        Ok(line)
    } else {
        Err(FitError::Unsolvable)
    }
}

/// The matrix is symmetric and positive, so its diagonal is always good to divide by.
fn eliminate(mut table: [[f64; COUNT + 1]; COUNT]) -> Option<[f64; COUNT]> {
    for step in 0..COUNT {
        let pivot = table[step];
        if pivot[step].is_nan() || pivot[step] <= 0.0 {
            return None;
        }
        for (line, cells) in table.iter_mut().enumerate() {
            if line != step {
                let factor = cells[step] / pivot[step];
                for (cell, own) in cells.iter_mut().zip(pivot) {
                    *cell -= factor * own;
                }
            }
        }
    }
    let mut weights = [0.0; COUNT];
    for (line, weight) in weights.iter_mut().enumerate() {
        *weight = table[line][COUNT] / table[line][line];
    }
    Some(weights)
}

/// Everything that is needed to repeat the training and to refuse the model where it does
/// not belong.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Trained {
    /// Facts by their order and the version of their calculation.
    pub facts: Vec<String>,
    pub facts_version: u32,
    /// Composition whose errors were learned.
    pub variant: String,
    pub station: String,
    pub station_version: Sha256Digest,
    /// Cutoffs of the training: from the first one, and everything known by the last one.
    pub from: UtcHour,
    pub until: UtcHour,
    /// Of all rows of all leads.
    pub rows_sha256: Sha256Digest,
    /// Program that has learned it.
    pub program: String,
    pub lines: BTreeMap<u32, Line>,
    /// What the model has to beat, chosen before anything later was seen.
    pub controls: BTreeMap<u32, Control>,
}

/// What a forecast wants to be corrected with.
#[derive(Debug, Clone, Copy)]
pub struct Wanted<'a> {
    pub variant: &'a str,
    pub station: &'a str,
    pub station_version: Sha256Digest,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the model is for another {0}")]
pub struct Incompatible(pub &'static str);

impl Trained {
    /// Learns every lead by itself. A lead that cannot be learned has no line, its reason
    /// is told beside.
    pub fn learn(
        site: &Site,
        wanted: Wanted<'_>,
        (from, until): (UtcHour, UtcHour),
        program: String,
    ) -> Result<(Self, BTreeMap<u32, FitError>), serde_json::Error> {
        let count = u32::try_from(until.hours_since(from)).unwrap_or(0);
        let cutoffs: Vec<UtcHour> = from.range(count).into_iter().flatten().collect();
        let (mut lines, mut failures) = (BTreeMap::new(), BTreeMap::new());
        let mut all = Vec::new();
        for lead in LEADS {
            let rows = rows(site, lead, &cutoffs, until);
            match fit(&rows) {
                Ok(line) => {
                    lines.insert(lead, line);
                }
                Err(error) => {
                    failures.insert(lead, error);
                }
            }
            all.push((lead, rows));
        }
        let trained = Self {
            facts: FACTS.map(str::to_owned).to_vec(),
            facts_version: FACTS_VERSION,
            variant: wanted.variant.to_owned(),
            station: wanted.station.to_owned(),
            station_version: wanted.station_version,
            from,
            until,
            rows_sha256: Sha256Digest::of(&serde_json::to_vec(&all)?),
            program,
            lines,
            controls: controls(site, &cutoffs, until),
        };
        Ok((trained, failures))
    }

    /// Refuses a model of other facts, another composition or another place. Nothing is
    /// guessed: the forecast stays as it is then.
    pub fn check(&self, wanted: Wanted<'_>) -> Result<(), Incompatible> {
        let of = |is_same: bool, what| {
            if is_same {
                Ok(())
            } else {
                Err(Incompatible(what))
            }
        };
        of(
            self.facts == FACTS && self.facts_version == FACTS_VERSION,
            "set of facts",
        )?;
        of(self.variant == wanted.variant, "composition")?;
        of(self.station == wanted.station, "station")?;
        of(
            self.station_version == wanted.station_version,
            "place of the station",
        )
    }

    /// Compares the model with its control at the cutoffs after the training and the gap,
    /// out of what is known at `at`. Where the model has no answer the control stays.
    /// Nothing for a lead without a line or a control.
    pub fn judge(&self, site: &Site, lead: u32, at: UtcHour, local: UtcOffset) -> Option<Judged> {
        self.lines.get(&lead)?;
        let control = self.controls.get(&lead)?.method;
        let from = self.until.checked_add(GAP_H).ok()?;
        let count = u32::try_from(at.hours_since(from)).unwrap_or(0);
        let duel = |cutoff: UtcHour| {
            let target = cutoff.checked_add(i64::from(lead)).ok()?;
            let truth = site.known(target, at)?.value;
            let control = control.told(site, lead, cutoff)?;
            let correction = self.correction(site, lead, cutoff);
            let method = match correction {
                Some(correction) => site.told(lead, target)?.value + correction,
                None => control,
            };
            Some(Duel {
                target,
                method,
                control,
                truth,
            })
        };
        let cutoffs = from.range(count).into_iter().flatten();
        let duels: Vec<Duel> = cutoffs.filter_map(duel).collect();
        Some(judge(from, &duels, &site.measured(at), local))
    }

    /// Correction of a forecast that was made after the training and a gap. Absent when a
    /// fact or a line is, or when the forecast is of a series that was not learned.
    pub fn correction(&self, site: &Site, lead: u32, cutoff: UtcHour) -> Option<f64> {
        if cutoff.hours_since(self.until) < GAP_H {
            return None;
        }
        let line = self.lines.get(&lead)?;
        let target = cutoff.checked_add(i64::from(lead)).ok()?;
        let is_known = line.series.contains(&site.told(lead, target)?.series);
        line.correction(&facts(site, lead, cutoff)?)
            .filter(|_| is_known)
    }
}

#[cfg(test)]
mod tests {
    use super::super::control::Simple;
    use super::super::site::{Measured, Told, Version};
    use super::*;
    use crate::domain::UtcInstant;

    const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

    const LEAD: u32 = 3;
    const HOURS: i64 = 45 * 24;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-11-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn noise(number: i64, salt: i64) -> f64 {
        let wild = (number as f64 * 12.9898 + salt as f64 * 78.233).sin() * 43_758.545;
        2.0 * wild.rem_euclid(1.0) - 1.0
    }

    /// The error of the forecast repeats 0.6 of that of 4 hours ago and has a part that
    /// follows the warmth of the forecast.
    fn site(change: impl Fn(i64) -> f64) -> Site {
        let mut site = Site::default();
        let mut errors = [0.0; 4];
        for valid in 0..HOURS {
            let told = 8.0 * noise(valid, 3);
            let error = 0.6 * errors[0] + 0.25 * told + 0.5 + 0.2 * noise(valid, 5);
            errors.rotate_left(1);
            errors[3] = error;
            for lead in [1, LEAD] {
                let told = Told {
                    frozen_at: UtcInstant::from(hour(valid - i64::from(lead)).start()),
                    value: told,
                    series: Sha256Digest::of(b"one"),
                };
                site.tell(lead, hour(valid), told);
            }
            let measured = Some(Measured {
                observed_at: hour(valid).start().into(),
                value: told + error + change(valid),
                instrument: 1,
            });
            let since = hour(valid + 1);
            site.learn(hour(valid), Version { since, measured });
        }
        site
    }

    fn wanted() -> Wanted<'static> {
        Wanted {
            variant: "trio/nearest/k65",
            station: "hut",
            station_version: Sha256Digest::of(b"place"),
        }
    }

    const UNTIL: i64 = 35 * 24;

    fn learned(site: &Site) -> (Trained, BTreeMap<u32, FitError>) {
        let span = (hour(0), hour(UNTIL));
        Trained::learn(site, wanted(), span, "test".to_owned()).unwrap()
    }

    #[test]
    fn errors_that_can_be_foreseen_become_smaller() {
        let site = site(|_| 0.0);
        let (model, failures) = learned(&site);
        assert_eq!(model.lines.keys().collect::<Vec<_>>(), [&1, &3]);
        // Nobody has told these hours.
        assert_eq!(failures.keys().collect::<Vec<_>>(), [&6, &12, &24]);
        assert!(failures.values().all(|one| *one == FitError::TooFew(0)));
        let line = &model.lines[&LEAD];
        // Clear errors need no more than the weakest strength.
        assert_eq!(line.strength, STRENGTHS[0]);
        // The first target with 240 errors that are old enough is the hour 335, and the last
        // one has to be known at the end.
        assert_eq!(line.rows as i64, UNTIL - 335);
        let (mut before, mut after, mut count) = (0.0, 0.0, 0.0);
        for number in UNTIL + 96..HOURS - 3 {
            let told = site.told(LEAD, hour(number + 3)).unwrap().value;
            let truth = site.known(hour(number + 3), hour(HOURS)).unwrap().value;
            let correction = model.correction(&site, LEAD, hour(number)).unwrap();
            before += (truth - told).abs();
            after += (truth - told - correction).abs();
            count += 1.0;
        }
        assert!(before / count > 0.9, "{}", before / count);
        assert!(after / count < 0.25, "{}", after / count);
    }

    #[test]
    fn what_came_after_the_training_changes_nothing() {
        let usual = learned(&site(|_| 0.0));
        // Measurements of the last hour of the training are known only after it.
        let other = learned(&site(|valid| if valid < UNTIL { 0.0 } else { 50.0 }));
        assert_eq!(usual, other);
        let earlier = learned(&site(|valid| if valid < UNTIL - 1 { 0.0 } else { 50.0 }));
        assert_ne!(usual.0.rows_sha256, earlier.0.rows_sha256);
    }

    #[test]
    fn model_is_judged_against_the_control_of_its_training() {
        let site = site(|_| 0.0);
        let (mut model, _) = learned(&site);
        assert_eq!(
            model.controls.keys().collect::<Vec<_>>(),
            model.lines.keys().collect::<Vec<_>>()
        );
        let judged = model.judge(&site, LEAD, hour(HOURS), BISHKEK).unwrap();
        // The cutoffs from the gap on whose targets are known.
        assert_eq!(judged.hours as i64, HOURS - UNTIL - 96 - 3);
        let (own, control) = judged.mae.unwrap();
        assert!(own < 0.25 && control > 0.8, "{own} {control}");
        // Good, but five days are nothing.
        assert_eq!(
            judged.decision,
            crate::core::stations::Decision::Insufficient
        );
        assert_eq!(model.judge(&site, 6, hour(HOURS), BISHKEK), None);
        let early = model.judge(&site, LEAD, hour(UNTIL + 96), BISHKEK).unwrap();
        assert_eq!((early.hours, early.mae), (0, None));

        // It is the one that was kept, whatever would be the best now.
        let kept = model.controls.get_mut(&LEAD).unwrap();
        let other = match kept.method {
            Simple::Raw => Simple::Month,
            _ => Simple::Raw,
        };
        kept.method = other;
        let again = model.judge(&site, LEAD, hour(HOURS), BISHKEK).unwrap();
        assert_ne!(again.mae.unwrap().1, control);
        model.controls.get_mut(&LEAD).unwrap().method = Simple::Month;
        let control = model
            .judge(&site, LEAD, hour(HOURS), BISHKEK)
            .unwrap()
            .mae
            .unwrap()
            .1;

        // Where the model has nothing to say the control stays.
        model.lines.get_mut(&LEAD).unwrap().series.clear();
        let silent = model.judge(&site, LEAD, hour(HOURS), BISHKEK).unwrap();
        assert_eq!(silent.mae, Some((control, control)));
        model.controls.clear();
        assert_eq!(model.judge(&site, LEAD, hour(HOURS), BISHKEK), None);
    }

    #[test]
    fn forecast_too_near_to_the_training_is_left_alone() {
        let site = site(|_| 0.0);
        let (mut model, _) = learned(&site);
        let of = |model: &Trained, number| model.correction(&site, LEAD, hour(number));
        assert_eq!(of(&model, UNTIL + 95), None);
        assert!(of(&model, UNTIL + 96).is_some());
        assert_eq!(model.correction(&site, 6, hour(UNTIL + 96)), None);
        // Without the last error a fact is missing.
        let mut silent = site.clone();
        for back in 1..=2 {
            let since = hour(UNTIL + 90);
            let version = Version {
                since,
                measured: None,
            };
            silent.learn(hour(UNTIL + 96 - back), version);
            let version = Version {
                since: hour(UNTIL + 96),
                measured: None,
            };
            silent.learn(hour(UNTIL + 96 - back), version);
        }
        assert_eq!(model.correction(&silent, LEAD, hour(UNTIL + 96)), None);
        model.lines.get_mut(&LEAD).unwrap().series = BTreeSet::new();
        assert_eq!(of(&model, UNTIL + 96), None);
    }

    #[test]
    fn correction_is_never_larger_than_the_errors_that_were_seen() {
        let (model, _) = learned(&site(|_| 0.0));
        let line = &model.lines[&LEAD];
        assert!((1.0..10.0).contains(&line.limit), "{}", line.limit);
        let facts = |told| [0.0, 1.0, told, 0.0, 0.0];
        assert_eq!(line.correction(&facts(1e6)), Some(line.limit));
        assert_eq!(line.correction(&facts(-1e6)), Some(-line.limit));
        assert_eq!(line.correction(&facts(f64::NAN)), None);
    }

    fn row(number: i64, told: f64, rest: f64) -> Row {
        let part = number as f64 / 24.0 * TAU;
        Row {
            cutoff: hour(number),
            facts: [
                part.sin(),
                part.cos(),
                told,
                noise(number, 1),
                noise(number, 2),
            ],
            rest,
            series: Sha256Digest::of(b"one"),
        }
    }

    #[test]
    fn stronger_model_is_taken_when_the_errors_mean_nothing() {
        // What was true in the first part is not in the last one.
        let rows: Vec<_> = (0..720)
            .map(|number| {
                let told = noise(number, 3);
                row(
                    number,
                    told,
                    if number < 540 {
                        2.0 * told
                    } else {
                        -0.1 * told
                    },
                )
            })
            .collect();
        assert_eq!(fit(&rows).unwrap().strength, 1.0);
        // Rows that would explain themselves if they had been learned from before the trial.
        let rows: Vec<_> = (0..720)
            .map(|number| {
                let told = noise(number, 3);
                if number < 540 {
                    row(number, told, 2.0 * told)
                } else {
                    row(number, 10.0 * told, -10.0 * told)
                }
            })
            .collect();
        assert_eq!(fit(&rows).unwrap().strength, 1.0);
        // A single strength is a plain ridge: half of the weight at strength 1.
        let rows: Vec<_> = (0..240)
            .map(|number| row(number, noise(number, 3), 2.0 * noise(number, 3)))
            .collect();
        let line = solve(&rows, 1.0).unwrap();
        let expected = 2.0 * line.spreads[2] / 2.0;
        assert!((line.weights[2] - expected).abs() < 0.05, "{line:?}");
    }

    #[test]
    fn too_little_or_dull_data_give_no_model() {
        let rows: Vec<_> = (0..240).map(|one| row(one, noise(one, 3), 1.0)).collect();
        assert!(fit(&rows).is_ok());
        assert_eq!(fit(&rows[1..]), Err(FitError::TooFew(239)));
        let dull: Vec<_> = (0..240).map(|one| row(one, 5.0, 1.0)).collect();
        assert_eq!(fit(&dull), Err(FitError::Constant("told_c")));
        let mut wild = rows;
        wild[7].rest = f64::NAN;
        assert_eq!(fit(&wild), Err(FitError::Unsolvable));
    }

    #[test]
    fn model_of_something_else_is_refused() {
        let (model, _) = learned(&site(|_| 0.0));
        assert_eq!(model.check(wanted()), Ok(()));
        let what = |model: &Trained, wanted| model.check(wanted).unwrap_err().0;
        let other = Wanted {
            variant: "trioai/nearest/k65",
            ..wanted()
        };
        assert_eq!(what(&model, other), "composition");
        let other = Wanted {
            station: "isoc/Golubin",
            ..wanted()
        };
        assert_eq!(what(&model, other), "station");
        let other = Wanted {
            station_version: Sha256Digest::of(b"moved"),
            ..wanted()
        };
        assert_eq!(what(&model, other), "place of the station");
        let mut changed = model.clone();
        changed.facts_version += 1;
        assert_eq!(what(&changed, wanted()), "set of facts");
        let mut changed = model;
        changed.facts.swap(0, 1);
        assert_eq!(what(&changed, wanted()), "set of facts");
    }
}
