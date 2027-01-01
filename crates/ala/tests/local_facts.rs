//! Wind and cold that were really met at Adygene: J04 and J13 of the addendum about
//! weather windows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{EventLimits, at_least};
use ala::domain::{Interval, Sha256Digest, UtcHour, UtcInstant};
use ala::ingest::isoc::{ADYGENE, Quantity, STREAMS, Stream, WindHour};
use ala::ingest::wis2::{BlockMark, Evidence};
use ala::ingest::{ColdStep, Fact, Refusal, Truth, cold_fact, wind_fact};

/// Those of the specification and of its archive.
const LIMITS: EventLimits = EventLimits {
    min_gust_ms: 15.0,
    max_cold_c: -10.0,
    min_water_mm: 1.0,
};
/// 06 of the local time.
const START: &str = "2026-11-17T00:00:00Z";
/// Read here only for counting, the numbers themselves stay out of messages.
const REFERENCE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.3.1-weather-windows/reference/"
);

fn hour(number: i64) -> UtcHour {
    START
        .parse::<UtcHour>()
        .unwrap()
        .checked_add(number)
        .unwrap()
}

fn window(from: i64, to: i64) -> Interval {
    Interval::new(hour(from).start(), hour(to).start()).unwrap()
}

/// Everything is ready ten minutes after its hour.
fn ready_at(number: i64) -> UtcInstant {
    UtcInstant::from(hour(number).start()).shifted(600).unwrap()
}

fn temperature(number: i64, value: Option<f64>) -> Truth {
    let time = hour(number).start().into();
    Truth {
        point: "isoc/Adygene".to_owned(),
        version: Sha256Digest::of(b"3638"),
        since: None,
        until: time,
        value: value.ok_or(Refusal::NoSample),
        observed_at: Some(time),
        ready_at: value.map(|_| ready_at(number)),
        is_repeat: false,
    }
}

fn gust_stream() -> Stream {
    let is_wanted = |one: &&Stream| one.site == ADYGENE && one.quantity == Quantity::Gust;
    *STREAMS.iter().find(is_wanted).unwrap()
}

/// A full hour, or one without messages.
fn wind(end: i64, gust: Option<f64>) -> WindHour {
    let of_full = |value: i128| gust.map(|_| value * 1_000_000_000);
    WindHour {
        end: hour(end),
        stream: gust_stream(),
        messages: if gust.is_some() { 6 } else { 0 },
        gust,
        span_ns: of_full(3000),
        shortest_pause_ns: of_full(600),
        ready_at: ready_at(end),
    }
}

fn temperatures(values: [Option<f64>; 5]) -> Vec<Truth> {
    let numbers = [0, 3, 6, 9, 12];
    let truths = numbers.into_iter().zip(values);
    truths
        .map(|(number, value)| temperature(number, value))
        .collect()
}

fn winds(gusts: [Option<f64>; 12]) -> Vec<WindHour> {
    (1..)
        .zip(gusts)
        .map(|(end, gust)| wind(end, gust))
        .collect()
}

fn cold(window: Interval, truths: &[Truth]) -> Fact {
    cold_fact(window, ColdStep::ThreeHours, truths, LIMITS).unwrap()
}

#[test]
fn j13_one_strong_hour_is_enough_but_does_not_give_the_maximum() {
    let mut gusts = [Some(5.0); 12];
    gusts[2] = Some(15.0);
    let whole = wind_fact(window(0, 12), &winds(gusts), LIMITS).unwrap();
    assert_eq!((whole.usable, whole.expected), (12, 12));
    assert_eq!((whole.outcome(), whole.extreme), (Some(true), Some(15.0)));
    assert_eq!(whole.ready_at, Some(ready_at(12)));

    gusts[8] = None;
    let hours = winds(gusts);
    let known = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
    assert_eq!((known.usable, known.is_complete), (11, false));
    assert_eq!((known.outcome(), known.extreme), (Some(true), None));
    // The half with the gap says nothing, the other one is known in full.
    let morning = wind_fact(window(0, 6), &hours, LIMITS).unwrap();
    assert_eq!(
        (morning.outcome(), morning.extreme),
        (Some(true), Some(15.0))
    );
    assert_eq!(
        wind_fact(window(6, 12), &hours, LIMITS).unwrap().outcome(),
        None
    );

    // Without the strong hour the gap may hide one.
    gusts[2] = Some(15.0_f64.next_down());
    let hidden = wind_fact(window(0, 12), &winds(gusts), LIMITS).unwrap();
    assert_eq!((hidden.outcome(), hidden.confirmed), (None, 0));
    gusts[8] = Some(0.0);
    let calm = wind_fact(window(0, 12), &winds(gusts), LIMITS).unwrap();
    assert_eq!(calm.outcome(), Some(false));
}

