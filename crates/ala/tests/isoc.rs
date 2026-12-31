#![allow(clippy::unwrap_used, clippy::panic)]

//! The approved series of ISOC and their hourly labels. The measurements are read from
//! the specification and stay there.

use std::collections::BTreeMap;
use std::fs;

use ala::domain::{
    Gap, Quality, Reading, Sha256Digest, StationSample, StationSeries, Suspicion, UtcHour,
    UtcInstant,
};
use ala::ingest::LabelError;
use ala::ingest::isoc::{
    ADYGENE, GOLUBIN, ISOC, NoLabel, Quantity, STREAMS, StationLabel, Stream, StreamPeriod,
    between, density, station_label, without_repeats,
};
use ala::store::{KnownSample, KnownSeries};

const SECOND: i128 = 1_000_000_000;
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

fn hour(number: u32) -> UtcHour {
    format!("2026-12-29T{number:02}:00:00Z").parse().unwrap()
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
            since: None,
            is_rounded: false,
            value: Some(value),
            text: None,
            message: None,
            qc: Quality::Ok,
        },
        revision: 0,
        answer: Sha256Digest::of(b""),
        received_at,
        ready_at: received_at,
    }
}

fn adygene(samples: &[(&str, f64)]) -> KnownSeries {
    let samples = samples.iter().map(|(time, value)| known(at(time), *value));
    let stream = temperature_of(ADYGENE.name)[0];
    KnownSeries::from([(series(stream), samples.collect())])
}

