//! Quantiles and probabilities out of the members of the ensembles.

#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use ala::core::{
    Absent, EnsembleRun, Ensembles, Inputs, Member, ModelRun, Node, PointScenarios, Series,
    Thresholds, Total,
};
use ala::domain::{Ensemble, Family, Flags, Interval, SpeedUnit, UtcHour, UtcSecond, WindSpeed};
use ala::geo::{Layout, LonLat, Mesh};

const HOURS: &[i64] = &[0, 1, 2, 3, 4, 5, 6];
const STEPS: &[i64] = &[0, 3, 6];
const GROUND: f64 = 3000.0;
const PLACE: LonLat = LonLat {
    lon: 74.5,
    lat: 42.5,
};

fn time(hour: i64) -> UtcSecond {
    let cutoff: UtcSecond = "2026-12-29T06:00:00Z".parse().unwrap();
    cutoff.checked_add(hour * 3600).unwrap()
}

fn period(start: i64, end: i64) -> Interval {
    Interval::new(time(start), time(end)).unwrap()
}

fn series(hours: &[i64], value: impl Fn(i64) -> Option<f64>) -> Series {
    let schedule: Arc<[UtcSecond]> = hours.iter().map(|&hour| time(hour)).collect();
    let start = time(0).unix();
    Series::new(&schedule, |at| value((at.unix() - start) / 3600))
}

fn total((start, end): (i64, i64), amount: f64) -> Total<()> {
    Total {
        origin: (),
        interval: period(start, end),
        amount,
        error: 0.0,
    }
}

/// A deterministic run with a steady temperature and the wind of 5 m/s.
fn base(family: Family, has_levels: bool, temperature: f64) -> ModelRun {
    let steady = |value| series(HOURS, |_| Some(value));
    let none = || series(HOURS, |_| None);
    let node = Node {
        height: Some(GROUND),
        pressure: none(),
        temperature: steady(temperature),
        vapour: none(),
        wind: [steady(3.0), steady(4.0)],
        cloud: none(),
        levels: Vec::new(),
        water: Vec::new(),
        maxima: Vec::new(),
        gust: none(),
    };
    ModelRun {
        family,
        start: time(-6),
        is_thermometer: false,
        has_levels,
        has_own_pressure: true,
        mesh: 0,
        nodes: vec![Some(node)],
        water_periods: Vec::new(),
    }
}

fn bases() -> Vec<ModelRun> {
    vec![
        base(Family::Gfs, true, -10.0),
        base(Family::Ifs, false, 40.0),
        base(Family::Ifs, true, -20.0),
    ]
}

/// A member with a steady temperature, still air and the water of two periods.
fn member(temperature: f64, water: f64) -> Member {
    Member {
        temperature: series(STEPS, |_| Some(temperature)),
        wind: [0, 1].map(|_| series(STEPS, |_| Some(0.0))),
        water: vec![total((0, 3), water), total((3, 6), water)],
        maxima: Vec::new(),
    }
}

fn run(ensemble: Ensemble, of_member: impl Fn(usize) -> Member) -> EnsembleRun {
    EnsembleRun {
        ensemble,
        start: time(-6),
        mesh: 0,
        nodes: vec![Some((0..ensemble.members()).map(of_member).collect())],
        water_periods: vec![period(0, 3), period(3, 6)],
        has_maxima: false,
        has_wind: true,
    }
}

/// Members of GEFS go from -15 to 15 °C, a third of the water of each falls in an hour.
fn gefs() -> EnsembleRun {
    run(Ensemble::Gefs025, |number| {
        member(number as f64 - 15.0, if number < 10 { 0.3 } else { 0.29 })
    })
}

fn ifs(of_member: impl Fn(usize) -> Member) -> EnsembleRun {
    run(Ensemble::IfsEns025, of_member)
}

fn calm(_: usize) -> Member {
    member(7.0, 0.0)
}

fn at(models: &[ModelRun], ensembles: Vec<EnsembleRun>, hour: u32) -> PointScenarios {
    let node = vec![PLACE];
    let mesh = Mesh::new(Layout::Regular { step_deg: 0.25 }, node).unwrap();
    at_place(vec![mesh], PLACE, models, ensembles, hour)
}

