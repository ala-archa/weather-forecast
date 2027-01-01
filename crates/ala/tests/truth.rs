//! Where and when a measurement may serve as the truth. All values are made up.

#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;

use ala::domain::{Quality, Sha256Digest, StationSample, StationSeries, UtcHour, UtcInstant};
use ala::geo::{LonLat, Zone};
use ala::ingest::isoc::{ISOC, Quantity, STREAMS, Stream};
use ala::ingest::wis2::WIS2;
use ala::ingest::{
    ControlPoint, HUT, HUT_TEMPERATURE, LabelError, Measure, Refusal, Truth, availability,
    control_points, temperatures, water_window, waters,
};
use ala::store::{KnownSample, KnownSeries, Received};
use ala::wire::Sample;

const ALA_ARCHA: &str = "wis2/0-417-0-38486";
const BAYTIK: &str = "wis2/0-417-0-38355";
const TEO_ASHUU: &str = "wis2/0-417-0-38359";
const BAITIK: &str = "isoc/Baitik";
const RAIN: &str = "total_precipitation_or_total_water_equivalent";
const HOUR_NS: i128 = 3_600_000_000_000;

fn at(text: &str) -> UtcInstant {
    format!("2026-12-{text}:00Z").parse().unwrap()
}

fn hour(text: &str) -> UtcHour {
    format!("2026-12-{text}:00Z").parse().unwrap()
}

fn points() -> Vec<ControlPoint> {
    let place = LonLat {
        lon: 74.528937,
        lat: 42.53494,
    };
    control_points(ControlPoint::hut(place, 3370.0))
}

fn point(id: &str) -> ControlPoint {
    points().into_iter().find(|one| one.id == id).unwrap()
}

fn sample(observed_at: UtcInstant, since: Option<UtcInstant>, value: f64) -> KnownSample {
    KnownSample {
        sample: StationSample {
            observed_at,
            since,
            is_rounded: false,
            value: Some(value),
            text: None,
            message: None,
            qc: Quality::Ok,
        },
        revision: 1,
        answer: Sha256Digest::of(b"answer"),
        received_at: observed_at,
        ready_at: observed_at,
    }
}

fn at_ten_was(value: f64) -> Vec<KnownSample> {
    vec![sample(at("29T10:00"), None, value)]
}

fn withdraw(one: &mut KnownSample) {
    one.sample.value = None;
    one.sample.qc = Quality::Missing;
}

fn of_isoc(station: &str) -> StationSeries {
    let is_wanted = |one: &&Stream| {
        one.site.name == station
            && one.quantity == Quantity::Temperature
            && one.period.contains(at("29T10:00").second())
    };
    let stream = STREAMS.iter().find(is_wanted).unwrap();
    StationSeries {
        source: ISOC.parse().unwrap(),
        station: station.to_owned(),
        channel: stream.channel.to_owned(),
        host: stream.host.to_owned(),
        device: String::new(),
        field: stream.field.to_owned(),
        unit: stream.quantity.sent_unit().to_owned(),
    }
}

fn of_wis2(id: &str, field: &str, unit: &str) -> StationSeries {
    StationSeries {
        source: WIS2.parse().unwrap(),
        station: "any".to_owned(),
        channel: id.strip_prefix("wis2/").unwrap().to_owned(),
        host: String::new(),
        device: String::new(),
        field: field.to_owned(),
        unit: unit.to_owned(),
    }
}

fn air(id: &str) -> StationSeries {
    of_wis2(id, "air_temperature", "Celsius")
}

fn hut(value: f64, qc: Quality) -> Received {
    let observed_at = at("29T10:01");
    Received {
        epoch: "a".parse().unwrap(),
        sample: Sample {
            id: 1,
            source: HUT.parse().unwrap(),
            key: HUT_TEMPERATURE.parse().unwrap(),
            unit: "degC".parse().unwrap(),
            observed_at,
            received_at: observed_at,
            value: Some(value),
            qc,
        },
        received_at: observed_at,
        ready_at: observed_at,
    }
}

/// The truth of 10:00 UTC as it is known at noon.
fn at_ten(hut: &[Received], known: &KnownSeries) -> Vec<Truth> {
    temperatures(hour("29T10:00"), hour("29T12:00"), &points(), hut, known).unwrap()
}

