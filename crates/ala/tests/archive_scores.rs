//! Repeats the arithmetic of the archive with the tables of the addendum, `D` days before
//! the target. It tells nothing about the arrivals and has no place among the reports.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{
    COLD_C, Case, ColdCase, Lead, ModelAir, SampleKind, Shift, Spell, cold_risk, cold_spells,
    score, shifted,
};
use ala::domain::{UtcHour, UtcOffset, UtcSecond};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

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
        let found = score(SampleKind::Paired, &cases, BISHKEK);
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
    let found = score(SampleKind::Paired, &errors, BISHKEK);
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

/// The best of the constant gradients is another one for every model, and it only makes up
/// for the bias of the model at this place: that is no reason to choose any of them. The
/// numbers were calculated apart from this code.
#[test]
fn best_gradient_of_a_model_hides_its_bias() {
    let heights: Vec<f64> = table("grid.csv")
        .iter()
        .map(|row| row[3].parse().unwrap())
        .collect();
    let rows = table("days.csv");
    let ways = [Shift::Raw, Shift::K45, Shift::K65, Shift::K85];
    // GFS, ICON, IFS 0.25, IFS 9 km, AIFS: the mean errors of the ways and the bias of k65.
    for (model, (count, expected, bias)) in [
        (6441, [1.9986, 2.0562, 2.5250, 3.1957], -2.13),
        (6375, [2.4492, 2.6306, 2.7420, 2.8687], -2.13),
        (6441, [5.6359, 4.5565, 4.0977, 3.6591], -4.01),
        (6149, [5.8927, 4.5140, 3.9332, 3.3876], -3.82),
        (6441, [1.7577, 1.8206, 2.0028, 2.2622], 0.97),
    ]
    .into_iter()
    .enumerate()
    {
        for (way, expected) in ways.into_iter().zip(expected) {
            let cases: Vec<Case> = rows
                .iter()
                .filter(|row| row[1] == "1")
                .filter_map(|row| {
                    let unix = row[0].parse::<i64>().unwrap() * 3600;
                    let target = UtcHour::try_from(UtcSecond::from_unix(unix).unwrap()).ok()?;
                    let is_asked = target >= "2026-01-01T00:00:00Z".parse().unwrap();
                    let of = |way| {
                        let air = ModelAir {
                            ground: Some(heights[model]),
                            temperature: row[3 + model].parse().ok(),
                            profile: None,
                        };
                        shifted(way, air, HUT_M).ok().map(|one| one.temperature)
                    };
                    is_asked.then(|| Case {
                        target,
                        forecast: of(way),
                        control: of(Shift::K65),
                        truth: row[2].parse().ok(),
                    })
                })
                .collect();
            let found = score(SampleKind::Paired, &cases, BISHKEK);
            assert_eq!(found.pairs, count);
            let (own, common) = (found.errors.unwrap(), found.control_errors.unwrap());
            assert!((own.mae - expected).abs() < 1e-4, "{model} {way:?} {own:?}");
            assert!((common.bias - bias).abs() < 5e-3, "{model} {common:?}");
        }
    }
}

fn hour_of(cell: &str) -> UtcHour {
    let unix = cell.parse::<i64>().unwrap() * 3600;
    UtcHour::try_from(UtcSecond::from_unix(unix).unwrap()).unwrap()
}

/// T14: one copy of the measurements, no matter which models are there.
#[test]
fn t14_spells_of_the_archive_are_the_published_ones() {
    let rows = table("days.csv");
    let measured = rows.iter().filter(|row| row[1] == "1");
    let measured = measured.filter_map(|row| Some((hour_of(&row[0]), row[2].parse().ok()?)));
    let all: BTreeMap<UtcHour, f64> = measured.collect();
    let edges: [UtcHour; 2] =
        ["2026-01-01T00:00:00Z", "2026-12-29T23:00:00Z"].map(|one| one.parse().unwrap());
    let of_2026 = all.range(edges[0]..=edges[1]);
    let of_2026 = of_2026.map(|(hour, value)| (*hour, *value)).collect();
    for (measured, expected) in [
        (&all, [(4950, 144), (1027, 70), (241, 25)]),
        (&of_2026, [(2858, 84), (678, 47), (201, 20)]),
    ] {
        let found = COLD_C.map(|limit| {
            let spells = cold_spells(measured, limit);
            let hours: i64 = spells.iter().map(Spell::hours).sum();
            (hours, spells.iter().filter(|one| one.is_complete).count())
        });
        assert_eq!(found, expected);
    }
}

#[test]
fn t14_missed_and_made_up_hours_are_the_published_ones() {
    let heights: Vec<f64> = table("grid.csv")
        .iter()
        .map(|row| row[3].parse().unwrap())
        .collect();
    let rows = table("days.csv");
    let mut checked = 0;
    for row in table("cold.csv") {
        // GFS, ICON, IFS 0.25, IFS 9 km, AIFS.
        let columns: &[usize] = match (row[2].as_str(), row[3].as_str()) {
            ("Trio", "static") => &[0, 1, 3],
            ("TrioAI", "static") => &[0, 1, 4],
            ("AIFS", "static") => &[4],
            _ => continue,
        };
        if row[0] != "2026" {
            continue;
        }
        let limit: f64 = row[4].parse().unwrap();
        let of_day = rows.iter().filter(|one| one[1] == row[1]);
        let cases: Vec<ColdCase> = of_day
            .map(|one| {
                let models = one[3..].iter().zip(&heights);
                let models: Vec<Option<f64>> = models
                    .map(|(cell, height)| {
                        let celsius: Option<f64> = cell.parse().ok();
                        celsius.map(|celsius| celsius - LAPSE_C_M * (HUT_M - height))
                    })
                    .collect();
                let target = hour_of(&one[0]);
                let is_asked = target >= "2026-01-01T00:00:00Z".parse().unwrap()
                    && models.iter().all(Option::is_some);
                ColdCase {
                    target,
                    forecast: mean(&models, columns).filter(|_| is_asked),
                    truth: one[2].parse().ok(),
                }
            })
            .collect();
        let risk = cold_risk(&cases, &[], limit);
        let found = [risk.pairs, risk.cold, risk.missed, risk.made_up];
        assert_eq!(found.map(|one| one.to_string()), row[5..9], "{row:?}");
        checked += 1;
    }
    assert_eq!(checked, 27);
}
