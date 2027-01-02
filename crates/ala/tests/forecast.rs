//! Families of models joined at one place: T10 of the temperature addendum and the rules
//! about runs, periods and nodes of the specification.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::sync::Arc;

use ala::core::{
    Absent, GustKind, Inputs, LevelSeries, Missing, ModelRun, Node, PointHour, Series, Total,
};
use ala::domain::{
    Family, Flags, Interval, Phase, Pressure, PressureUnit, SnowState, SpeedUnit, UtcHour,
    UtcSecond, WindSpeed,
};
use ala::geo::{Layout, LonLat, Mesh};

const GROUND: f64 = 3000.0;
/// Exactly at the first node.
const PLACE: LonLat = LonLat {
    lon: 74.5,
    lat: 42.5,
};
const HOURLY: &[i64] = &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const LONG: &[i64] = &[0, 3, 6, 9, 12];

fn time(hour: i64) -> UtcSecond {
    let cutoff: UtcSecond = "2026-12-29T06:00:00Z".parse().unwrap();
    cutoff.checked_add(hour * 3600).unwrap()
}

fn period(start: i64, end: i64) -> Interval {
    Interval::new(time(start), time(end)).unwrap()
}

/// The same value at all moments, hours are counted from the cutoff.
fn steady(hours: &[i64], value: Option<f64>) -> Series {
    varying(hours, |_| value)
}

fn varying(hours: &[i64], value: impl Fn(i64) -> Option<f64>) -> Series {
    let schedule: Arc<[UtcSecond]> = hours.iter().map(|&hour| time(hour)).collect();
    let start = time(0).unix();
    Series::new(&schedule, |at| value((at.unix() - start) / 3600))
}

/// A node with nothing but its ground.
fn empty(hours: &[i64]) -> Node {
    let none = || steady(hours, None);
    Node {
        height: Some(GROUND),
        pressure: none(),
        temperature: none(),
        vapour: none(),
        wind: [none(), none()],
        cloud: none(),
        levels: Vec::new(),
        water: Vec::new(),
        maxima: Vec::new(),
        gust: none(),
    }
}

/// A node with the air near the ground.
fn airy(hours: &[i64], temperature: f64) -> Node {
    Node {
        pressure: steady(hours, Some(700.0)),
        temperature: steady(hours, Some(temperature)),
        vapour: steady(hours, Some(2.0)),
        wind: [steady(hours, Some(3.0)), steady(hours, Some(4.0))],
        cloud: steady(hours, Some(50.0)),
        ..empty(hours)
    }
}

fn level(hpa: f64, height: f64, temperature: f64) -> LevelSeries {
    LevelSeries {
        pressure: Pressure::new(hpa, PressureUnit::HPa).unwrap(),
        height: steady(LONG, Some(height)),
        temperature: steady(LONG, Some(temperature)),
        vapour: steady(LONG, Some(1.0)),
        wind: [steady(LONG, Some(30.0)), steady(LONG, Some(40.0))],
    }
}

/// A run of one node that has started so many hours before the cutoff.
fn run(family: Family, age: i64, node: Node) -> ModelRun {
    ModelRun {
        family,
        start: time(-age),
        is_thermometer: false,
        has_levels: !node.levels.is_empty(),
        has_own_pressure: true,
        mesh: 0,
        nodes: vec![Some(node)],
        water_periods: Vec::new(),
    }
}

fn watery(family: Family, amounts: &[(i64, i64, f64)]) -> ModelRun {
    let total = |&(start, end, amount): &(i64, i64, f64)| Total {
        origin: (),
        interval: period(start, end),
        amount,
        error: 0.0,
    };
    let node = Node {
        water: amounts.iter().map(total).collect(),
        ..empty(HOURLY)
    };
    ModelRun {
        water_periods: amounts.iter().map(|one| period(one.0, one.1)).collect(),
        ..run(family, 6, node)
    }
}

fn mesh(places: &[(f64, f64)]) -> Mesh {
    let nodes = places.iter().map(|&(lat, lon)| LonLat { lon, lat });
    Mesh::new(Layout::Regular { step_deg: 0.25 }, nodes.collect()).unwrap()
}

fn inputs(meshes: Vec<Mesh>, runs: Vec<ModelRun>) -> Inputs {
    let first = UtcHour::try_from(time(0)).unwrap();
    Inputs::new(first, 12, meshes, runs).unwrap()
}