#[test]
fn j04_hour_that_is_not_full_can_only_confirm() {
    let mut hours = winds([Some(5.0); 12]);
    // Four messages: they do not make an hour, but the gust in them was there.
    hours[4].messages = 4;
    let doubtful = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
    assert_eq!((doubtful.usable, doubtful.outcome()), (11, None));
    hours[4].gust = Some(16.0);
    let strong = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
    assert_eq!((strong.outcome(), strong.extreme), (Some(true), None));

    // An hour that is absent, given twice or made by another instrument.
    let mut hours = winds([Some(5.0); 12]);
    hours.push(wind(7, Some(6.0)));
    assert_eq!(
        wind_fact(window(0, 12), &hours, LIMITS).unwrap().outcome(),
        None
    );
    // The hours that are left follow each other when the first or the last one is lost.
    for lost in [1, 7, 12] {
        let mut hours = winds([Some(5.0); 12]);
        hours.retain(|one| one.end != hour(lost));
        let absent = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
        assert_eq!((absent.usable, absent.outcome()), (11, None), "{lost}");
    }
    let mut hours = winds([Some(5.0); 12]);
    hours[6].stream.host = "other";
    let mixed = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
    assert_eq!((mixed.usable, mixed.outcome()), (12, None));
}

#[test]
fn gust_at_the_start_belongs_to_the_time_before() {
    let mut hours = winds([Some(5.0); 12]);
    hours.push(wind(0, Some(30.0)));
    hours.push(wind(13, Some(30.0)));
    let fact = wind_fact(window(0, 12), &hours, LIMITS).unwrap();
    assert_eq!((fact.outcome(), fact.expected), (Some(false), 12));
}

#[test]
fn j13_cold_at_noon_belongs_to_both_halves_and_once_to_the_day() {
    let truths = temperatures([Some(-5.0), Some(-6.0), Some(-10.0), Some(-7.0), Some(-3.0)]);
    let halves = [window(0, 6), window(6, 12)].map(|half| cold(half, &truths));
    assert_eq!(halves.map(|half| half.outcome()), [Some(true); 2]);
    assert_eq!(halves.map(|half| half.expected), [3, 3]);
    let day = cold(window(0, 12), &truths);
    assert_eq!((day.confirmed, day.usable, day.expected), (1, 5, 5));
    assert_eq!((day.outcome(), day.extreme), (Some(true), Some(-10.0)));

    // Both ends of the day are looked at.
    for end in [0, 4] {
        let mut values = [Some(-5.0); 5];
        values[end] = Some(-10.0);
        let day = cold(window(0, 12), &temperatures(values));
        assert_eq!(day.outcome(), Some(true), "{end}");
        values[end] = None;
        let day = cold(window(0, 12), &temperatures(values));
        assert_eq!((day.outcome(), day.extreme), (None, None), "{end}");
    }
}

