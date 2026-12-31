//! Repeats the arithmetic of the archive with the tables of the addendum, `D` days before
//! the target. It tells nothing about the arrivals and has no place among the reports.

#![allow(clippy::unwrap_used)]

use std::fs;

use ala::core::{Case, Lead, SampleKind, score};
use ala::domain::{UtcHour, UtcSecond};

const DIR: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference"
);
const HUT_M: f64 = 3370.0;
/// The archive had no better than this one.
const LAPSE_C_M: f64 = 0.0065;

fn table(name: &str) -> Vec<Vec<String>> {
    let text = fs::read_to_string(format!("{DIR}/{name}")).unwrap();
    let rows = text.lines().skip(1);
    rows.map(|line| line.split(',').map(str::to_owned).collect())
        .collect()
}

/// The mean of the given columns, if all of them are there.
fn mean(values: &[Option<f64>], columns: &[usize]) -> Option<f64> {
    let sum: Option<f64> = columns.iter().map(|column| values[*column]).sum();
    sum.map(|sum| sum / columns.len() as f64)
}

#[test]
fn scores_of_the_archive_are_the_published_ones() {
    let heights: Vec<f64> = table("grid.csv")
        .iter()
        .map(|row| row[3].parse().unwrap())
        .collect();
    let first_of_2026: UtcHour = "2026-01-01T00:00:00Z".parse().unwrap();
    let mut rows = Vec::new();
    for row in table("days.csv") {
        let unix = row[0].parse::<i64>().unwrap() * 3600;
        let target = UtcHour::try_from(UtcSecond::from_unix(unix).unwrap()).unwrap();
        if target < first_of_2026 {
            continue;
        }
        let truth: Option<f64> = row[2].parse().ok();
        let models = row[3..].iter().zip(&heights);
        let models: Vec<Option<f64>> = models
            .map(|(cell, height)| {
                let celsius: Option<f64> = cell.parse().ok();
                celsius.map(|celsius| celsius - LAPSE_C_M * (HUT_M - height))
            })
            .collect();
        // Only the hours that all five models have.
        let truth = truth.filter(|_| models.iter().all(Option::is_some));
        rows.push((Lead::Day(row[1].parse().unwrap()), target, truth, models));
    }

    let mut checked = 0;
    for row in table("expected.csv")
        .iter()
        .filter(|row| row[2] == "static")
    {
        // GFS, ICON, IFS 0.25, IFS 9 km, AIFS.
        let columns: &[usize] = match row[1].as_str() {
            "Trio" => &[0, 1, 3],
            "TrioAI" => &[0, 1, 4],
            _ => &[4],
        };
        let day: u32 = row[0].parse().unwrap();
        let of_day = rows
            .iter()
            .filter(|(lead, ..)| lead.groups() == [(day, day)]);
        let cases: Vec<Case> = of_day
            .map(|(_, target, truth, models)| {
                let forecast = mean(models, columns);
                Case {
                    target: *target,
                    forecast,
                    control: forecast,
                    truth: *truth,
                }
            })
            .collect();
        let found = score(SampleKind::Paired, &cases);
        let errors = found.errors.unwrap();
        let expected = |column: usize| -> f64 { row[column].parse().unwrap() };
        assert_eq!(found.pairs.to_string(), row[3], "{row:?}");
        assert!(
            (errors.mae - expected(5)).abs() < 1e-6,
            "{row:?} {errors:?}"
        );
        assert!(
            (errors.bias - expected(6)).abs() < 1e-6,
            "{row:?} {errors:?}"
        );
        checked += 1;
    }
    assert_eq!(checked, 9);
}

/// The quantile and the root of the mean square were published for another sample.
#[test]
fn spread_of_the_errors_is_the_published_one() {
    let errors: Vec<Case> = table("adapters/trio_d1_errors.csv")
        .iter()
        .map(|row| Case {
            target: row[0].parse().unwrap(),
            forecast: row[2].parse().ok(),
            control: Some(0.0),
            truth: Some(0.0),
        })
        .collect();
    let found = score(SampleKind::Paired, &errors);
    let expected = table("four_sites.csv");
    let expected = expected
        .iter()
        .find(|row| row[..3] == ["Hut", "1", "Trio"])
        .unwrap();
    assert_eq!(found.pairs.to_string(), expected[3]);
    let one = found.errors.unwrap();
    for (found, expected) in [one.mae, one.bias, one.p90, one.rmse]
        .iter()
        .zip(&expected[4..])
    {
        let expected: f64 = expected.parse().unwrap();
        assert!((found - expected).abs() < 2e-6, "{found} {expected}");
    }
}