fn at(runs: &[ModelRun], hour: u32) -> PointHour {
    at_height(runs, hour, GROUND)
}

fn at_height(runs: &[ModelRun], hour: u32, ground: f64) -> PointHour {
    let inputs = inputs(vec![mesh(&[(42.5, 74.5)])], runs.to_vec());
    let spot = inputs.spot(PLACE, ground);
    inputs.hour(hour).unwrap().at(&spot)
}

#[track_caller]
fn close(found: Option<[f64; 1]>, expected: f64) {
    let [found] = found.unwrap();
    assert!((found - expected).abs() < 1e-9, "{found} is not {expected}");
}

/// Runs of T10 in the order of preference: GFS, ICON and two grids of IFS.
fn four_models() -> Vec<ModelRun> {
    vec![
        run(Family::Gfs, 6, airy(HOURLY, -6.0)),
        run(Family::Icon, 6, airy(HOURLY, -3.0)),
        run(Family::Ifs, 6, airy(HOURLY, 0.0)),
        run(Family::Ifs, 6, airy(LONG, 9.0)),
    ]
}

#[test]
fn t10_two_grids_of_ifs_are_one_voice() {
    let mut runs = four_models();
    let hour = at(&runs, 1);
    close(hour.temperature.values, -3.0);
    assert_eq!(hour.temperature.flags, Flags::NONE);
    assert_eq!(hour.temperature.voices[2].unwrap().run, 2);
    // Without the finer grid the other one has the same voice, not a new one.
    runs.remove(2);
    close(at(&runs, 1).temperature.values, 0.0);
    // Families that stay have equal weights.
    runs.remove(2);
    let hour = at(&runs, 1);
    close(hour.temperature.values, -4.5);
    assert_eq!(hour.temperature.voices[2], Err(Absent::NoRun));
    assert_eq!(hour.temperature.flags, Flags::MISSING_INPUT);
    runs.remove(1);
    let alone = at(&runs, 1).temperature;
    close(alone.values, -6.0);
    assert_eq!(alone.flags, Flags::MISSING_INPUT | Flags::DEGRADED);
    assert_eq!(at(&[], 1).temperature.values, None);
}

#[test]
fn derived_pressure_has_no_voice() {
    let pressed = |hours, hpa| Node {
        pressure: steady(hours, Some(hpa)),
        ..airy(hours, 0.0)
    };
    let mut runs = vec![
        run(Family::Gfs, 6, pressed(HOURLY, 674.0)),
        run(Family::Icon, 6, pressed(HOURLY, 674.0)),
        run(Family::Ifs, 6, pressed(HOURLY, 668.0)),
        run(Family::Ifs, 6, pressed(LONG, 677.0)),
    ];
    close(at(&runs, 1).pressure.values, 672.0);
    runs[2].has_own_pressure = false;
    let hour = at(&runs, 1);
    close(hour.pressure.values, 675.0);
    assert_eq!(hour.pressure.voices[2].unwrap().run, 3);
    // Its other values are still the preferred ones, the humidity with its own pressure too.
    assert_eq!(hour.temperature.voices[2].unwrap().run, 2);
    assert_eq!(hour.air.voices[2].unwrap().run, 2);
    let [_, _, own] = hour.air.voices[2].unwrap().values;
    close(Some([own]), 668.0);
    runs.remove(3);
    let hour = at(&runs, 1);
    close(hour.pressure.values, 674.0);
    let absent = Absent::Value(Missing::NotGiven);
    assert_eq!(hour.pressure.voices[2], Err(absent));
    assert_eq!(hour.pressure.flags, Flags::MISSING_INPUT);
}

#[test]
fn t10_half_of_the_weight_is_enough() {
    let places = [(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)];
    let node = |temperature| Some(airy(HOURLY, temperature));
    let bare = || Some(empty(HOURLY));
    // Only the southern nodes have values.
    let gfs = ModelRun {
        nodes: vec![node(-4.0), node(-8.0), bare(), bare()],
        ..run(Family::Gfs, 6, empty(HOURLY))
    };
    let inputs = inputs(vec![mesh(&places)], vec![gfs]);
    let temperature = |up: f64| {
        let place = LonLat {
            lon: 74.625,
            lat: 42.5 + up * 0.25,
        };
        let spot = inputs.spot(place, GROUND);
        inputs.hour(0).unwrap().at(&spot).temperature
    };
    let half = temperature(0.5);
    // The weights that are left are made whole again.
    close(half.values, -6.0);
    assert_eq!(half.voices[0].unwrap().nodes, 0b0011);
    let less = temperature(0.51);
    assert_eq!((less.values, less.voices[0]), (None, Err(Absent::FewNodes)));
}

