#![allow(clippy::unwrap_used, clippy::panic)]

//! The approved series of ISOC. The measurements are read from the
//! specification and stay there.

use std::collections::BTreeMap;
use std::fs;

use ala::domain::{Gap, Quality, Reading, StationSample, StationSeries, UtcHour, UtcInstant};
use ala::ingest::isoc::{
    ADYGENE, GOLUBIN, ISOC, Quantity, STREAMS, Stream, density, without_repeats,
};
use ala::store::{KnownSample, KnownSeries};

const DOC: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../doc");

/// Rows of a table by the names of its columns.
fn table(path: &str) -> Vec<BTreeMap<String, String>> {
    let text = fs::read_to_string(format!("{DOC}/{path}")).unwrap();
    let mut lines = text.lines();
    let names: Vec<_> = lines.next().unwrap().split(',').collect();
    lines
        .map(|line| {
            let cells = line.split(',').map(str::to_owned);
            names
                .iter()
                .map(|name| (*name).to_owned())
                .zip(cells)
                .collect()
        })
        .collect()
}

fn adapters(name: &str) -> Vec<BTreeMap<String, String>> {
    table(&format!(
        "ala-archa-spec-v1.2-temperature-addendum/reference/adapters/{name}"
    ))
}

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn series(stream: &Stream) -> StationSeries {
    StationSeries {
        source: ISOC.parse().unwrap(),
        station: stream.site.name.to_owned(),
        channel: stream.channel.to_owned(),
        host: stream.host.to_owned(),
        device: String::new(),
        field: stream.field.to_owned(),
        unit: stream.quantity.sent_unit().to_owned(),
    }
}

fn temperature_of(station: &str) -> Vec<&'static Stream> {
    let is_wanted =
        |one: &&Stream| one.site.name == station && one.quantity == Quantity::Temperature;
    STREAMS.iter().filter(is_wanted).collect()
}

fn known(observed_at: UtcInstant, value: f64) -> KnownSample {
    let received_at = observed_at.shifted(60).unwrap();
    KnownSample {
        sample: StationSample {
            observed_at,
            is_rounded: false,
            value: Some(value),
            qc: Quality::Ok,
        },
        received_at,
        ready_at: received_at,
    }
}

fn adygene(samples: &[(&str, f64)]) -> KnownSeries {
    let samples = samples.iter().map(|(time, value)| known(at(time), *value));
    let stream = temperature_of(ADYGENE.name)[0];
    KnownSeries::from([(series(stream), samples.collect())])
}

#[test]
fn approved_series_are_those_of_the_audit() {
    for row in adapters("isoc_streams.csv") {
        let streams = temperature_of(&row["station"]);
        let stream = streams
            .iter()
            .find(|one| one.channel == row["topic"])
            .unwrap();
        assert_eq!(stream.host, row["host"]);
        // The rows tell the hours that have a label.
        for time in [&row["first_utc"], &row["last_utc"]] {
            let start = time.parse::<UtcHour>().unwrap().start();
            let window = (
                start.checked_add(-900).unwrap(),
                start.checked_add(901).unwrap(),
            );
            assert!(stream.period.touches(window), "{row:?}");
        }
        assert_eq!(
            streams
                .iter()
                .filter(|one| one.period.touches(window_of(&row)))
                .count(),
            1
        );
    }
    for row in table("ala-archa-rust-spec-v1.0/evidence/isoc-kg-stations.csv") {
        for stream in STREAMS.iter().filter(|one| one.site.name == row["station"]) {
            let site = stream.site;
            assert_eq!(site.latitude, row["lat"].parse::<f64>().unwrap());
            assert_eq!(site.longitude, row["lon"].parse::<f64>().unwrap());
            assert_eq!(site.height_m, row["elev_m"].parse::<f64>().unwrap());
        }
    }
    let time = |text: &str| text.parse::<UtcInstant>().unwrap().second();
    let golubin = temperature_of(GOLUBIN.name);
    let (first, second) = (golubin[0].period, golubin[1].period);
    assert_ne!(golubin[0].sensor_epoch, golubin[1].sensor_epoch);
    assert!(first.contains(time("2026-08-26T09:10:19Z")));
    assert!(!first.contains(time("2026-08-26T09:10:18Z")));
    assert!(first.contains(time("2026-10-21T20:19:41Z")));
    assert!(!first.contains(time("2026-10-21T20:19:42Z")));
    assert!(second.contains(time("2026-12-15T06:10:44Z")));
    assert!(!second.contains(time("2026-12-15T06:10:43Z")));
    // What the audit has found to be useless.
    for stream in STREAMS {
        let is_zero_wind = ["Big Ala-Archa", "Tatyr"].contains(&stream.site.name)
            && matches!(stream.quantity, Quantity::WindSpeed | Quantity::Gust);
        assert!(!stream.channel.ends_with("8in1") && !stream.field.contains("Rain"));
        assert!(!is_zero_wind);
    }
}