#[test]
fn limit_of_the_cold_is_that_of_the_caller() {
    let day = window(0, 12);
    let lowest = |value| temperatures([Some(-5.0), Some(-6.0), Some(value), Some(-7.0), None]);
    let confirmed = |value, max_cold_c| {
        let limits = EventLimits {
            max_cold_c,
            ..LIMITS
        };
        let fact = cold_fact(day, ColdStep::ThreeHours, &lowest(value), limits).unwrap();
        (fact.confirmed, fact.outcome())
    };
    // The limit itself is cold, and next to it nothing is known because of the gap.
    assert_eq!(confirmed(-20.0, -20.0), (1, Some(true)));
    assert_eq!(confirmed((-20.0_f64).next_up(), -20.0), (0, None));
    assert_eq!(confirmed(-19.9, -10.0), (1, Some(true)));
}

#[test]
fn limit_of_the_wind_is_that_of_the_caller() {
    let mut gusts = [Some(5.0); 12];
    gusts[3] = Some(12.5);
    let outcome = |min_gust_ms| {
        let limits = EventLimits {
            min_gust_ms,
            ..LIMITS
        };
        wind_fact(window(0, 12), &winds(gusts), limits)
            .unwrap()
            .outcome()
    };
    assert_eq!(
        [12.5, 12.6, 15.0].map(outcome),
        [true, false, false].map(Some)
    );
}

#[test]
fn hourly_temperatures_are_another_fact() {
    let mut truths: Vec<_> = (0..=12)
        .map(|number| temperature(number, Some(-5.0)))
        .collect();
    truths[7] = temperature(7, Some(-11.0));
    let day = window(0, 12);
    let hourly = cold_fact(day, ColdStep::Hour, &truths, LIMITS).unwrap();
    assert_eq!((hourly.expected, hourly.outcome()), (13, Some(true)));
    // Nobody has looked at that hour.
    assert_eq!(cold(day, &truths).outcome(), Some(false));
    truths[7] = temperature(7, None);
    let hourly = cold_fact(day, ColdStep::Hour, &truths, LIMITS).unwrap();
    assert_eq!((hourly.usable, hourly.outcome()), (12, None));
    assert_eq!(cold(day, &truths).outcome(), Some(false));

    assert_eq!(
        cold_fact(window(0, 4), ColdStep::ThreeHours, &truths, LIMITS),
        None
    );
    let from = hour(0).start().checked_add(1).unwrap();
    let shifted = Interval::new(from, from.checked_add(12 * 3600).unwrap()).unwrap();
    assert_eq!(cold_fact(shifted, ColdStep::Hour, &truths, LIMITS), None);
    assert_eq!(wind_fact(shifted, &[], LIMITS), None);
}

#[test]
fn j13_wind_cold_and_rain_do_not_wait_for_each_other() {
    let day = window(0, 12);
    let calm = winds([Some(5.0); 12]);
    let warm = temperatures([Some(-5.0); 5]);
    let rain = BlockMark {
        block: window(0, 6),
        marks: vec![(hour(3).start(), Evidence::Now)],
        is_complete: false,
        revision: None,
        ready_at: None,
    };
    let known = |wind: &[WindHour], cold_at: &[Truth], rain: Option<bool>| {
        let factors = [
            wind_fact(day, wind, LIMITS).unwrap().outcome(),
            cold(day, cold_at).outcome(),
            rain,
        ];
        (
            at_least(1, &factors[..2]),
            [1, 2, 3].map(|k| at_least(k, &factors)),
        )
    };
    // The local answer is a no without any report of rain.
    let (local, all) = known(&calm, &warm, None);
    assert_eq!(
        (local, all),
        (Some(false), [None, Some(false), Some(false)])
    );
    let mut windy = calm.clone();
    windy[3].gust = Some(20.0);
    let (local, all) = known(&windy, &warm, None);
    assert_eq!((local, all), (Some(true), [Some(true), None, Some(false)]));
    // Neither the wind nor the cold is known, the rain is.
    let (local, all) = known(&[], &[], rain.outcome());
    assert_eq!((local, all), (None, [Some(true), None, None]));
    let nothing = wind_fact(day, &[], LIMITS).unwrap();
    assert_eq!(
        (nothing.usable, nothing.expected, nothing.ready_at),
        (0, 12, None)
    );
    let (local, _) = known(&[], &temperatures([Some(-12.0); 5]), None);
    assert_eq!(local, Some(true));
}