#[test]
fn absent_fields_do_not_take_the_temperature_away() {
    let only = |family, temperature| {
        let node = Node {
            temperature: steady(HOURLY, Some(temperature)),
            ..empty(HOURLY)
        };
        run(family, 6, node)
    };
    let hour = at(&[only(Family::Gfs, -6.0), only(Family::Icon, -3.0)], 1);
    close(hour.temperature.values, -4.5);
    let not_given = Err(Absent::Value(Missing::NotGiven));
    assert_eq!(hour.pressure.voices[0], not_given);
    assert_eq!((hour.pressure.values, hour.cloud.values), (None, None));
    assert_eq!((hour.wind.values, hour.water.values), (None, None));
    assert_eq!((hour.humidity, hour.wet_bulb), (None, [None; 2]));
    assert_eq!((hour.gust, hour.phase), (None, Phase::Unknown));
    assert_eq!(hour.water.voices[0], Err(Absent::NoPeriod));
    assert_eq!(hour.snowline.crossing.state(), SnowState::Unknown);
    // A family without humidity has a voice in the temperature, but none in the humidity.
    let mut runs = four_models();
    runs[0].nodes[0].as_mut().unwrap().vapour = steady(HOURLY, None);
    let hour = at(&runs, 1);
    close(hour.temperature.values, -3.0);
    let [temperature, vapour, pressure] = hour.air.values.unwrap();
    assert_eq!((temperature, vapour, pressure.round()), (-1.5, 2.0, 700.0));
}

#[test]
fn earlier_run_serves_only_what_the_later_one_lacks() {
    let mut late = airy(HOURLY, -6.0);
    late.temperature = varying(HOURLY, |hour| (hour != 5).then_some(-6.0));
    late.cloud = steady(HOURLY, None);
    let mut early = airy(HOURLY, 4.0);
    early.pressure = steady(HOURLY, Some(710.0));
    let runs = [run(Family::Gfs, 6, late), run(Family::Gfs, 12, early)];
    let used = |hour| {
        let hour = at(&runs, hour);
        let run = |voice: Result<_, _>| voice.map(|voice: ala::core::Voice<1>| voice.run);
        let temperature = run(hour.temperature.voices[0]).unwrap();
        (
            temperature,
            run(hour.cloud.voices[0]).unwrap(),
            hour.air.values.map(|air| air.map(f64::round)),
        )
    };
    // Between two hours the value is taken from its own run too: +4.5 needs +5.
    assert_eq!(used(4), (0, 1, Some([-6.0, 2.0, 700.0])));
    // Temperature, vapour and pressure of the humidity are never of different runs.
    assert_eq!(used(5), (1, 1, Some([4.0, 2.0, 710.0])));
    // Nothing is made up after the last moment.
    let end = [run(Family::Gfs, 6, airy(&[0, 3], 1.0))];
    close(at(&end, 3).temperature.values, 1.0);
    let after = at(&end, 4).temperature;
    assert_eq!(after.values, None);
    assert_eq!(after.voices[0], Err(Absent::Value(Missing::NotGiven)));
    // At the last moment the end of the hour is not known.
    let wet_bulb = at(&end, 3).wet_bulb;
    assert!(wet_bulb[0].is_some() && wet_bulb[1].is_none());
}

#[test]
fn values_between_the_moments_are_linear_and_belong_to_one_run() {
    let mut node = airy(LONG, 0.0);
    node.temperature = varying(LONG, |hour| Some(hour as f64));
    let mut runs = vec![run(Family::Ifs, 6, node)];
    close(at(&runs, 4).temperature.values, 4.0);
    // Without +6 the hours around it have nothing, +9 does not replace it.
    let gap = varying(LONG, |hour| (hour != 6).then_some(hour as f64));
    runs[0].nodes[0].as_mut().unwrap().temperature = gap;
    for (hour, is_known) in [(3, true), (4, false), (6, false), (8, false), (9, true)] {
        assert_eq!(
            at(&runs, hour).temperature.values.is_some(),
            is_known,
            "{hour}"
        );
    }
}