fn of(truths: &[Truth], id: &str) -> Truth {
    let mut found = truths.iter().filter(|one| one.point == id);
    let one = found.next().unwrap().clone();
    assert!(found.next().is_none());
    one
}

fn metres_between(one: &ControlPoint, other: &ControlPoint) -> f64 {
    let [one, other] = [one, other].map(|point| point.location.in_zone(Zone::DEFAULT).unwrap());
    (one.east - other.east).hypot(one.north - other.north)
}

#[test]
fn every_point_has_its_own_height() {
    let heights: Vec<_> = points().into_iter().map(|p| (p.id, p.height_m)).collect();
    let expected = [
        ("hut", 3370.0),
        ("isoc/Golubin", 3399.0),
        ("isoc/Big Ala-Archa", 2963.0),
        ("isoc/Adygene", 3638.0),
        (BAITIK, 1586.0),
        ("isoc/Tatyr", 1516.0),
        (ALA_ARCHA, 2140.0),
        (BAYTIK, 1580.0),
        ("wis2/0-20000-0-38353", 756.0),
        (TEO_ASHUU, 3500.0),
    ];
    assert_eq!(
        heights,
        expected.map(|(id, height)| (id.to_owned(), height))
    );
    let versions: BTreeSet<_> = points().iter().map(ControlPoint::version).collect();
    assert_eq!(versions.len(), expected.len());
    let lower = ControlPoint::hut(point(HUT).location, 3369.0);
    assert_ne!(lower.version(), point(HUT).version());
}

/// The table of neighbours is complete: whoever adds a station has to look at it.
#[test]
fn points_on_one_spot_are_known_as_such() {
    let points = points();
    let truths = at_ten(&[], &KnownSeries::new());
    for (number, one) in points.iter().enumerate() {
        for other in &points[number + 1..] {
            let distance = metres_between(one, other);
            let together = (one.id.as_str(), other.id.as_str()) == (BAITIK, BAYTIK);
            assert_eq!(distance < 1000.0, together, "{} {}", one.id, other.id);
        }
        assert_eq!(of(&truths, &one.id).is_repeat, one.id == BAYTIK);
    }
}

#[test]
fn every_point_tells_its_own_temperature_or_why_not() {
    let mut known = KnownSeries::new();
    known.insert(of_isoc("Adygene"), at_ten_was(-12.0));
    known.insert(of_isoc("Golubin"), at_ten_was(99.0));
    known.insert(air(ALA_ARCHA), at_ten_was(-3.0));
    // A quarter of an hour later is another report.
    let late = sample(at("29T10:15"), None, 1.0);
    known.insert(air(TEO_ASHUU), vec![late]);
    let truths = at_ten(&[hut(-7.0, Quality::Ok)], &known);
    assert_eq!(truths.len(), points().len());
    let value = |id: &str| of(&truths, id).value;
    assert_eq!(value(HUT), Ok(-7.0));
    assert_eq!(value("isoc/Adygene"), Ok(-12.0));
    assert_eq!(value("isoc/Golubin"), Err(Refusal::Invalid));
    assert_eq!(value("isoc/Tatyr"), Err(Refusal::NoSample));
    assert_eq!(value(ALA_ARCHA), Ok(-3.0));
    assert_eq!(value(TEO_ASHUU), Err(Refusal::NoSample));
    let of_hut = of(&truths, HUT);
    assert_eq!(of_hut.observed_at, Some(at("29T10:01")));
    assert_eq!(of_hut.version, point(HUT).version());

    let doubtful = at_ten(&[hut(-7.0, Quality::Suspect)], &known);
    assert_eq!(of(&doubtful, HUT).value, Err(Refusal::Suspect));
    let no_clock = at_ten(&[hut(-7.0, Quality::ClockUnknown)], &known);
    assert_eq!(of(&no_clock, HUT).value, Err(Refusal::ClockUnknown));

    let found = availability(&truths);
    assert_eq!(found["isoc/Adygene"].usable, 1);
    assert_eq!(found["isoc/Tatyr"].refused, [(Refusal::NoSample, 1)].into());

    // Golubin had no approved instrument in November.
    let day = |text: &str| format!("2026-11-10T{text}Z").parse().unwrap();
    let none = KnownSeries::new();
    let truths = temperatures(day("10:00:00"), day("12:00:00"), &points(), &[], &none).unwrap();
    assert_eq!(of(&truths, "isoc/Golubin").value, Err(Refusal::NoStream));
}