fn at_place(
    meshes: Vec<Mesh>,
    place: LonLat,
    models: &[ModelRun],
    ensembles: Vec<EnsembleRun>,
    hour: u32,
) -> PointScenarios {
    let first = UtcHour::try_from(time(0)).unwrap();
    let inputs = Inputs::new(first, 6, meshes, models.to_vec()).unwrap();
    let thresholds = Thresholds {
        wet: 0.1,
        gust: 15.0,
    };
    let ensembles = Ensembles::new(ensembles, thresholds);
    let air = inputs.hour(hour).unwrap();
    let spot = inputs.spot(place, GROUND);
    ensembles.hour(&air).unwrap().at(&spot)
}

#[track_caller]
fn close(found: Option<f64>, expected: f64) {
    let found = found.unwrap();
    assert!((found - expected).abs() < 1e-9, "{found} is not {expected}");
}

#[test]
fn every_ensemble_has_the_same_weight() {
    let found = at(&bases(), vec![gefs(), ifs(calm)], 1);
    // All members of IFS are equal to its base of -20, those of GEFS go from -25 to 5.
    // Five sixtyseconds of them are colder, 26 of 31 make the last 26/62 of the weight.
    let [low, middle, high] = found.temperature.value.unwrap();
    close(Some(low), -20.0);
    close(Some(middle), -20.0);
    // 0.9 is reached with 25 of 31 members: 25/62 + 1/2.
    close(Some(high), -25.0 + 24.0);
    assert_eq!(found.temperature.flags, Flags::NONE);
    let voices = found.temperature.voices.map(|voice| voice.unwrap().base);
    // The finer grid of IFS is not what the ensemble belongs to.
    assert_eq!(voices, [Some(0), Some(2)]);
    // Not 10 of 82.
    close(found.wet.value, 10.0 / 62.0);
    assert_eq!(found.wet.flags, Flags::DISAGGREGATED);
    let all = at(&bases(), vec![gefs(), ifs(|_| member(0.0, 9.0))], 1).wet;
    close(all.value, 10.0 / 62.0 + 0.5);
    let sure = at(&bases(), vec![ifs(|_| member(0.0, 9.0))], 1).wet;
    close(sure.value, 1.0);
}

#[test]
fn quantile_is_the_first_value_with_enough_weight() {
    let found = at(&bases(), vec![gefs()], 1).temperature;
    // 3 of 31 are less than 10 %, 27 of 31 are less than 90 %.
    let [low, middle, high] = found.value.unwrap();
    close(Some(low), -10.0 - 12.0);
    close(Some(middle), -10.0);
    close(Some(high), -10.0 + 12.0);
    assert_eq!(found.flags, Flags::DEGRADED | Flags::MISSING_INPUT);
}

#[test]
fn incomplete_ensemble_is_excluded() {
    let without = |mut run: EnsembleRun, change: &dyn Fn(&mut Vec<Member>)| {
        change(run.nodes[0].as_mut().unwrap());
        run
    };
    let no_air = |members: &mut Vec<Member>| {
        members[30].temperature = series(STEPS, |hour| (hour != 3).then_some(0.0));
    };
    let run = without(gefs(), &no_air);
    let found = at(&bases(), vec![run.clone(), ifs(calm)], 1);
    // Every quantity by itself: the water of the same run is whole.
    assert_eq!(found.temperature.value, Some([-20.0; 3]));
    assert_eq!(
        found.temperature.flags,
        Flags::DEGRADED | Flags::MISSING_INPUT
    );
    assert!(found.temperature.voices[0].is_err());
    close(found.wet.value, 10.0 / 62.0);
    // An earlier complete run goes before the exclusion.
    let mut early = gefs();
    early.start = time(-18);
    let found = at(&bases(), vec![run.clone(), early, ifs(calm)], 1);
    assert_eq!(found.temperature.voices[0].unwrap().run, 1);
    assert_eq!(found.wet.voices[0].unwrap().run, 0);
    assert_eq!(found.temperature.flags, Flags::NONE);
    // Nobody is complete.
    let few = without(gefs(), &|members| {
        members.pop();
    });
    let none = at(&bases(), vec![few], 1);
    assert_eq!((none.temperature.value, none.wet.value), (None, None));
    assert_eq!(none.temperature.flags, Flags::MISSING_INPUT);
    // After the last lead nothing is made up.
    let lost = without(gefs(), &|members| {
        for member in members {
            member.water.pop();
        }
    });
    assert!(at(&bases(), vec![lost.clone()], 2).wet.value.is_some());
    assert_eq!(at(&bases(), vec![lost], 3).wet.value, None);
}

