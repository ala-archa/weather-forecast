//! Repeats the learned corrections of the archive with the tables of the addendum. The
//! arrivals there are assumed, so it checks only the arithmetic.

#![allow(clippy::unwrap_used)]

use std::collections::{BTreeMap, VecDeque};
use std::fs;

use ala::core::{Case, ColdCase, Learned, Outcome, PastPair, SampleKind, cold_risk, cold_spells};
use ala::core::{learned, score};
use ala::domain::{UtcHour, UtcOffset, UtcSecond};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference"
);
const HUT_M: f64 = 3370.0;
const LAPSE_C_M: f64 = 0.0065;
const COLD: f64 = -10.0;

fn table(name: &str) -> Vec<Vec<String>> {
    let text = fs::read_to_string(format!("{DIR}/{name}")).unwrap();
    let rows = text.lines().skip(1);
    rows.map(|line| line.split(',').map(str::to_owned).collect())
        .collect()
}

struct Row {
    target: UtcHour,
    truth: Option<f64>,
    models: Vec<Option<f64>>,
}

fn rows(day: i64) -> Vec<Row> {
    let heights = table("grid.csv");
    let heights: Vec<f64> = heights.iter().map(|row| row[3].parse().unwrap()).collect();
    let of_day = table("days.csv")
        .into_iter()
        .filter(|row| row[1] == day.to_string());
    let row = |row: Vec<String>| {
        let unix = row[0].parse::<i64>().unwrap() * 3600;
        let models = row[3..].iter().zip(&heights).map(|(cell, height)| {
            let celsius: Option<f64> = cell.parse().ok();
            celsius.map(|celsius| celsius - LAPSE_C_M * (HUT_M - height))
        });
        Row {
            target: UtcSecond::from_unix(unix).unwrap().try_into().unwrap(),
            truth: row[2].parse().ok(),
            models: models.collect(),
        }
    };
    of_day.map(row).collect()
}

/// What a method has made of an hour that is judged.
struct Judged {
    target: UtcHour,
    truth: f64,
    raw: f64,
    /// Zero where the uncorrected value stays.
    bias: f64,
    is_applied: bool,
}

/// The errors come from all hours of the series since 2025, those of 2026 are judged
/// where all five models are there.
fn judged(rows: &[Row], day: i64, columns: &[usize], way: Option<Learned>) -> Vec<Judged> {
    let first: UtcHour = "2026-01-01T00:00:00Z".parse().unwrap();
    let mut past = VecDeque::new();
    let mut found = Vec::new();
    for row in rows {
        let sum: Option<f64> = columns.iter().map(|column| row.models[*column]).sum();
        let (Some(truth), Some(sum)) = (row.truth, sum) else {
            continue;
        };
        let (raw, target) = (sum / columns.len() as f64, row.target);
        while past
            .front()
            .is_some_and(|one: &PastPair| target.hours_since(one.valid) > 815)
        {
            past.pop_front();
        }
        if target >= first && row.models.iter().all(Option::is_some) {
            let cutoff = target.checked_add(-24 * day).unwrap();
            let correction = way.map(|way| learned(way, target, cutoff, past.make_contiguous()));
            let outcome = correction.as_ref().map(|one| one.outcome);
            assert!(!matches!(
                outcome,
                Some(Outcome::Conflict | Outcome::Invalid)
            ));
            let bias = correction.and_then(|one| one.bias);
            assert_eq!(bias.is_some(), outcome == Some(Outcome::Applied));
            found.push(Judged {
                target,
                truth,
                raw,
                bias: bias.unwrap_or(0.0),
                is_applied: bias.is_some(),
            });
        }
        past.push_back(PastPair {
            valid: target,
            ready_at: target.start().into(),
            forecast: raw,
            measured: truth,
        });
    }
    found
}

/// Checks the nine rows of one day and returns how many of them had numbers of the cold.
fn check(day: i64) -> usize {
    let rows = rows(day);
    let measured: BTreeMap<_, _> = rows
        .iter()
        .filter_map(|row| Some((row.target, row.truth?)))
        .collect();
    let spells = cold_spells(&measured, COLD);
    let (mut checked, mut with_cold) = (0, 0);
    let expected = table("expected.csv").into_iter();
    for row in expected.filter(|row| row[0] == day.to_string()) {
        // GFS, ICON, IFS 0.25, IFS 9 km, AIFS.
        let columns: &[usize] = match row[1].as_str() {
            "Trio" => &[0, 1, 3],
            "TrioAI" => &[0, 1, 4],
            _ => &[4],
        };
        let way = Learned::ALL.into_iter().find(|way| way.id() == row[2]);
        assert_eq!(way.is_none(), row[2] == "static");
        let judged = judged(&rows, day, columns, way);
        let forecast = |one: &Judged| one.raw - one.bias;

        let cases = judged.iter().map(|one| Case {
            target: one.target,
            forecast: Some(forecast(one)),
            control: Some(one.raw),
            truth: Some(one.truth),
        });
        let found = score(SampleKind::Paired, &cases.collect::<Vec<_>>(), BISHKEK);
        let applied = judged.iter().filter(|one| one.is_applied).count();
        assert_eq!(
            [found.pairs, applied].map(|one| one.to_string()),
            row[3..5],
            "{row:?}"
        );
        let errors = found.errors.unwrap();
        for (found, expected) in [errors.mae, errors.bias].iter().zip(&row[5..7]) {
            let expected: f64 = expected.parse().unwrap();
            assert!((found - expected).abs() < 1e-6, "{row:?} {errors:?}");
        }

        let risk = |forecast: &dyn Fn(&Judged) -> f64| {
            let cases = judged.iter().map(|one| ColdCase {
                target: one.target,
                forecast: Some(forecast(one)),
                truth: Some(one.truth),
            });
            cold_risk(&cases.collect::<Vec<_>>(), &spells, COLD)
        };
        // The numbers were published with another order of the operations.
        let published = risk(&|one| one.truth + ((one.raw - one.truth) - one.bias));
        if !row[7].is_empty() {
            let found = [published.cold, published.missed, published.made_up];
            assert_eq!(found.map(|one| one.to_string()), row[7..10], "{row:?}");
            with_cold += 1;
        }
        // The forecast itself never sees the measurement, one hour stands on the edge.
        let own = risk(&forecast);
        let is_edge = row[..3] == ["2", "TrioAI", "hour30d"];
        assert_eq!(own.missed, published.missed, "{row:?}");
        assert_eq!(
            own.made_up.abs_diff(published.made_up),
            usize::from(is_edge)
        );
        // All complete spells of 2026 have their forecasts.
        assert_eq!(own.spells, 47);
        if way.is_some() {
            // Every correction brings the mean error down, and that is not enough: those
            // of a series that was too cold miss more of the cold.
            let raw = risk(&|one| one.raw);
            assert!(errors.mae < found.control_errors.unwrap().mae);
            assert_eq!(own.missed > raw.missed, row[1] != "AIFS", "{row:?}");
            assert_eq!(own.spells_missed > raw.spells_missed, row[1] != "AIFS");
        }
        checked += 1;
    }
    assert_eq!(checked, 9);
    with_cold
}

#[test]
fn t03_first_day_is_the_published_one() {
    assert_eq!(check(1), 6);
}

#[test]
fn t03_second_day_is_the_published_one() {
    assert_eq!(check(2), 6);
}

#[test]
fn t03_third_day_is_the_published_one() {
    assert_eq!(check(3), 6);
}