fn with_levels(family: Family, top: f64) -> ModelRun {
    // The gradient between the levels is that of the free air.
    let node = Node {
        levels: vec![level(650.0, 3602.0, -1.0), level(600.0, 4602.0, top)],
        ..airy(HOURLY, 0.0)
    };
    run(family, 6, node)
}

#[test]
fn model_without_levels_borrows_the_gradient() {
    // Both columns give their gradient for a place 1000 m higher: -4 and -8 °C per km.
    let (gfs, ifs) = (
        with_levels(Family::Gfs, -5.0),
        with_levels(Family::Ifs, -9.0),
    );
    let icon = run(Family::Icon, 6, airy(HOURLY, 10.0));
    let nine = run(Family::Ifs, 6, airy(HOURLY, 10.0));
    let high = |runs: &[ModelRun], family: Family| {
        let hour = at_height(runs, 1, GROUND + 1000.0);
        hour.temperature.voices[family as usize].unwrap()
    };
    let carried = Flags::EXTRAPOLATED | Flags::BORROWED;
    let voice = high(&[gfs.clone(), icon.clone(), ifs.clone()], Family::Icon);
    close(Some(voice.values), 10.0 - 6.0);
    assert_eq!(voice.flags, carried);
    // The finer grid of IFS takes only that of the coarser one.
    let voice = high(&[gfs.clone(), nine.clone(), ifs.clone()], Family::Ifs);
    assert_eq!(voice.run, 1);
    close(Some(voice.values), 10.0 - 8.0);
    assert_eq!(voice.flags, carried);
    let voice = high(&[gfs, nine.clone()], Family::Ifs);
    close(Some(voice.values), 10.0 - 4.0);
    let voice = high(&[icon, nine], Family::Icon);
    close(Some(voice.values), 10.0 - 6.5);
    assert_eq!(voice.flags, Flags::EXTRAPOLATED);
    // The run of the same start goes before a later one.
    let nine = run(Family::Ifs, 12, airy(HOURLY, 10.0));
    let same = ModelRun {
        start: time(-12),
        ..with_levels(Family::Ifs, -5.0)
    };
    let voice = high(&[nine, ifs, same], Family::Ifs);
    close(Some(voice.values), 10.0 - 4.0);
}

#[test]
fn nothing_is_carried_too_far() {
    let low = Node {
        height: Some(GROUND - 1201.0),
        ..airy(HOURLY, 9.0)
    };
    let runs = [
        run(Family::Icon, 6, low),
        run(Family::Ifs, 6, airy(HOURLY, -3.0)),
    ];
    let hour = at(&runs, 1);
    close(hour.temperature.values, -3.0);
    let far = Err(Absent::Value(Missing::TooFar));
    assert_eq!(hour.temperature.voices[1], far);
}

#[test]
fn levels_in_a_wrong_order_do_not_spoil_the_ground() {
    let mut broken = with_levels(Family::Gfs, -5.0);
    broken.nodes[0].as_mut().unwrap().levels.reverse();
    let hour = at_height(&[broken], 1, GROUND + 1000.0);
    close(hour.temperature.values, -6.5);
    assert_eq!(hour.freezing.crossing.state(), SnowState::Unknown);
}

#[test]
fn water_of_long_periods_follows_the_hourly_models() {
    let hourly: Vec<_> = (0..12)
        .map(|hour| (hour, hour + 1, (hour % 3) as f64))
        .collect();
    let gfs = watery(Family::Gfs, &hourly);
    let ifs = watery(Family::Ifs, &[(0, 3, 6.0), (3, 6, 0.0), (9, 12, 3.0)]);
    let amounts = |runs: &[ModelRun], family: Family| -> Vec<_> {
        let voice = |hour| at(runs, hour).water.voices[family as usize];
        (0..12)
            .map(|hour| voice(hour).map(|one| one.values[0]))
            .collect()
    };
    let none = Err(Absent::NoPeriod);
    let expected = [
        [Ok(0.0), Ok(2.0), Ok(4.0)],
        [Ok(0.0), Ok(0.0), Ok(0.0)],
        [none, none, none],
        [Ok(0.0), Ok(1.0), Ok(2.0)],
    ];
    let runs = [gfs.clone(), ifs.clone()];
    assert_eq!(amounts(&runs, Family::Ifs), expected.concat());
    let hour = at(&runs, 2).water;
    close(hour.values, 3.0);
    assert!(hour.flags.contains(Flags::DISAGGREGATED));
    assert_eq!(hour.voices[0].unwrap().flags, Flags::NONE);
    // A model with a gap in the period says nothing about its hours.
    let gap: Vec<_> = hourly.iter().copied().filter(|one| one.0 != 1).collect();
    let runs = [watery(Family::Gfs, &gap), ifs];
    assert_eq!(amounts(&runs, Family::Ifs)[..3], [Ok(2.0); 3]);
}