#[test]
fn only_a_whole_run_makes_the_earlier_ones_needless() {
    let mut run = gefs();
    assert!(run.is_whole(period(0, 6)));
    // The run is over by then.
    assert!(run.is_whole(period(3, 9)));
    run.has_maxima = true;
    assert!(!run.is_whole(period(0, 6)));
    run.has_maxima = false;
    run.nodes[0].as_mut().unwrap()[7].water.pop();
    assert!(!run.is_whole(period(0, 6)));
    assert!(run.is_whole(period(0, 3)));
}

/// A run that was loaded without wind is whole, only the gusts are not known then.
#[test]
fn run_without_wind_says_nothing_about_gusts() {
    let speed = WindSpeed::new(20.0, SpeedUnit::MetersPerSecond).unwrap();
    let blowing = |_| Member {
        maxima: (1..=6).map(|end| (period(end - 1, end), speed)).collect(),
        ..member(7.0, 0.3)
    };
    let with_wind = ifs(blowing);
    let mut without = ifs(|number| Member {
        wind: [0, 1].map(|_| series(STEPS, |_| None)),
        ..blowing(number)
    });
    // Nobody has said that it has to be absent, so the run is damaged.
    assert!(!without.is_whole(period(0, 6)));
    without.has_wind = false;
    assert!(without.is_whole(period(0, 6)));
    without.nodes[0].as_mut().unwrap()[7].water.pop();
    assert!(!without.is_whole(period(0, 6)));
    let mut without = with_wind.clone();
    without.has_wind = false;

    let before = at(&bases(), vec![gefs(), with_wind.clone()], 2);
    let after = at(&bases(), vec![gefs(), without.clone()], 2);
    assert_eq!(before.gust.value, Some(1.0));
    assert_eq!(after.gust.value, None);
    assert_eq!(after.gust.voices[1], Err(Absent::NoWind));
    assert_eq!(
        Absent::NoWind.to_string(),
        "the wind of the members is not loaded"
    );
    assert_eq!(
        (after.temperature, after.wet),
        (before.temperature, before.wet)
    );
    // The gusts of the run before it would be older than everything else.
    let mixed = at(&bases(), vec![without.clone(), with_wind.clone()], 2);
    assert_eq!((mixed.gust.value, mixed.wet.value.is_some()), (None, true));
    let mixed = at(&bases(), vec![with_wind, without], 2);
    assert_eq!(mixed.gust.value, Some(1.0));
}

#[test]
fn quantiles_need_the_base_of_their_own_family() {
    let mut models = bases();
    models.remove(2);
    let found = at(&models, vec![gefs(), ifs(calm)], 1);
    assert_eq!(found.temperature.voices[1], Err(Absent::NoRun));
    // The members of IFS do not become differences from another model.
    close(found.temperature.value.map(|[_, middle, _]| middle), -10.0);
    close(found.wet.value, 10.0 / 62.0);
}

