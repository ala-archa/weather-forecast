//! Full hours of wind at Adygene: J04 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use ala::domain::{Quality, Sha256Digest, StationSample, StationSeries, UtcHour, UtcInstant};
use ala::ingest::LabelError;
use ala::ingest::isoc::{
    ADYGENE, GOLUBIN, ISOC, NoLabel, Quantity, STREAMS, Stream, WindHour, strongest_gust, wind_hour,
};
use ala::store::{KnownSample, KnownSeries};

/// Start of the hour that ends at 01 UTC.
const START: &str = "2026-12-29T00:00:00Z";
const FIVE: [i64; 5] = [300, 900, 1500, 2100, 2700];

fn end(number: i64) -> UtcHour {
    let start: UtcHour = START.parse().unwrap();
    start.checked_add(number).unwrap()
}

fn at(second: i64) -> UtcInstant {
    START
        .parse::<UtcInstant>()
        .unwrap()
        .shifted(second)
        .unwrap()
}

fn stream(quantity: Quantity) -> Stream {
    let is_wanted = |one: &&Stream| one.site == ADYGENE && one.quantity == quantity;
    *STREAMS.iter().find(is_wanted).unwrap()
}

fn add(known: &mut KnownSeries, time: UtcInstant, [gust, speed, from]: [f64; 3]) {
    let parts = [
        (Quantity::Gust, gust),
        (Quantity::WindSpeed, speed),
        (Quantity::WindFrom, from),
    ];
    for (quantity, value) in parts {
        let stream = stream(quantity);
        let series = StationSeries {
            source: ISOC.parse().unwrap(),
            station: stream.site.name.to_owned(),
            channel: stream.channel.to_owned(),
            host: stream.host.to_owned(),
            device: String::new(),
            field: stream.field.to_owned(),
            unit: quantity.sent_unit().to_owned(),
        };
        let received_at = time.shifted(60).unwrap();
        known.entry(series).or_default().push(KnownSample {
            sample: StationSample {
                observed_at: time,
                since: None,
                text: None,
                message: None,
                is_rounded: false,
                value: Some(value),
                qc: Quality::Ok,
            },
            revision: 0,
            answer: Sha256Digest::of(b""),
            received_at,
            ready_at: received_at,
        });
    }
}

/// Gusts at seconds after the start of the first hour.
fn gusts(samples: &[(i64, f64)]) -> KnownSeries {
    let mut known = KnownSeries::new();
    for &(second, gust) in samples {
        add(&mut known, at(second), [gust, gust / 2.0, 200.0]);
    }
    known
}

fn hour_of(known: &KnownSeries, number: i64) -> WindHour {
    wind_hour(end(number), end(9), ADYGENE.name, known, STREAMS)
        .unwrap()
        .unwrap()
}

fn is_full(seconds: &[i64]) -> bool {
    let samples: Vec<_> = seconds.iter().map(|&second| (second, 5.0)).collect();
    hour_of(&gusts(&samples), 1).is_full()
}

#[test]
fn j04_five_messages_make_an_hour_full() {
    let samples = FIVE.map(|second| (second, second as f64 / 300.0));
    let hour = hour_of(&gusts(&samples), 1);
    assert_eq!((hour.messages, hour.gust), (5, Some(9.0)));
    assert_eq!(hour.span_ns, Some(2_400_000_000_000));
    assert_eq!(hour.shortest_pause_ns, Some(600_000_000_000));
    assert!(hour.is_full() && !hour.is_strict());
    assert_eq!(hour.stream.quantity, Quantity::Gust);
}

#[test]
fn j04_too_few_too_dense_or_too_short_hours_are_not_full() {
    assert!(!is_full(&FIVE[..4]));
    // Long enough, so that only their number speaks against them.
    assert!(!is_full(&[300, 1200, 2100, 3000]));
    assert!(is_full(&[300, 900, 1500, 2100, 2600]));
    assert!(!is_full(&[300, 900, 1500, 2100, 2599]));
    assert!(is_full(&[300, 600, 1500, 2100, 2700]));
    assert!(!is_full(&[300, 599, 1500, 2100, 2700]));
    assert!(is_full(&[1, 501, 1001, 1501, 2001, 2501, 3001]));
    assert!(!is_full(&[1, 501, 1001, 1501, 2001, 2501, 3001, 3501]));
}

#[test]
fn j04_end_belongs_to_the_hour_and_start_to_the_one_before() {
    let known = gusts(&[(0, 30.0), (600, 1.0), (3600, 20.0), (4200, 2.0)]);
    let first = hour_of(&known, 1);
    assert_eq!((first.messages, first.gust), (2, Some(20.0)));
    let second = hour_of(&known, 2);
    assert_eq!((second.messages, second.gust), (1, Some(2.0)));
}