#[test]
fn neighbours_have_one_vote() {
    let mut known = KnownSeries::new();
    known.insert(air(BAYTIK), at_ten_was(2.0));
    known.insert(of_isoc("Baitik"), at_ten_was(1.0));
    let truths = at_ten(&[], &known);
    let votes = |truths: &[Truth]| -> Vec<_> { truths.iter().filter_map(Truth::vote).collect() };
    assert_eq!(votes(&truths), [1.0]);
    // Both are good at their own height.
    assert_eq!(of(&truths, BAYTIK).value, Ok(2.0));
    let counted = &availability(&truths)[BAYTIK];
    assert_eq!((counted.usable, counted.repeats), (1, 1));

    // The other instrument does not step in, that would mix two series.
    known.remove(&of_isoc("Baitik"));
    assert!(votes(&at_ten(&[], &known)).is_empty());
}

#[test]
fn withdrawn_and_ambiguous_temperatures_are_no_truth() {
    let value = |known: &KnownSeries| of(&at_ten(&[], known), ALA_ARCHA).value;
    let mut gone = at_ten_was(1.0);
    withdraw(&mut gone[0]);
    let mut known = KnownSeries::from([(air(ALA_ARCHA), gone)]);
    assert_eq!(value(&known), Err(Refusal::NoSample));
    // Nobody knows which of two instruments is the right one.
    known.insert(air(ALA_ARCHA), at_ten_was(1.0));
    let mut other = air(ALA_ARCHA);
    other.device = "10 m".to_owned();
    known.insert(other, at_ten_was(2.0));
    assert_eq!(value(&known), Err(Refusal::Ambiguous));
}

#[test]
fn truth_keeps_to_the_cutoff() {
    let ten = hour("29T10:00");
    let read = |cutoff: &str, known: &KnownSeries| {
        temperatures(ten, hour(cutoff), &points(), &[], known).map(|truths| truths.len())
    };
    let none = KnownSeries::new();
    assert_eq!(read("29T10:00", &none), Err(LabelError::WindowOpen(ten)));
    assert!(read("29T11:00", &none).is_ok());
    // The same for a station whose report could be read already.
    let only = [point(ALA_ARCHA)];
    let early = temperatures(ten, ten, &only, &[], &none);
    assert_eq!(early, Err(LabelError::WindowOpen(ten)));
    let mut late = at_ten_was(1.0);
    late[0].ready_at = at("29T11:30");
    let known = KnownSeries::from([(air(ALA_ARCHA), late)]);
    assert_eq!(read("29T11:00", &known), Err(LabelError::AfterCutoff));
    assert!(read("29T12:00", &known).is_ok());
    let window = (at("29T00:00"), at("29T10:00"));
    let error = waters(window, hour("29T11:00"), &points(), &known).unwrap_err();
    assert_eq!(error, LabelError::AfterCutoff);
}

/// Sums of Ala-Archa: beginning, end and millimetres.
fn rain(sums: &[(&str, &str, f64)]) -> KnownSeries {
    let samples = sums
        .iter()
        .map(|(since, until, value)| sample(at(until), Some(at(since)), *value));
    let series = of_wis2(ALA_ARCHA, RAIN, "kg m-2");
    KnownSeries::from([(series, samples.collect())])
}

fn fallen(known: &KnownSeries) -> Vec<Truth> {
    let window = (at("28T00:00"), at("30T00:00"));
    waters(window, hour("31T12:00"), &points(), known).unwrap()
}

fn values(known: &KnownSeries) -> Vec<Result<f64, Refusal>> {
    fallen(known).into_iter().map(|one| one.value).collect()
}

const DAY: (&str, &str, f64) = ("28T03:00", "28T15:00", 4.0);
const NIGHT: (&str, &str, f64) = ("28T15:00", "29T03:00", 5.0);
/// The second half of the day.
const HALF: (&str, &str, f64) = ("28T09:00", "28T15:00", 1.0);
/// As long as the day and half of it.
const SHIFTED: (&str, &str, f64) = ("28T09:00", "28T21:00", 6.0);
const OVERLAPS: Result<f64, Refusal> = Err(Refusal::Overlaps);

