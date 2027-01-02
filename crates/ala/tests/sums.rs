//! Sums of water of two ensembles over the time of a gauge: J28 of the addendum about
//! weather windows.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use ala::core::{
    Case, EnsembleRun, Member, NoPart, NoSum, SampleKind, Series, SumForecast, Total, WindowSums,
    score,
};
use ala::domain::{Ensemble, Interval, Sha256Digest, UtcHour, UtcInstant, UtcOffset, UtcSecond};
use ala::ingest::{Refusal, Truth};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

const GEFS: Ensemble = Ensemble::Gefs025;
const IFS: Ensemble = Ensemble::IfsEns025;

fn time(hour: i64) -> UtcSecond {
    let run: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
    run.checked_add(hour * 3600).unwrap()
}

fn period(start: i64, end: i64) -> Interval {
    Interval::new(time(start), time(end)).unwrap()
}

/// From 09 to 21 of the local time.
fn gauge() -> Interval {
    period(27, 39)
}

fn total(start: i64, end: i64, amount: f64) -> Total<()> {
    Total {
        origin: (),
        interval: period(start, end),
        amount,
        error: 0.005,
    }
}

/// Steady water, so many millimetres in twelve hours. GEFS starts its sums anew every six
/// hours, IFS never does.
fn member(ensemble: Ensemble, amount: f64) -> Member {
    let hourly = amount / 12.0;
    let ends = (3..=48).step_by(3);
    let water = ends.map(|end: i64| {
        let start = match ensemble {
            Ensemble::Gefs025 => (end - 1) / 6 * 6,
            Ensemble::IfsEns025 => 0,
        };
        total(start, end, hourly * (end - start) as f64)
    });
    let schedule: Arc<[UtcSecond]> = [time(0)].into();
    let none = || Series::new(&schedule, |_| None);
    Member {
        temperature: none(),
        wind: [none(), none()],
        water: water.collect(),
        maxima: Vec::new(),
    }
}

/// The node 0 is another place with much more water.
fn run(ensemble: Ensemble, amount: impl Fn(usize) -> f64) -> EnsembleRun {
    let members = |amount: &dyn Fn(usize) -> f64| {
        let all = 0..ensemble.members();
        Some(all.map(|one| member(ensemble, amount(one))).collect())
    };
    EnsembleRun {
        ensemble,
        start: time(0),
        mesh: 0,
        nodes: vec![members(&|_| 99.0), members(&amount), None],
        water_periods: (0..16)
            .map(|number| period(3 * number, 3 * number + 3))
            .collect(),
        has_maxima: false,
        has_wind: true,
    }
}

fn sums(run: &EnsembleRun) -> Result<WindowSums, NoSum> {
    WindowSums::new(run, 1, gauge())
}

fn assert_near(one: f64, other: f64) {
    assert!((one - other).abs() < 1e-9, "{one} {other}");
}

fn check(found: Option<SumForecast>, mean: f64, quantiles: [f64; 3], exceeded: [f64; 2]) {
    let found = found.unwrap();
    assert_near(found.mean, mean);
    let pairs = found.quantiles.into_iter().zip(quantiles);
    let shares = found.exceeded.unwrap().into_iter().zip(exceeded);
    pairs
        .chain(shares)
        .for_each(|(one, other)| assert_near(one, other));
}

#[test]
fn j28_ensembles_weigh_the_same_and_not_their_members() {
    let ifs = sums(&run(IFS, |_| 0.0)).unwrap();
    let gefs = sums(&run(GEFS, |_| 10.0)).unwrap();
    assert_eq!((ifs.amounts.len(), gefs.amounts.len()), (51, 31));
    check(ifs.forecast(), 0.0, [0.0; 3], [0.0; 2]);
    check(gefs.forecast(), 10.0, [10.0; 3], [1.0; 2]);
    for both in [ifs.together(&gefs), gefs.together(&ifs)] {
        check(both, 5.0, [0.0, 0.0, 10.0], [0.5; 2]);
    }
}

/// Members of the same number have other amounts in the two ensembles.
#[test]
fn j28_quantiles_are_reached_by_whole_weights() {
    let ifs = sums(&run(IFS, |member| member as f64)).unwrap();
    let gefs = sums(&run(GEFS, |member| 100.0 + member as f64)).unwrap();
    let both = ifs.together(&gefs).unwrap();
    // 31 of 3162 for each of IFS: 11 of them make 341, that is more than a tenth, and all
    // 51 are exactly a half. Then 25 of GEFS make 1275 of the 1264.8 that are left.
    for (one, other) in both.quantiles.into_iter().zip([10.0, 50.0, 124.0]) {
        assert_near(one, other);
    }
    assert_near(both.mean, f64::midpoint(25.0, 115.0));
    let exceeded = both.exceeded.unwrap();
    assert_near(exceeded[0], (50.0 * 31.0 + 1581.0) / 3162.0);
    assert_near(exceeded[1], (46.0 * 31.0 + 1581.0) / 3162.0);
}