#[test]
fn j04_message_delivered_twice_counts_once() {
    let mut known = gusts(&[]);
    for second in FIVE {
        let time = at(second);
        for copy in [
            time,
            time.checked_add(std::time::Duration::from_millis(700))
                .unwrap(),
        ] {
            add(&mut known, copy, [5.0, 2.0, 200.0]);
        }
    }
    let hour = hour_of(&known, 1);
    assert_eq!(hour.messages, 5);
    assert!(hour.is_full());
    // A copy on the other side of the start belongs to the hour before.
    let known = gusts(&[(0, 5.0), (1, 5.0), (600, 4.0)]);
    assert_eq!(hour_of(&known, 1).messages, 1);
    // Different contents a moment apart are not a copy, such an hour is doubtful.
    let known = gusts(&[
        (300, 5.0),
        (301, 6.0),
        (900, 5.0),
        (1500, 5.0),
        (2100, 5.0),
        (2700, 5.0),
    ]);
    assert!(!hour_of(&known, 1).is_full());
}

#[test]
fn j04_another_host_does_not_fill_the_gaps() {
    let mut known = gusts(&FIVE.map(|second| (second, 5.0))[..4]);
    let foreign: Vec<_> = gusts(&[(2700, 50.0)])
        .into_iter()
        .map(|(mut series, samples)| {
            series.host = "peter".to_owned();
            (series, samples)
        })
        .collect();
    known.extend(foreign);
    let hour = hour_of(&known, 1);
    assert_eq!((hour.messages, hour.gust), (4, Some(5.0)));
    assert!(!hour.is_full());
}

#[test]
fn j04_contradicting_or_partial_messages_are_left_out() {
    let mut known = gusts(&FIVE.map(|second| (second, 5.0)));
    for (second, message) in [
        (3000, [4.0, 5.0, 200.0]),
        (3100, [121.0, 5.0, 200.0]),
        (3200, [95.0, 91.0, 200.0]),
        (3300, [50.0, 5.0, 361.0]),
        (3400, [f64::NAN, 5.0, 200.0]),
    ] {
        add(&mut known, at(second), message);
    }
    let gust = stream(Quantity::Gust);
    let (_, samples) = known
        .iter_mut()
        .find(|(series, _)| gust.is(series))
        .unwrap();
    let mut alone = samples[0].clone();
    alone.sample.observed_at = at(3500);
    alone.sample.value = Some(60.0);
    samples.push(alone);
    let hour = hour_of(&known, 1);
    assert_eq!((hour.messages, hour.gust), (5, Some(5.0)));
}

#[test]
fn j04_zeros_are_full_but_not_strict() {
    let six = [300, 900, 1500, 2100, 2700, 3300];
    let zeros = hour_of(&gusts(&six.map(|second| (second, 0.0))), 1);
    assert_eq!((zeros.is_full(), zeros.is_strict()), (true, false));
    let wind = hour_of(&gusts(&six.map(|second| (second, 0.1))), 1);
    assert!(wind.is_strict());
}

#[test]
fn j04_three_hours_need_every_hour() {
    let day: Vec<_> = (0..3)
        .flat_map(|hour| FIVE.map(|second| (hour * 3600 + second, 4.0 + hour as f64)))
        .collect();
    let known = gusts(&day);
    let hours = [1, 2, 3].map(|number| hour_of(&known, number));
    assert_eq!(strongest_gust(&hours), Some(6.0));
    assert_eq!(strongest_gust(&[hours[0], hours[2]]), None);
    assert_eq!(strongest_gust(&[]), None);
    let without: Vec<_> = day.into_iter().filter(|one| one.0 / 3600 != 1).collect();
    let known = gusts(&without);
    let hours = [1, 2, 3].map(|number| hour_of(&known, number));
    assert_eq!((hours[1].messages, hours[1].gust), (0, None));
    assert_eq!(strongest_gust(&hours), None);
}

#[test]
fn hour_uses_only_what_was_known_at_the_cutoff() {
    let known = gusts(&FIVE.map(|second| (second, 5.0)));
    let ask = |end, cutoff, station| wind_hour(end, cutoff, station, &known, STREAMS);
    let open = ask(end(2), end(1), ADYGENE.name);
    assert_eq!(open, Err(LabelError::WindowOpen(end(2))));
    let mut late = gusts(&[(3590, 5.0)]);
    let hour = wind_hour(end(1), end(1), ADYGENE.name, &late, STREAMS);
    assert_eq!(hour, Err(LabelError::AfterCutoff));
    late = gusts(&[(600, 5.0)]);
    let hour = wind_hour(end(1), end(1), ADYGENE.name, &late, STREAMS);
    assert_eq!(hour.unwrap().unwrap().ready_at, at(3600));
    let hour = wind_hour(
        end(1),
        end(2),
        ADYGENE.name,
        &gusts(&[(3590, 5.0)]),
        STREAMS,
    );
    assert_eq!(hour.unwrap().unwrap().ready_at, at(3650));
    assert_eq!(ask(end(1), end(2), "Nowhere"), Ok(Err(NoLabel::NoStream)));
    let other = ask(end(1), end(2), GOLUBIN.name).unwrap().unwrap();
    assert_eq!(other.gust, None);
}