fn window_of(row: &BTreeMap<String, String>) -> (ala::domain::UtcSecond, ala::domain::UtcSecond) {
    let time = |name: &str| row[name].parse::<UtcHour>().unwrap().start();
    (time("first_utc"), time("last_utc"))
}

/// Two instruments of one quantity never have the same number within a site.
#[test]
fn every_instrument_has_its_own_number() {
    let mut seen = BTreeMap::new();
    for one in STREAMS {
        let key = (one.site.name, one.quantity, one.sensor_epoch);
        assert!(seen.insert(key, one.channel).is_none(), "{key:?}");
    }
}

#[test]
fn repeats_within_a_second_are_left_out_of_one_series() {
    let known = adygene(&[
        ("10:00:00", -10.5),
        ("10:00:01", -10.5),
        // Compared with the last left one, not with the last one.
        ("10:00:01.5", -10.5),
        ("10:00:02", -10.6),
        ("10:00:02.1", -10.5),
        ("10:20:00", -10.5),
    ]);
    let samples = known.values().next().unwrap();
    let left: Vec<_> = without_repeats(samples)
        .into_iter()
        .map(|one| one.sample.observed_at)
        .collect();
    let expected = [
        "10:00:00",
        "10:00:01.5",
        "10:00:02",
        "10:00:02.1",
        "10:20:00",
    ]
    .map(at);
    assert_eq!(left, expected);

    let mut samples = samples.clone();
    let mut gone = samples[5].clone();
    gone.sample.observed_at = at("12:00:00");
    (gone.sample.value, gone.sample.qc) = (None, Quality::Missing);
    samples.push(gone);
    let found = density(&samples);
    assert_eq!(
        (found.samples, found.without_repeats, found.hours),
        (6, 5, 1)
    );
    let pause = at("10:20:00").nanos_since(at("10:00:02.1"));
    assert_eq!(found.longest_pause_ns, Some(pause));
    assert_eq!(density(&samples[..1]).longest_pause_ns, None);
}

#[test]
fn units_and_limits_are_checked() {
    use Quantity::{Gust, Humidity, Pressure, Temperature, WindFrom, WindSpeed};
    let read = |quantity: Quantity, value| quantity.read(Some(value));
    assert_eq!(read(Pressure, 65_065.0), Reading::Valid(650.65));
    for (quantity, good, bad) in [
        (Temperature, [-70.0, 55.0], [-70.1, 55.1]),
        (Pressure, [45_000.0, 110_000.0], [44_999.0, 650.0]),
        (Humidity, [0.0, 100.0], [-0.1, 100.1]),
        (WindSpeed, [0.0, 90.0], [-0.1, 90.1]),
        (Gust, [0.0, 120.0], [-0.1, 120.1]),
        (WindFrom, [0.0, 360.0], [-0.1, 360.1]),
    ] {
        for value in good {
            assert!(
                read(quantity, value).usable().is_some(),
                "{quantity:?} {value}"
            );
        }
        for value in bad.into_iter().chain([f64::NAN]) {
            assert_eq!(
                read(quantity, value),
                Reading::Missing(Gap::Invalid),
                "{quantity:?} {value}"
            );
        }
        assert_eq!(quantity.read(None), Reading::Missing(Gap::Absent));
    }
}