fn table(name: &str) -> Vec<BTreeMap<String, String>> {
    let text = fs::read_to_string(format!("{REFERENCE}{name}")).unwrap();
    let mut lines = text.lines().map(|line| line.split(',').map(str::to_owned));
    let names: Vec<String> = lines.next().unwrap().collect();
    lines
        .map(|line| names.iter().cloned().zip(line).collect())
        .collect()
}

/// The archive of 130 days of Adygene. Only counts are checked, so that a failure does not
/// print the measurements.
#[test]
fn archive_gives_the_same_facts() {
    let number = |text: &str| text.parse::<f64>().ok();
    let days: BTreeMap<String, [Fact; 6]> = table("obs.csv")
        .into_iter()
        .map(|row| {
            let read = |name: &str, count| -> Vec<_> {
                let names = (0..count).map(|place| format!("{name}{place}"));
                names.map(|name| number(&row[&name])).collect()
            };
            let truths = temperatures(read("c", 5).try_into().unwrap());
            let hours = winds(read("gust", 12).try_into().unwrap());
            let facts = [window(0, 12), window(0, 6), window(6, 12)].map(|part| {
                [
                    wind_fact(part, &hours, LIMITS).unwrap(),
                    cold(part, &truths),
                ]
            });
            (row["t"].clone(), facts.concat().try_into().unwrap())
        })
        .collect();
    let count = |is_it: &dyn Fn(&[Fact; 6]) -> bool| days.values().filter(|day| is_it(day)).count();
    let either = |facts: &[Fact]| at_least(1, &[facts[0].outcome(), facts[1].outcome()]);
    let both = |facts: &[Fact]| at_least(2, &[facts[0].outcome(), facts[1].outcome()]);
    let answers = [Some(true), Some(false), None];
    let answered = |of: &dyn Fn(&[Fact; 6]) -> Option<bool>| {
        answers.map(|answer| count(&|day| of(day) == answer))
    };
    // Counted from the table by another program: yes, no, not known.
    assert_eq!(answered(&|day| day[0].outcome()), [23, 101, 6]);
    assert_eq!(answered(&|day| day[1].outcome()), [33, 97, 0]);
    assert_eq!(answered(&|day| either(&day[..2])), [49, 77, 4]);
    assert_eq!(answered(&|day| both(&day[..2])), [7, 121, 2]);
    assert_eq!(answered(&|day| either(&day[2..4])), [41, 87, 2]);
    assert_eq!(answered(&|day| either(&day[4..])), [39, 89, 2]);
    let is_full = |day: &[Fact; 6]| day[0].is_complete && day[1].is_complete;
    assert_eq!(count(&is_full), 122);
    // Half of the days with a gap are known nevertheless.
    let is_known = |day: &[Fact; 6]| !is_full(day) && either(&day[..2]).is_some();
    assert_eq!(count(&is_known), 4);

    // The answers of the archive itself, for every date and lead.
    let expected = table("probabilities.csv");
    let same = |row: &BTreeMap<String, String>| {
        let day = &days[&row["t"]];
        let is_full = is_full(day);
        let told = |name: &str| number(&row[name]).map(|value| value > 0.5);
        let near = |name: &str, value: Option<f64>| match (number(&row[name]), value) {
            (Some(one), Some(other)) => (one - other).abs() < 1e-6,
            (one, other) => one.is_none() && other.is_none(),
        };
        let of_full = |answer: Option<bool>| answer.filter(|_| is_full);
        (row["local"] == "True") == is_full
            && told("yWC") == of_full(either(&day[..2]))
            && told("yW") == of_full(day[0].outcome())
            && told("yC") == of_full(day[1].outcome())
            && near("gust", day[0].extreme)
            && near("temp", day[1].extreme)
    };
    let agreed = expected.iter().filter(|row| same(row)).count();
    assert_eq!((agreed, expected.len()), (390, 390));
}