#[test]
fn water_is_never_cut_out_of_a_period_of_another_run() {
    let late = watery(
        Family::Ifs,
        &[(0, 1, 1.0), (1, 2, 1.0), (3, 4, 1.0), (4, 5, 1.0)],
    );
    let early = watery(Family::Ifs, &[(-1, 2, 9.0), (2, 5, 9.0), (5, 8, 9.0)]);
    let runs = [late, early];
    let used: Vec<_> = (0..8)
        .map(|hour| at(&runs, hour).water.voices[2].unwrap())
        .map(|voice| (voice.run, voice.values[0]))
        .collect();
    let (own, other) = ((0, 1.0), (1, 3.0));
    assert_eq!(used, [own, own, other, other, other, other, other, other]);
}

#[test]
fn hour_maximum_goes_before_other_gusts() {
    let speed = |ms| WindSpeed::new(ms, SpeedUnit::MetersPerSecond).unwrap();
    // The wind near the ground is 5 m/s everywhere.
    let moment = Node {
        gust: steady(HOURLY, Some(25.0)),
        ..airy(HOURLY, 0.0)
    };
    let of_period = |start, end, ms| Node {
        maxima: vec![(period(start, end), speed(ms))],
        ..airy(HOURLY, 0.0)
    };
    let gfs = run(Family::Gfs, 6, moment);
    let icon = run(Family::Icon, 6, of_period(1, 2, 11.0));
    let ifs = run(Family::Ifs, 6, of_period(0, 3, 21.0));
    let gust = |runs: &[ModelRun], hour| {
        let hour = at(runs, hour);
        (
            hour.gust.map(|gust| (gust.speed.ms(), gust.kind)),
            hour.gust_flags,
        )
    };
    let runs = [gfs, icon, ifs];
    let own = Some((11.0, GustKind::HourMaximum));
    assert_eq!(gust(&runs, 1), (own, Flags::DEGRADED));
    let proxy = Some((23.0, GustKind::Proxy));
    assert_eq!(gust(&runs, 2), (proxy, Flags::PROXY | Flags::MISSING_INPUT));
    // Without any gust the wind does not become one.
    assert_eq!(gust(&runs[1..2], 2).0, None);
    // Higher the wind is stronger, the gust keeps what it adds to its own wind.
    let mut high = with_levels(Family::Icon, -5.0);
    high.nodes[0].as_mut().unwrap().maxima = vec![(period(1, 2), speed(11.0))];
    let hour = at_height(&[high], 1, 3592.0);
    let wind = hour.wind.values.unwrap();
    assert_eq!(wind, [30.0, 40.0]);
    let gust = hour.gust.unwrap().speed.ms();
    assert!((gust - 56.0).abs() < 1e-9, "{gust}");
}