fn label(known: &KnownSeries) -> Result<StationLabel, NoLabel> {
    station_label(hour(10), hour(12), ADYGENE.name, known, STREAMS).unwrap()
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

/// T15: the errors of Golubin divided by the instrument that is approved for the hour.
#[test]
fn errors_of_golubin_are_divided_by_the_instrument() {
    let rows = adapters("trio_d1_errors.csv");
    let mut groups: BTreeMap<u32, Vec<(f64, f64)>> = BTreeMap::new();
    let mut all = Vec::new();
    for row in &rows {
        let start = row["utc"].parse::<UtcHour>().unwrap().start();
        let window = (
            start.checked_add(-900).unwrap(),
            start.checked_add(901).unwrap(),
        );
        let streams = temperature_of(GOLUBIN.name);
        let mut fitting = streams.iter().filter(|one| one.period.touches(window));
        let stream = fitting.next().unwrap();
        assert!(fitting.next().is_none());
        let topic = format!("KG/golubina/brndsn/d/{}/helix", row["golubin_stream"]);
        assert_eq!(stream.channel, topic);
        let pair = (row["hut"].parse().unwrap(), row["golubin"].parse().unwrap());
        groups.entry(stream.sensor_epoch).or_default().push(pair);
        all.push(pair);
    }
    for (pairs, count, expected) in [
        (&all, 1278, 0.179_527),
        (&groups[&1], 953, 0.001_220),
        (&groups[&2], 325, 0.398_327),
    ] {
        assert_eq!(pairs.len(), count);
        assert!((correlation(pairs) - expected).abs() < 1e-6);
    }
}

fn correlation(pairs: &[(f64, f64)]) -> f64 {
    let count = pairs.len() as f64;
    let mean = |value: fn(&(f64, f64)) -> f64| pairs.iter().map(value).sum::<f64>() / count;
    let (x, y) = (mean(|pair| pair.0), mean(|pair| pair.1));
    let sum = |value: &dyn Fn(f64, f64) -> f64| -> f64 {
        pairs.iter().map(|pair| value(pair.0 - x, pair.1 - y)).sum()
    };
    sum(&|a, b| a * b) / (sum(&|a, _| a * a) * sum(&|_, b| b * b)).sqrt()
}

/// T15: Big Ala-Archa measures twice an hour, the nearest time is far from the hour.
#[test]
fn labels_of_big_ala_archa_repeat_the_archive() {
    let rows = adapters("big_hourly.csv");
    let moment = |row: &BTreeMap<String, String>, offset: &str| {
        let start: UtcInstant = row["time_utc"].parse().unwrap();
        UtcInstant::from_unix_nanos(start.unix_nanos().unwrap() + nanos(offset)).unwrap()
    };
    let mut samples = BTreeMap::new();
    for row in &rows {
        for (offset, value) in [
            ("offset_s", "temp_c"),
            ("offset_before_s", "before_c"),
            ("offset_after_s", "after_c"),
        ] {
            if let Some(value) = row.get(value).filter(|value| !value.is_empty()) {
                samples.insert(moment(row, &row[offset]), value.parse::<f64>().unwrap());
            }
        }
    }
    let samples = samples.into_iter().map(|(time, value)| known(time, value));
    let stream = temperature_of("Big Ala-Archa")[0];
    let known = KnownSeries::from([(series(stream), samples.collect())]);
    let cutoff = "2027-01-02T00:00:00Z".parse().unwrap();
    let mut offsets = Vec::new();
    for row in &rows {
        let hour = row["time_utc"].parse().unwrap();
        // The store gives only the neighbourhood of the hour as well.
        let (from, to) = ala::ingest::label_window(hour).unwrap();
        let near = known.iter().map(|(series, samples)| {
            let start = samples.partition_point(|one| one.sample.observed_at < from);
            let end = samples.partition_point(|one| one.sample.observed_at <= to);
            (series.clone(), samples[start..end].to_vec())
        });
        let found = station_label(hour, cutoff, "Big Ala-Archa", &near.collect(), STREAMS);
        let found = found.unwrap().unwrap();
        assert_eq!(found.offset_ns(), i128::from(nanos(&row["offset_s"])));
        let (Reading::Valid(value) | Reading::Suspect(value)) = found.temperature else {
            panic!("no value at {hour}");
        };
        assert_eq!(value, row["temp_c"].parse::<f64>().unwrap());
        offsets.push(found.offset_ns().abs());
    }
    offsets.sort_unstable();
    assert_eq!(offsets.len(), 2347);
    let median = offsets[offsets.len() / 2] as f64 / SECOND as f64;
    assert!((median - 828.3).abs() < 0.05, "{median}");
}

/// T15: the other way to match the same measurements, only for a comparison.
#[test]
fn line_between_the_measurements_of_big_ala_archa_repeats_the_archive() {
    let rows = adapters("big_hourly.csv");
    let stream = temperature_of("Big Ala-Archa")[0];
    let cutoff = "2027-01-02T00:00:00Z".parse().unwrap();
    let mut differences = Vec::new();
    let mut unsound = 0;
    for row in &rows {
        let hour: UtcHour = row["time_utc"].parse().unwrap();
        let start = UtcInstant::from(hour.start());
        let side = |offset: &str, value: &str| {
            let value = row[value].parse().ok()?;
            let time = start.unix_nanos().unwrap() + nanos(&row[offset]);
            Some(known(UtcInstant::from_unix_nanos(time).unwrap(), value))
        };
        let sides = [
            side("offset_before_s", "before_c"),
            side("offset_after_s", "after_c"),
        ];
        let known = KnownSeries::from([(series(stream), sides.into_iter().flatten().collect())]);
        let found = between(hour, cutoff, "Big Ala-Archa", &known, STREAMS).unwrap();
        let Ok(expected) = row["interp_c"].parse::<f64>() else {
            assert_eq!(found, None, "{hour}");
            continue;
        };
        let Some(found) = found else {
            unsound += 1;
            continue;
        };
        assert!((found.value - expected).abs() < 6e-6, "{hour}");
        differences.push((expected - row["temp_c"].parse::<f64>().unwrap()).abs());
    }
    assert_eq!((differences.len(), unsound), (2323, 0));
    differences.sort_unstable_by(f64::total_cmp);
    let mean = differences.iter().sum::<f64>() / differences.len() as f64;
    assert!((mean - 0.23).abs() < 0.005, "{mean}");
    assert!((differences[2323 * 9 / 10] - 0.54).abs() < 0.01);
}

#[test]
fn line_needs_two_sound_measurements_on_both_sides() {
    let of = |samples: &[(&str, f64)]| {
        let known = adygene(samples);
        between(hour(10), hour(12), ADYGENE.name, &known, STREAMS)
            .unwrap()
            .map(|one| one.value)
    };
    assert_eq!(of(&[("09:50:00", 1.0), ("10:10:00", 3.0)]), Some(2.0));
    assert_eq!(of(&[("09:50:00", 1.0), ("10:25:00", 8.0)]), Some(3.0));
    assert_eq!(of(&[("09:50:00", 1.0), ("10:25:01", 8.0)]), None);
    // The one of the hour itself is on neither side.
    assert_eq!(of(&[("09:50:00", 1.0), ("10:00:00", 3.0)]), None);
    let around = [("09:50:00", 1.0), ("10:00:00", 9.0), ("10:10:00", 3.0)];
    assert_eq!(of(&around), Some(2.0));
    // A sound one further away does not stand for the bad one.
    let mut known = adygene(&[("09:40:00", 1.0), ("09:50:00", 1.0), ("10:10:00", 3.0)]);
    let find = |known: &KnownSeries, cutoff: u32| {
        between(hour(10), hour(cutoff), ADYGENE.name, known, STREAMS)
    };
    assert!(find(&known, 12).unwrap().is_some());
    assert!(matches!(find(&known, 10), Err(LabelError::WindowOpen(_))));
    known.values_mut().next().unwrap()[1].sample.qc = Quality::Invalid;
    assert_eq!(find(&known, 12).unwrap(), None);
    known.values_mut().next().unwrap()[1].ready_at = at("12:00:01");
    assert!(matches!(find(&known, 12), Err(LabelError::AfterCutoff)));
}

/// Exact, a float would lose the last digits.
fn nanos(seconds: &str) -> i64 {
    let (sign, digits) = seconds
        .strip_prefix('-')
        .map_or((1, seconds), |rest| (-1, rest));
    let (whole, part) = digits.split_once('.').unwrap_or((digits, ""));
    let part = format!("{part:0<9}");
    sign * (whole.parse::<i64>().unwrap() * 1_000_000_000 + part.parse::<i64>().unwrap())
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
fn nearest_measurement_is_chosen_before_its_quality() {
    let found = label(&adygene(&[("09:52:00", -5.0), ("10:02:00", -5.2)])).unwrap();
    assert_eq!(found.temperature, Reading::Valid(-5.2));
    assert_eq!(found.offset_ns(), 120 * SECOND);
    assert_eq!(found.ready_at, at("10:15:00"));
    // The earlier one of two equally near.
    let found = label(&adygene(&[("09:58:00", -5.0), ("10:02:00", -5.2)])).unwrap();
    assert_eq!(found.offset_ns(), -120 * SECOND);
    // Both ends of the window belong to it.
    for (time, is_found) in [
        ("09:45:00", true),
        ("10:15:00", true),
        ("09:44:59.999999999", false),
        ("10:15:00.000000001", false),
    ] {
        let found = label(&adygene(&[(time, -5.0)]));
        assert_eq!(found.is_ok(), is_found, "{time}");
    }
    // An impossible value is not replaced by a good one, neither is a withdrawn one.
    let found = label(&adygene(&[("09:52:00", -5.0), ("10:02:00", 85.0)])).unwrap();
    assert_eq!(found.temperature, Reading::Missing(Gap::Invalid));
    let mut gone = adygene(&[("09:52:00", -5.0), ("10:02:00", -5.2)]);
    let last = &mut gone.values_mut().next().unwrap()[1];
    (last.sample.value, last.sample.qc) = (None, Quality::Missing);
    last.ready_at = at("11:30:00");
    let found = label(&gone).unwrap();
    assert_eq!(found.temperature, Reading::Missing(Gap::Absent));
    assert_eq!(found.ready_at, at("11:30:00"));
}

/// The rules for a sensor that measures every minute do not fit these stations.
#[test]
fn only_jumps_make_a_measurement_suspicious() {
    let found = label(&adygene(&[("10:00:00", -5.0), ("10:10:00", 5.1)])).unwrap();
    assert_eq!(found.temperature, Reading::Suspect(-5.0));
    assert_eq!(
        found.reasons.into_iter().collect::<Vec<_>>(),
        [Suspicion::Jump, Suspicion::SharpJump]
    );
    // Different values of one moment are usual here, the hut would call it a collision.
    let found = label(&adygene(&[("10:00:00", -5.0), ("10:00:00.5", -5.1)])).unwrap();
    assert_eq!(found.temperature, Reading::Valid(-5.0));
}

/// Nothing is averaged or replaced: another host, instrument or unit is another series.
#[test]
fn other_series_do_not_speak_for_the_approved_one() {
    let approved = adygene(&[("10:05:00", -5.0)]);
    let (series, _) = approved.iter().next().unwrap();
    let others = [
        StationSeries {
            host: "iotdata".to_owned(),
            ..series.clone()
        },
        StationSeries {
            device: "sensor=2".to_owned(),
            ..series.clone()
        },
        StationSeries {
            unit: "K".to_owned(),
            ..series.clone()
        },
        StationSeries {
            channel: "KG/adygene/d/ws1/helix".to_owned(),
            ..series.clone()
        },
        StationSeries {
            station: GOLUBIN.name.to_owned(),
            ..series.clone()
        },
    ];
    let mut known: KnownSeries = others
        .into_iter()
        .map(|series| (series, vec![self::known(at("10:00:00"), 20.0)]))
        .collect();
    assert_eq!(label(&known), Err(NoLabel::NoSample));
    known.extend(approved);
    assert_eq!(label(&known).unwrap().temperature, Reading::Valid(-5.0));
}

#[test]
fn undecided_hours_have_no_label() {
    let known = adygene(&[("10:05:00", -5.0)]);
    let ask = |station, streams: &[Stream]| {
        station_label(hour(10), hour(12), station, &known, streams).unwrap()
    };
    let one = *temperature_of(ADYGENE.name)[0];
    let unix = |text: &str| at(text).second().unix();
    let replaced_at = |time| {
        let old = Stream {
            period: StreamPeriod::new(0, Some(unix(time))),
            ..one
        };
        let new = Stream {
            channel: "KG/adygene/brndsn/d/ws2/helix",
            sensor_epoch: 2,
            period: StreamPeriod::new(unix(time), None),
            ..one
        };
        [old, new]
    };
    assert_eq!(
        ask(ADYGENE.name, &[one, one]),
        Err(NoLabel::AmbiguousStream)
    );
    // A replacement near the hour, up to the edge of its window.
    let ambiguous = Err(NoLabel::AmbiguousStream);
    assert_eq!(ask(ADYGENE.name, &replaced_at("10:15:00")), ambiguous);
    assert_eq!(ask(ADYGENE.name, &replaced_at("09:45:01")), ambiguous);
    assert_eq!(
        ask(ADYGENE.name, &replaced_at("09:45:00")),
        Err(NoLabel::NoSample)
    );
    assert!(ask(ADYGENE.name, &replaced_at("10:15:01")).is_ok());
    assert_eq!(ask("Choktal", STREAMS), Err(NoLabel::NoStream));
    assert_eq!(NoLabel::AmbiguousStream.to_string(), "ambiguous_stream");
    // Between the two instruments of Golubin.
    let november = "2026-11-20T10:00:00Z".parse().unwrap();
    let found = station_label(
        november,
        hour(0),
        GOLUBIN.name,
        &KnownSeries::new(),
        STREAMS,
    );
    assert_eq!(found, Ok(Err(NoLabel::NoStream)));
}

#[test]
fn label_waits_for_its_window_and_refuses_the_future() {
    let known = adygene(&[("10:05:00", -5.0)]);
    let ask = |cutoff| station_label(hour(10), hour(cutoff), ADYGENE.name, &known, STREAMS);
    assert_eq!(ask(10), Err(LabelError::WindowOpen(hour(10))));
    let mut late = known.clone();
    late.values_mut().next().unwrap()[0].ready_at = at("11:00:00.000000001");
    let found = station_label(hour(10), hour(11), ADYGENE.name, &late, STREAMS);
    assert_eq!(found, Err(LabelError::AfterCutoff));
    assert!(ask(11).is_ok());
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