#[test]
fn water_belongs_to_one_sum_only() {
    let found = fallen(&rain(&[DAY, NIGHT]));
    let votes: Vec<_> = found.iter().map(Truth::vote).collect();
    assert_eq!(votes, [Some(4.0), Some(5.0)]);
    let covered = availability(&found)[ALA_ARCHA].covered_ns;
    assert_eq!(covered, 24 * HOUR_NS);

    // The longer one stays, wherever it is.
    assert_eq!(values(&rain(&[DAY, HALF])), [Ok(4.0), OVERLAPS]);
    let found = fallen(&rain(&[HALF, DAY]));
    assert_eq!((found[0].value, found[1].value), (Ok(4.0), OVERLAPS));
    // Of two equal ones the earlier.
    assert_eq!(values(&rain(&[DAY, SHIFTED])), [Ok(4.0), OVERLAPS]);
    assert_eq!(values(&rain(&[SHIFTED, DAY])), [Ok(4.0), OVERLAPS]);

    let mut twice = rain(&[DAY]);
    let mut other = of_wis2(ALA_ARCHA, RAIN, "kg m-2");
    other.device = "2 m".to_owned();
    twice.insert(other, rain(&[DAY]).into_values().next().unwrap());
    assert_eq!(values(&twice), [Err(Refusal::Ambiguous); 2]);
}

#[test]
fn verdict_is_as_late_as_what_it_depends_on() {
    let mut known = rain(&[DAY, HALF]);
    let samples = known.values_mut().next().unwrap();
    samples[0].ready_at = at("28T20:00");
    assert_eq!(fallen(&known)[1].ready_at, Some(at("28T20:00")));

    // A withdrawn sum hides nothing, but only since it is gone.
    withdraw(&mut known.values_mut().next().unwrap()[0]);
    let found = fallen(&known);
    assert_eq!(found[0].value, Err(Refusal::NoSample));
    assert_eq!(found[1].value, Ok(1.0));
    assert_eq!(found[1].ready_at, Some(at("28T20:00")));
}

#[test]
fn only_millimetres_of_a_known_time_are_an_amount() {
    let value = |amount: f64| values(&rain(&[(DAY.0, DAY.1, amount)]))[0];
    assert_eq!(value(0.4), Ok(0.4));
    assert_eq!(value(0.0), Err(Refusal::Trace));
    assert_eq!(value(-0.1), Err(Refusal::Trace));
    assert_eq!(value(-5.0), Err(Refusal::Invalid));
    let from = |since: &str| values(&rain(&[(since, DAY.1, 5.0)]))[0];
    assert_eq!(from("27T15:00"), Ok(5.0));
    assert_eq!(from("27T14:59"), Err(Refusal::Invalid));

    let mut endless = rain(&[DAY]);
    endless.values_mut().next().unwrap()[0].sample.since = None;
    assert_eq!(values(&endless), [Err(Refusal::NoLength)]);
    // A report without a sum is not a dry one.
    let silent = vec![sample(at("28T15:00"), None, 1.0)];
    assert!(fallen(&KnownSeries::from([(air(ALA_ARCHA), silent)])).is_empty());
}

#[test]
fn verdict_does_not_depend_on_the_asked_window() {
    let window = (at("28T15:00"), at("28T21:00"));
    let known = rain(&[DAY, SHIFTED]);
    let found = waters(window, hour("31T12:00"), &points(), &known).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].value, OVERLAPS);
    let needed = (at("27T15:00"), at("29T21:00"));
    assert_eq!(water_window(window).unwrap(), needed);
}

#[test]
fn neighbour_without_a_gauge_does_not_take_the_vote() {
    let sum = sample(at("28T15:00"), Some(at("28T03:00")), 2.0);
    let series = of_wis2(BAYTIK, RAIN, "kg m-2");
    let found = fallen(&KnownSeries::from([(series, vec![sum])]));
    assert_eq!(found[0].vote(), Some(2.0));
    for id in [HUT, BAITIK] {
        assert!(!point(id).measures(Measure::Water));
        assert!(point(id).measures(Measure::Temperature));
    }
}
