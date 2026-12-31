//! Temperature of single sources at one place: T07, T08 and T10 of the temperature
//! addendum.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use ala::core::{
    Footprint, Grid, Mix, Series, Shift, SourceColumn, SourceNode, SourceRun, Told, Unshifted,
    Untold, told,
};
use ala::domain::{Pressure, PressureUnit, UtcSecond};
use ala::geo::Fit;

const PLACE: f64 = 3370.0;
const K65: usize = 2;
const PROFILE: usize = 4;
const FREE: usize = 5;

fn hour(number: i64) -> UtcSecond {
    let start: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
    start.checked_add(number * 3600).unwrap()
}

fn series(value: impl Fn(i64) -> Option<f64>) -> Series {
    let schedule: Arc<[UtcSecond]> = [0, 6, 12].map(hour).into();
    Series::new(&schedule, |time| {
        value((time.unix() - hour(0).unix()) / 3600)
    })
}

fn node(ground: f64, celsius: Option<f64>) -> SourceNode {
    SourceNode {
        ground: Some(ground),
        temperature: series(|_| celsius),
        column: None,
    }
}

/// The first node is the closest one.
fn run(nodes: Vec<SourceNode>, weights: &[f64]) -> SourceRun {
    SourceRun {
        start: hour(0),
        nodes: nodes.into_iter().enumerate().collect(),
        footprints: [
            Some(Footprint {
                nodes: vec![(0, 1.0)],
                fit: Fit::Nearest,
            }),
            Some(Footprint {
                nodes: weights.iter().copied().enumerate().collect(),
                fit: Fit::Bilinear,
            }),
        ],
    }
}

fn at(runs: &[SourceRun], grid: Grid, number: i64) -> [Result<Told, Untold>; 6] {
    told(runs, grid, (hour(number), PLACE))
}

#[track_caller]
fn close(found: &Result<Told, Untold>, expected: f64) {
    let found = found.as_ref().unwrap().temperature;
    assert!((found - expected).abs() < 1e-9, "{found} is not {expected}");
}

#[test]
fn t10_half_of_the_native_weight_is_enough() {
    let nodes = || vec![node(PLACE, Some(-4.0)), node(PLACE, None)];
    let half = at(&[run(nodes(), &[0.5, 0.5])], Grid::Native, 6);
    close(&half[K65], -4.0);
    let less = at(&[run(nodes(), &[0.49, 0.51])], Grid::Native, 6);
    assert_eq!(less[K65], Err(Untold::FewNodes));
}

#[test]
fn nodes_are_brought_to_the_place_before_they_are_averaged() {
    // The second node is 1300 m below, it is out of reach and leaves its weight.
    let nodes = || {
        vec![
            node(3000.0, Some(-5.0)),
            node(3618.0, Some(-5.0)),
            node(PLACE - 1300.0, Some(9.0)),
        ]
    };
    let runs = [run(nodes(), &[0.4, 0.4, 0.2])];
    let nearest = at(&runs, Grid::Nearest, 6);
    close(&nearest[0], -5.0);
    close(&nearest[K65], -7.405);
    let native = at(&runs, Grid::Native, 6);
    close(&native[K65], f64::midpoint(-7.405, -3.388));
    let used: Vec<_> = native[K65]
        .as_ref()
        .unwrap()
        .parts
        .iter()
        .map(|part| part.node)
        .collect();
    assert_eq!(used, [0, 1]);
    // Without levels the constant gradient does not take the place of a profile.
    assert_eq!(native[PROFILE], Err(Unshifted::NoProfile.into()));
}

#[test]
fn one_run_serves_all_ways() {
    let level = |hpa: f64, height: f64, celsius: f64| {
        let pressure = Pressure::new(hpa, PressureUnit::HPa).unwrap();
        (
            pressure,
            [
                series(move |_| Some(height)),
                series(move |_| Some(celsius)),
            ],
        )
    };
    let mut early = node(3000.0, Some(0.0));
    early.column = Some(SourceColumn {
        pressure: series(|_| Some(700.0)),
        levels: vec![level(680.0, 3302.0, 3.0), level(650.0, 3602.0, 6.0)],
    });
    let mut late = early.clone();
    late.column.as_mut().unwrap().pressure = series(|_| None);
    let whole = at(&[run(vec![early.clone()], &[1.0])], Grid::Native, 6);
    close(&whole[PROFILE], 3.7);
    close(&whole[FREE], 1.85);
    // The later run has the temperature but no profile, that of the earlier one is not taken.
    let runs = [run(vec![late], &[1.0]), run(vec![early.clone()], &[1.0])];
    let mixed = at(&runs, Grid::Native, 6);
    assert_eq!(mixed[K65].as_ref().unwrap().run, 0);
    assert!(matches!(mixed[FREE], Err(Untold::Profile(_))));
    // Without the temperature the whole hour goes to the earlier run.
    let runs = [
        run(vec![node(3000.0, None)], &[1.0]),
        run(vec![early], &[1.0]),
    ];
    let passed = at(&runs, Grid::Native, 6);
    assert_eq!(passed[FREE].as_ref().unwrap().run, 1);
}

#[test]
fn place_far_from_the_nodes_and_absent_runs_are_told() {
    let mut far = run(vec![node(PLACE, Some(0.0))], &[1.0]);
    far.footprints = [None, None];
    assert_eq!(at(&[far], Grid::Native, 6)[K65], Err(Untold::FarNodes));
    assert!(
        at(&[], Grid::Nearest, 6)
            .iter()
            .all(|one| *one == Err(Untold::NoRun))
    );
}

#[test]
fn t10_mix_needs_all_of_its_members() {
    assert_eq!(Mix::mean([Some(-6.0), Some(-3.0), Some(0.0)]), Some(-3.0));
    assert_eq!(Mix::mean([Some(-6.0), Some(-3.0), Some(3.0)]), Some(-2.0));
    assert_eq!(Mix::mean([Some(-6.0), Some(-3.0), None]), None);
    assert!(Shift::ALL.map(Shift::id)[K65] == "k65");
    for mix in Mix::ALL {
        assert!(!mix.sources().contains(&"ifs025"));
    }
}