#[test]
fn chance_of_a_gust_needs_the_maximum_of_the_hour() {
    let speed = |ms| WindSpeed::new(ms, SpeedUnit::MetersPerSecond).unwrap();
    let blowing = |start, end| {
        move |number: usize| {
            let ms = if number < 17 { 10.0 } else { 9.9 };
            Member {
                maxima: vec![(period(start, end), speed(ms))],
                ..member(0.0, 0.0)
            }
        }
    };
    let gust = |start, end, hour| at(&bases(), vec![gefs(), ifs(blowing(start, end))], hour).gust;
    // The maximum of three hours is not that of any of them.
    for hour in 0..3 {
        let found = gust(0, 3, hour);
        assert_eq!(found.value, None);
        assert_eq!(found.voices, [Err(Absent::NoPeriod); 2]);
    }
    let known: Vec<_> = (0..6).map(|hour| gust(2, 3, hour).value).collect();
    // The members have no wind, their gusts add 10 m/s to the local 5 m/s.
    close(known[2], 17.0 / 51.0);
    assert_eq!(known.iter().flatten().count(), 1);
    assert_eq!(gust(2, 3, 2).flags, Flags::DEGRADED | Flags::MISSING_INPUT);
}

#[test]
fn water_of_every_scenario_follows_the_hourly_models() {
    let mut models = bases();
    let node = models[0].nodes[0].as_mut().unwrap();
    // All the rain of three hours falls in the last one.
    let falls = |hour: i64| if hour % 3 == 2 { 6.0 } else { 0.0 };
    node.water = (0..6).map(|h| total((h, h + 1), falls(h))).collect();
    models[0].water_periods = (0..6).map(|h| period(h, h + 1)).collect();
    let run = ifs(|number| member(0.0, if number < 5 { 0.1 } else { 0.09 }));
    let wet = |hour| at(&models, vec![run.clone()], hour).wet.value;
    assert_eq!([wet(0), wet(1)], [Some(0.0); 2]);
    close(wet(2), 5.0 / 51.0);
}

#[test]
fn members_are_joined_between_the_nodes_one_by_one() {
    let places = [(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)];
    let nodes = places.map(|(lat, lon)| LonLat { lon, lat });
    let mesh = Mesh::new(Layout::Regular { step_deg: 0.25 }, nodes.to_vec()).unwrap();
    // In the west the members go up, in the east they go down.
    let side = |sign: f64| {
        let all = 0..Ensemble::Gefs025.members();
        let members = all.map(|number| member(sign * (number as f64 - 15.0), 0.0));
        Some(members.collect::<Vec<_>>())
    };
    let mut run = gefs();
    run.nodes = vec![side(1.0), side(-1.0), None, None];
    let mut model = base(Family::Gfs, true, -10.0);
    model.nodes = vec![model.nodes[0].clone(); 4];
    let found = |up: f64| {
        let place = LonLat {
            lon: 74.625,
            lat: 42.5 + up * 0.25,
        };
        at_place(
            vec![mesh.clone()],
            place,
            &[model.clone()],
            vec![run.clone()],
            1,
        )
    };
    // Half of the weight is enough, and the opposite differences of a member cancel out.
    for value in found(0.5).temperature.value.unwrap() {
        close(Some(value), -10.0);
    }
    let few = found(0.51).temperature;
    assert_eq!((few.value, few.voices[0]), (None, Err(Absent::FewNodes)));
}

/// The range has to be around the temperature that is shown.
#[test]
fn base_of_the_temperature_is_the_voice_of_the_forecast() {
    let usual = bases();
    let mut with = usual.clone();
    with.push(ModelRun {
        is_thermometer: true,
        ..base(Family::Ifs, true, -2.0)
    });
    // Only its first hours are known.
    let node = with[3].nodes[0].as_mut().unwrap();
    node.temperature = series(HOURS, |hour| (hour < 3).then_some(-2.0));
    node.wind = [0, 1].map(|_| series(HOURS, |_| Some(50.0)));
    let all = || vec![gefs(), ifs(calm)];
    let before = at(&usual, all(), 1);
    let after = at(&with, all(), 1);
    assert_eq!(after.temperature.voices[1].unwrap().base, Some(3));
    assert_eq!(after.temperature.voices[0], before.temperature.voices[0]);
    let [low, _, high] = at(&with, vec![ifs(calm)], 1).temperature.value.unwrap();
    assert_eq!((low, high), (-2.0, -2.0));
    assert_eq!((after.wet, after.gust), (before.wet, before.gust));
    // Where the forecast goes back to IFS, the range does too.
    assert_eq!(at(&with, all(), 4), at(&usual, all(), 4));
}