#[test]
fn j28_lost_member_takes_away_its_ensemble_and_the_pair() {
    let ifs = sums(&run(IFS, |_| 1.0)).unwrap();
    let whole = run(GEFS, |_| 2.0);
    let mut short = whole.clone();
    short.nodes[1].as_mut().unwrap().pop();
    assert_eq!(sums(&short), Err(NoSum::NoNode));
    // One bound of one member, in the middle of the window.
    let mut gap = whole.clone();
    let member = &mut gap.nodes[1].as_mut().unwrap()[7];
    member.water.retain(|one| one.interval != period(24, 27));
    assert_eq!(sums(&gap), Err(NoSum::Member(7, NoPart::Absent)));
    let mut damaged = whole.clone();
    let member = &mut damaged.nodes[1].as_mut().unwrap()[30];
    let sum = member
        .water
        .iter_mut()
        .find(|one| one.interval == period(30, 36));
    sum.unwrap().amount = 0.1;
    let refused = sums(&damaged);
    assert!(matches!(
        refused,
        Err(NoSum::Member(30, NoPart::Negative(_)))
    ));
    // IFS stays as it was, and the other nodes do not help.
    check(ifs.forecast(), 1.0, [1.0; 3], [1.0, 0.0]);
    assert_eq!(WindowSums::new(&whole, 2, gauge()), Err(NoSum::NoNode));
    assert_eq!(WindowSums::new(&whole, 3, gauge()), Err(NoSum::NoNode));
}

#[test]
fn j28_other_windows_runs_and_ensembles_are_no_pair() {
    let (one, other) = (run(IFS, |_| 1.0), run(GEFS, |_| 2.0));
    let ifs = sums(&one).unwrap();
    let day = WindowSums::new(&other, 1, period(24, 36)).unwrap();
    assert_eq!(ifs.together(&day), None);
    let mut later = other.clone();
    later.start = time(6);
    assert_eq!(ifs.together(&sums(&later).unwrap()), None);
    assert_eq!(ifs.together(&ifs), None);
    assert!(ifs.together(&sums(&other).unwrap()).is_some());
}

#[test]
fn window_is_never_moved_to_the_steps_of_the_source() {
    for ensemble in Ensemble::ALL {
        let run = run(ensemble, |_| 12.0);
        for wrong in [period(28, 40), period(27, 38), period(42, 54)] {
            let found = WindowSums::new(&run, 1, wrong);
            assert_eq!(found, Err(NoSum::OtherBounds), "{ensemble:?}");
        }
        // From 21 to 09 and from 06 to 18, and the limits are for twelve hours only.
        for window in [period(15, 27), period(24, 36)] {
            let found = WindowSums::new(&run, 1, window).unwrap().forecast();
            check(found, 12.0, [12.0; 3], [1.0; 2]);
        }
        let short = WindowSums::new(&run, 1, period(27, 33)).unwrap();
        let short = short.forecast().unwrap();
        assert_near(short.mean, 6.0);
        assert_eq!(short.exceeded, None);
    }
}

/// Longer steps of the source are used where they fit whole.
#[test]
fn steps_of_different_length_make_up_the_window() {
    let mut gefs = run(GEFS, |_| 12.0);
    gefs.water_periods = vec![
        period(27, 30),
        period(30, 36),
        period(36, 39),
        period(36, 42),
    ];
    assert_near(sums(&gefs).unwrap().amounts[0], 12.0);
    gefs.water_periods.remove(2);
    assert_eq!(sums(&gefs), Err(NoSum::OtherBounds));
}

fn measured(from: i64, to: i64, value: Result<f64, Refusal>) -> Truth {
    let until = UtcInstant::from(time(to));
    Truth {
        point: "wis2/0-417-0-38486".to_owned(),
        version: Sha256Digest::of(b"2140"),
        since: Some(time(from).into()),
        until,
        value,
        observed_at: Some(until),
        ready_at: Some(until),
        is_repeat: false,
    }
}

/// Traces and sums of an unknown length are not dry times.
#[test]
fn errors_are_counted_on_the_common_days_with_a_number() {
    let (ifs, gefs) = (run(IFS, |_| 1.0), run(GEFS, |_| 4.0));
    let case = |truth: &Truth| {
        let window = truth.window()?;
        let ifs = WindowSums::new(&ifs, 1, window).ok();
        let gefs = WindowSums::new(&gefs, 1, window).ok();
        let both = ifs.as_ref().zip(gefs.as_ref());
        let both = both.and_then(|(ifs, gefs)| ifs.together(gefs));
        Some(Case {
            target: UtcHour::try_from(window.end()).ok()?,
            forecast: both.map(|one| one.mean),
            control: ifs.and_then(|one| one.forecast()).map(|one| one.mean),
            truth: truth.value.ok(),
        })
    };
    let mut unknown = measured(15, 27, Ok(9.0));
    unknown.since = None;
    assert_eq!(case(&unknown), None);
    let truths = [
        measured(27, 39, Ok(3.0)),
        measured(15, 27, Err(Refusal::Trace)),
        measured(3, 15, Ok(2.0)),
        // Beyond the end of the runs.
        measured(39, 51, Ok(7.0)),
    ];
    let cases: Vec<Case> = truths.iter().filter_map(case).collect();
    let found = score(SampleKind::Paired, &cases, BISHKEK);
    assert_eq!((found.planned, found.truths, found.pairs), (4, 3, 2));
    let (both, ifs) = (found.errors.unwrap(), found.control_errors.unwrap());
    assert_near(both.mae, 0.5);
    assert_near(both.bias, 0.0);
    assert_near(ifs.mae, 1.5);
    assert_near(ifs.bias, -1.5);

    let mut shifted = measured(27, 39, Ok(3.0));
    shifted.until = shifted.until.shifted(0).unwrap();
    assert_eq!(shifted.window(), Some(gauge()));
    shifted.since = Some(shifted.until);
    assert_eq!(shifted.window(), None);
}