#[test]
fn snow_line_belongs_to_the_middle_of_the_hour() {
    // The air gets warmer by 1 °C per hour, so its zero climbs all the time.
    let warming = |family| {
        let mut run = with_levels(family, 0.0);
        let node = run.nodes[0].as_mut().unwrap();
        let hours = &[0, 12];
        let saturated = |celsius: f64| ala::core::saturation(celsius);
        node.temperature = varying(hours, |hour| Some(1.0 + hour as f64));
        node.vapour = steady(hours, Some(saturated(1.0)));
        node.levels[0].temperature = varying(hours, |hour| Some(-5.0 + hour as f64));
        node.levels[1].temperature = varying(hours, |hour| Some(-15.0 + hour as f64));
        node.water = vec![Total {
            origin: (),
            interval: period(1, 2),
            amount: 1.0,
            error: 0.0,
        }];
        run.water_periods = vec![period(1, 2)];
        run
    };
    let runs = [warming(Family::Gfs), warming(Family::Ifs)];
    let hour = at(&runs, 1);
    // From 2 °C at 3002 m to -4 °C at 3602 m at the start of the hour.
    let zero = hour.freezing.crossing.height().unwrap();
    assert!((zero - 3202.0).abs() < 1e-9, "{zero}");
    assert_eq!(hour.freezing.runs, [Some(0), None, Some(1)]);
    let line = hour.snowline.crossing;
    assert_eq!(line.state(), SnowState::Found);
    // The same column half an hour later.
    let expected = {
        use ala::core::{Column, Humidity, Level, Surface};
        let hpa = |value| Pressure::new(value, PressureUnit::HPa).unwrap();
        let surface = Surface {
            height: GROUND,
            pressure: Some(hpa(700.0)),
            temperature: Some(2.5),
            humidity: Some(Humidity::Vapour(ala::core::saturation(1.0))),
            wind: None,
        };
        let level = |p, height, t| Level {
            height,
            pressure: hpa(p),
            temperature: Some(t),
            humidity: Some(Humidity::Vapour(1.0)),
            wind: None,
        };
        let levels = [level(650.0, 3602.0, -3.5), level(600.0, 4602.0, -13.5)];
        Column::new(&surface, &levels).unwrap().snowline()
    };
    assert!((line.height().unwrap() - expected.height().unwrap()).abs() < 1e-6);
    // Nothing falls in the next hour that is known to be dry, and here it is not known.
    assert_eq!(at(&runs, 2).snowline.crossing.state(), SnowState::Unknown);
    // One of the two families is half of the weight.
    let one = at(&runs[..1], 1).snowline;
    assert_eq!(
        (one.crossing.state(), one.runs),
        (SnowState::Found, [Some(0), None, None])
    );
}

#[test]
fn hours_of_one_period_make_a_block() {
    let hourly: Vec<_> = (0..12).map(|hour| (hour, hour + 1, 1.0)).collect();
    let blocks = |runs: Vec<ModelRun>| inputs(vec![mesh(&[(42.5, 74.5)])], runs).water_blocks();
    let alone: Vec<_> = (0..12).map(|hour| hour..hour + 1).collect();
    assert_eq!(blocks(vec![watery(Family::Gfs, &hourly)]), alone);
    assert_eq!(blocks(Vec::new()), alone);
    // One source with long periods is enough. The first one has begun before the forecast.
    let long = watery(Family::Icon, &[(-1, 2, 3.0), (2, 5, 3.0), (6, 12, 3.0)]);
    let joined = blocks(vec![watery(Family::Gfs, &hourly), long]);
    assert_eq!(joined, [0..2, 2..5, 5..6, 6..12]);
}

#[test]
fn shown_water_decides_what_is_dry() {
    let node = Node {
        water: vec![Total {
            origin: (),
            interval: period(0, 1),
            amount: 0.004,
            error: 0.0,
        }],
        ..airy(HOURLY, -5.0)
    };
    let run = ModelRun {
        water_periods: vec![period(0, 1)],
        ..run(Family::Gfs, 6, node)
    };
    let inputs = inputs(vec![mesh(&[(42.5, 74.5)])], vec![run]);
    let spot = inputs.spot(PLACE, GROUND);
    let exact = inputs.hour(0).unwrap().at(&spot);
    let state = |hour: &PointHour| (hour.phase, hour.snowline.crossing.state());
    assert_eq!(state(&exact), (Phase::Dry, SnowState::Dry));
    let wet = exact.showing(0.01, &spot);
    assert_eq!(state(&wet), (Phase::Snow, SnowState::Unknown));
    assert_eq!(state(&wet.showing(0.0, &spot)), state(&exact));
}

#[test]
fn lender_of_a_gradient_is_named() {
    let level = |family, age| ModelRun {
        has_levels: true,
        ..run(family, age, airy(HOURLY, 0.0))
    };
    let flat = |family, age| run(family, age, airy(HOURLY, 0.0));
    let runs = vec![
        level(Family::Gfs, 0),
        level(Family::Gfs, 6),
        flat(Family::Icon, 6),
        flat(Family::Ifs, 6),
        level(Family::Ifs, 12),
    ];
    let inputs = inputs(vec![mesh(&[(42.5, 74.5)])], runs);
    // The run of the same time goes first, the finer grid takes its own family.
    assert_eq!(inputs.lenders(2), [1, 4]);
    assert_eq!(inputs.lenders(3), [4]);
    assert_eq!(inputs.lenders(9), Vec::<usize>::new());
}

/// A run that only gives the temperature, 610 m below the place. Everything else of it is
/// there too and differs from the others, so that a leak would be seen.
fn thermometer(age: i64, temperature: Series) -> ModelRun {
    let node = Node {
        height: Some(GROUND - 610.0),
        temperature,
        pressure: steady(LONG, Some(500.0)),
        vapour: steady(LONG, Some(9.0)),
        wind: [steady(LONG, Some(-20.0)), steady(LONG, Some(-20.0))],
        cloud: steady(LONG, Some(1.0)),
        levels: vec![level(700.0, 2000.0, 30.0), level(600.0, 4500.0, -60.0)],
        water: watery(Family::Ifs, &[(1, 2, 9.0)]).nodes[0]
            .clone()
            .unwrap()
            .water,
        gust: steady(HOURLY, Some(60.0)),
        ..empty(LONG)
    };
    ModelRun {
        is_thermometer: true,
        water_periods: vec![period(1, 2)],
        ..run(Family::Ifs, age, node)
    }
}

#[test]
fn thermometer_gives_the_temperature_of_its_family_and_nothing_else() {
    // IFS has no levels here, so it borrows the gradient and would take a foreign one.
    let mut runs = vec![
        run(
            Family::Gfs,
            6,
            Node {
                levels: vec![level(700.0, 3010.0, -5.0), level(600.0, 4300.0, -14.0)],
                ..airy(HOURLY, -6.0)
            },
        ),
        run(Family::Icon, 6, airy(HOURLY, -3.0)),
        run(Family::Ifs, 6, airy(HOURLY, 0.0)),
        watery(Family::Ifs, &[(0, 1, 1.0), (1, 2, 1.0)]),
    ];
    let usual = runs.clone();
    runs.push(thermometer(0, steady(LONG, Some(4.0))));
    for ground in [GROUND, GROUND + 400.0] {
        for number in 0..12 {
            let before = at_height(&usual, number, ground);
            let after = at_height(&runs, number, ground);
            let voice = after.temperature.voices[2].unwrap();
            assert_eq!(voice.run, 4);
            assert_ne!(after.temperature.values, before.temperature.values);
            assert_eq!(
                after.temperature.voices[..2],
                before.temperature.voices[..2]
            );
            let temperature = before.temperature;
            assert_eq!(
                PointHour {
                    temperature,
                    ..after
                },
                before
            );
        }
    }
    let [one, other] = [&usual, &runs].map(|runs| {
        let inputs = inputs(vec![mesh(&[(42.5, 74.5)])], runs.clone());
        (0..4).map(|run| inputs.lenders(run)).collect::<Vec<_>>()
    });
    assert_eq!(one, other);
}

#[test]
fn family_speaks_for_itself_where_the_thermometer_does_not_know() {
    let voice = |thermometers: Vec<ModelRun>, number| {
        let mut runs = four_models();
        runs.extend(thermometers);
        let found = at(&runs, number).temperature.voices[2].unwrap();
        (found.run, found.values[0])
    };
    let bare = |mut one: ModelRun| {
        let node = one.nodes[0].as_mut().unwrap();
        node.levels.clear();
        one
    };
    let steady = || steady(LONG, Some(4.0));
    // Carried up from its own ground, not from that of IFS.
    let (run, celsius) = voice(vec![bare(thermometer(6, steady()))], 1);
    assert_eq!(run, 4);
    assert!((celsius - (4.0 - 0.0065 * 610.0)).abs() < 1e-9, "{celsius}");
    // The later run first, the earlier one where that has a gap.
    let gap = || varying(LONG, |hour| (hour != 6).then_some(4.0));
    let both = || vec![thermometer(0, gap()), thermometer(6, steady())];
    assert_eq!(
        [1, 5, 7, 9].map(|number| voice(both(), number).0),
        [4, 5, 5, 4]
    );
    // Neither knows the hour: the finer grid of IFS.
    assert_eq!(voice(vec![thermometer(0, gap())], 4), (2, 0.0));
    assert_eq!(voice(Vec::new(), 4), (2, 0.0));
    // Without the height of its ground it has no voice.
    let mut lost = thermometer(0, steady());
    lost.nodes[0].as_mut().unwrap().height = None;
    assert_eq!(voice(vec![lost], 1), (2, 0.0));
}
