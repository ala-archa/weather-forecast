#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::Read;
use std::sync::{Arc, Mutex};

use flate2::read::{DeflateDecoder, GzDecoder};
use serde_json::{Value, json};

use ala::core::at_least;
use ala::domain::{Gap, Interval, Quality, StationSample, StationSeries, UtcHour, UtcSecond};
use ala::geo::LonLat;
use ala::ingest::wis2::{
    Amount, PeriodReason, Precipitation, WeatherReport, block_marks, weather_reports,
};
use ala::ingest::{ControlPoint, Refusal, availability, control_points, temperatures, waters};

use super::*;
use crate::stations::PollError;
use crate::stations::emulator::{Emulator, Valley, second};

const FIXTURE: &str =
    include_str!("../../../../doc/ala-archa-rust-spec-v1.0/inputs/wis2.sample.json");
const AUDIT: &str = "ala-archa-rust-spec-v1.0/evidence/wis2-kg-audit.zip";
const JOINT: &str =
    "ala-archa-spec-v1.3.1-weather-windows/evidence/ala-archa-joint-weather-2026.zip";
const ALA_ARCHA: &str = "0-417-0-38486";
const RAIN: &str = "total_precipitation_or_total_water_equivalent";
const HOUR: i64 = 3600;
const DAY: i64 = 24 * HOUR;

fn unix(text: &str) -> i64 {
    text.parse::<UtcSecond>().unwrap().unix()
}

fn instant(text: &str) -> UtcInstant {
    text.parse().unwrap()
}

/// A question as the node sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    station: String,
    from: i64,
    to: i64,
    limit: usize,
}

fn understand(head: &str, _: &[u8]) -> Asked {
    let target = head.split(' ').nth(1).unwrap();
    assert!(head.starts_with("GET "), "{head}");
    let url = Url::parse("http://node").unwrap().join(target).unwrap();
    assert_eq!(url.path(), PATH);
    let mut query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
    let mut take = |name: &str| query.remove(name).unwrap();
    assert_eq!(take("f"), "json");
    let time = take("datetime");
    let (from, to) = time.split_once('/').unwrap();
    let asked = Asked {
        station: take("wigos_station_identifier"),
        from: unix(from),
        to: unix(to),
        limit: take("limit").parse().unwrap(),
    };
    assert!(query.is_empty(), "{query:?}");
    asked
}

fn property<'a>(feature: &'a Value, name: &str) -> &'a str {
    feature["properties"][name].as_str().unwrap()
}

/// What the real node gives for a question: both ends of the time belong to it.
fn answer(features: &[Value], asked: &Asked) -> Value {
    let is_asked = |one: &&Value| {
        let time = unix(property(one, "reportTime"));
        property(one, "wigos_station_identifier") == asked.station
            && (asked.from..=asked.to).contains(&time)
    };
    let found: Vec<_> = features.iter().filter(is_asked).collect();
    let came: Vec<_> = found.iter().take(asked.limit).collect();
    json!({
        "type": "FeatureCollection",
        "features": came,
        "numberMatched": found.len(),
        "numberReturned": came.len()
    })
}

type Shared = Arc<Mutex<Vec<Value>>>;

/// The node with the given features, its answers never have the same bytes.
fn node_with(features: Vec<Value>) -> (Emulator<Asked>, Shared) {
    let features = Arc::new(Mutex::new(features));
    let shared = Arc::clone(&features);
    let mut number = 0;
    let node = Emulator::new(understand, move |asked| {
        number += 1;
        let mut answer = answer(&shared.lock().unwrap(), asked);
        answer["timeStamp"] = json!(number);
        (200, answer.to_string())
    });
    (node, features)
}

fn server(name: &str, node: &Emulator<Asked>) -> Valley<Node> {
    Valley::new(name, Node::new(&node.url, stations(None)).unwrap())
}

fn fixture() -> Vec<Value> {
    let all: Value = serde_json::from_str(FIXTURE).unwrap();
    all["features"].as_array().unwrap().clone()
}

/// One part of a report of Ala-Archa.
fn feature(time: &str, place: usize, name: &str, value: Value, text: Value) -> Value {
    let digits: String = time.chars().filter(char::is_ascii_digit).take(12).collect();
    let report = format!("{ALA_ARCHA}-{digits}");
    json!({
        "id": format!("{report}-{place}"),
        "type": "Feature",
        "geometry": {"type": "Point", "coordinates": [74.48273, 42.56501]},
        "properties": {
            "name": name,
            "phenomenonTime": time,
            "reportTime": time,
            "wigos_station_identifier": ALA_ARCHA,
            "description": text,
            "value": value,
            "units": if text_is_code(&text) { "CODE TABLE" } else { "Celsius" },
            "reportId": report,
            "id": format!("{report}-{place}")
        }
    })
}

fn text_is_code(text: &Value) -> bool {
    text.is_string()
}

fn samples_of<'a>(
    known: &'a KnownSeries,
    field: &str,
) -> Vec<(&'a StationSeries, &'a StationSample)> {
    known
        .iter()
        .filter(|(series, _)| series.field == field)
        .flat_map(|(series, samples)| samples.iter().map(move |one| (series, &one.sample)))
        .collect()
}

fn number(known: &KnownSeries) -> usize {
    known.values().map(Vec::len).sum()
}

/// A file of an archive of the specification. Nothing of it leaves the memory.
fn unzipped(archive: &str, file: &str) -> Vec<u8> {
    let path = format!("{}/../../doc/{archive}", env!("CARGO_MANIFEST_DIR"));
    let bytes = fs::read(path).unwrap();
    let two = |at: usize| usize::from(u16::from_le_bytes(bytes[at..at + 2].try_into().unwrap()));
    let four = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    // The end of the central directory, then its entries.
    let end = bytes
        .windows(4)
        .rposition(|one| one == b"PK\x05\x06")
        .unwrap();
    let mut entry = four(end + 16);
    loop {
        assert_eq!(
            &bytes[entry..entry + 4],
            b"PK\x01\x02",
            "{file} is not there"
        );
        let name = &bytes[entry + 46..entry + 46 + two(entry + 28)];
        if name == file.as_bytes() {
            break;
        }
        entry += 46 + two(entry + 28) + two(entry + 30) + two(entry + 32);
    }
    let start = four(entry + 42);
    let start = start + 30 + two(start + 26) + two(start + 28);
    let packed = &bytes[start..start + four(entry + 20)];
    let mut file = Vec::new();
    match two(entry + 10) {
        0 => file.extend_from_slice(packed),
        _ => {
            DeflateDecoder::new(packed).read_to_end(&mut file).unwrap();
        }
    }
    file
}

fn gunzipped(bytes: &[u8]) -> String {
    let mut text = String::new();
    GzDecoder::new(bytes).read_to_string(&mut text).unwrap();
    text
}

fn archive() -> Vec<Value> {
    let text = gunzipped(&unzipped(AUDIT, "ala-archa.ndjson.gz"));
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

#[test]
fn fixture_keeps_lengths_words_and_heights() {
    let (node, _) = node_with(fixture());
    let mut valley = server("fixture", &node);
    let load = |valley: &mut Valley<Node>| {
        let first = valley.load(unix("2026-10-02T00:00:00Z"), unix("2026-10-02T06:00:00Z"));
        let second = valley.load(unix("2026-12-22T00:00:00Z"), unix("2026-12-22T09:00:00Z"));
        assert!(
            first.is_complete() && second.is_complete(),
            "{first:?} {second:?}"
        );
        (
            first.taken.new + second.taken.new,
            first.taken.known + second.taken.known,
        )
    };
    valley.at(unix("2026-12-23T00:00:00Z"));
    assert_eq!(load(&mut valley), (5, 0));
    let (known, objects) = (valley.known(), valley.objects());
    let one = |field: &str| {
        let found = samples_of(&known, field);
        assert_eq!(found.len(), 1, "{field}");
        found[0]
    };
    let three = instant("2026-10-02T03:00:00Z");

    let (series, pressure) = one("non_coordinate_pressure");
    assert_eq!(
        (series.station.as_str(), series.device.as_str()),
        ("Ala-Archa", "2142 m")
    );
    assert_eq!(read(series, pressure), Some(Reading::Valid(793.6)));
    assert_eq!((pressure.observed_at, pressure.since), (three, None));

    let (series, wind) = one("wind_speed");
    assert_eq!(read(series, wind), Some(Reading::Valid(1.0)));
    assert_eq!(wind.since, Some(instant("2026-10-02T02:50:00Z")));

    let (series, rain) = one(RAIN);
    assert_eq!(
        precipitation(series, rain),
        Some(Reading::Valid(Amount::Millimetres(9.0)))
    );
    assert_eq!(rain.since, Some(instant("2026-10-01T15:00:00Z")));
    assert_eq!(
        rain.message.as_deref(),
        Some("0-417-0-38486-202610020300-18")
    );

    let (series, tendency) = one("characteristic_of_pressure_tendency");
    assert_eq!((tendency.value, tendency.qc), (None, Quality::Ok));
    let words = "INCREASING (STEADILY OR UNSTEADILY)";
    assert_eq!(tendency.text.as_deref(), Some(words));
    assert_eq!(read(series, tendency), None);

    let (series, snow) = one("total_snow_depth");
    assert_eq!(read(series, snow), Some(Reading::Valid(3.92)));

    valley.at(unix("2026-12-23T01:00:00Z"));
    assert_eq!(load(&mut valley), (0, 5));
    assert_eq!((valley.known(), valley.objects()), (known, objects));
}

/// All that the audit has got from the station within 99 days.
#[test]
fn archive_comes_through_whole() {
    let features = archive();
    assert_eq!(features.len(), 10_689);
    let (node, _) = node_with(features.clone());
    let mut valley = server("archive", &node);
    // The node forgets, so nobody could load all of it at once.
    let (first, middle, last) = (
        unix("2026-09-22T00:00:00Z"),
        unix("2026-11-10T00:00:00Z"),
        unix("2026-12-30T00:00:00Z"),
    );
    let early = valley.at(middle).load(first, middle);
    let late = valley.at(last).load(middle, last);
    assert!(early.is_complete() && late.is_complete());
    let known = valley.known();
    assert_eq!(number(&known), 10_689);
    let samples = || known.values().flatten().map(|one| &one.sample);
    let times: BTreeSet<_> = samples().map(|one| one.observed_at).collect();
    assert_eq!(times.len(), 692);

    // Every feature is there as it came, those with the same name too.
    let kept: BTreeMap<_, _> = known
        .iter()
        .flat_map(|(series, samples)| samples.iter().map(move |one| (series, &one.sample)))
        .map(|(series, one)| (one.message.clone().unwrap(), (series, one)))
        .collect();
    assert_eq!(kept.len(), 10_689);
    for feature in &features {
        let of = &feature["properties"];
        let (series, one) = kept[feature["id"].as_str().unwrap()];
        assert_eq!(
            (json!(series.field), json!(series.unit)),
            (of["name"].clone(), of["units"].clone())
        );
        assert_eq!(
            (json!(one.value), json!(one.text)),
            (of["value"].clone(), of["description"].clone())
        );
        let end = one.observed_at;
        let time = one
            .since
            .map_or(end.to_string(), |since| format!("{since}/{end}"));
        assert_eq!(time, property(feature, "phenomenonTime"));
    }
    assert_eq!(samples_of(&known, "cloud_type").len(), 1881);

    // No extreme of 12 hours became one of an hour.
    let hours = |field: &str| -> BTreeMap<Option<i128>, usize> {
        let mut found = BTreeMap::new();
        for (_, one) in samples_of(&known, field) {
            let length = one
                .since
                .map(|since| one.observed_at.nanos_since(since) / 60_000_000_000);
            *found.entry(length).or_default() += 1;
        }
        found
    };
    let highest = "maximum_temperature_at_height_and_over_period_specified";
    let lowest = "minimum_temperature_at_height_and_over_period_specified";
    assert_eq!(hours(highest), [(Some(720), 171)].into());
    assert_eq!(hours(lowest), [(Some(720), 175)].into());
    assert_eq!(hours(RAIN), [(Some(720), 32)].into());
    assert_eq!(hours("wind_speed"), [(Some(10), 692)].into());
    assert_eq!(hours("air_temperature"), [(None, 690)].into());

    let snow: Vec<_> = samples_of(&known, "total_snow_depth")
        .into_iter()
        .map(|(_, one)| (one.observed_at, one.value.unwrap()))
        .collect();
    assert_eq!(
        check_snow_depth(&snow),
        [instant("2026-12-22T06:00:00Z")].into()
    );

    let lines = summary(&stations(None), &known);
    let expected = "692 reports, longest pause 72.0 h, last 2026-12-29T21:00:00Z, \
                    32 sums of precipitation, 0 without their length, 0 impossible values, \
                    1 doubtful depths of snow";
    assert_eq!(lines[0], format!("Ala-Archa {ALA_ARCHA}: {expected}"));
    assert!(lines[1..].iter().all(|line| line.ends_with(": silent")));
}

/// The same reports in SYNOP by their time, one column of them.
fn synop(column: &str) -> BTreeMap<String, String> {
    let folder = "ala-archa-joint-weather-2026/trip/synop.csv.gz";
    let table = gunzipped(&unzipped(JOINT, folder));
    let mut lines = table.lines().map(|line| line.split(','));
    let place = lines.next().unwrap().position(|name| name == column);
    lines
        .map(|mut row| {
            let time = row.clone().next().unwrap().replace(' ', "T");
            let cell = row.nth(place.unwrap()).unwrap();
            (format!("{time}Z"), cell.to_owned())
        })
        .collect()
}

/// The codes, their periods and the silence of the archive against the groups 7wwWW.
#[test]
fn weather_agrees_with_the_original_reports() {
    let (node, _) = node_with(archive());
    let mut valley = server("weather", &node);
    let middle = unix("2026-11-10T00:00:00Z");
    let end = unix("2026-12-30T00:00:00Z");
    valley.at(middle).load(unix("2026-09-22T00:00:00Z"), middle);
    valley.at(end).load(middle, end);
    let cutoff: UtcHour = "2026-12-30T01:00:00Z".parse().unwrap();
    let reports = weather_reports(cutoff, &valley.known()).unwrap();
    assert_eq!(reports.len(), 692);

    let (groups, looked) = (synop("group7"), synop("ix"));
    let (mut coded, mut only_words, mut silent) = (0, 0, BTreeMap::<_, usize>::new());
    for report in &reports {
        let time = report.observed_at.to_string();
        let group = &groups[&time];
        let present = report.present.usable();
        if group.is_empty() {
            assert_eq!(report.past, [Reading::Missing(Gap::Absent); 2]);
            if let Some(present) = present {
                assert_eq!(present.precipitation, Precipitation::None);
                only_words += 1;
            } else {
                assert_eq!(report.present, Reading::Missing(Gap::Absent));
                *silent.entry(looked[&time].as_str()).or_default() += 1;
            }
            continue;
        }
        coded += 1;
        let ww = group[1..3].parse().unwrap();
        assert!(present.unwrap().codes.contains(&ww), "{time} {group}");
        for (past, digit) in report.past.iter().zip(group[3..].chars()) {
            let Some(digit) = digit.to_digit(10) else {
                assert_eq!(*past, Reading::Missing(Gap::Absent), "{time}");
                continue;
            };
            let past = past.usable().unwrap();
            assert_eq!(u32::from(past.code), digit, "{time}");
            // The node tells one hour at the main times, where it was six.
            let since = |hours: i64| report.observed_at.shifted(-hours * HOUR).unwrap();
            assert_eq!((past.told_since, past.since), (Some(since(1)), since(6)));
            assert_eq!(past.reason, PeriodReason::HourOfReport);
        }
    }
    assert_eq!((coded, only_words), (69, 12));
    marks_agree_with_the_archive(&reports);
    // Nothing to report and nobody has looked are the same in WIS2.
    assert_eq!(silent, [("2", 479), ("3", 132)].into());
    let sums = reports.iter().map(|one| one.amounts.len()).sum::<usize>();
    assert_eq!(sums, 32);
}

/// The archive knows the group iX, the node does not give it: every no is lost here, but
/// none of them turns into a yes.
fn marks_agree_with_the_archive(reports: &[WeatherReport]) {
    let (whole, short) = (synop("mark"), synop("now_recent"));
    let days = Interval::new(
        second(unix("2026-09-22T00:00:00Z")),
        second(unix("2026-12-30T00:00:00Z")),
    );
    let marks = block_marks(days.unwrap(), reports).unwrap();
    assert_eq!(marks.len(), 4 * 99);
    let mut counts = BTreeMap::<_, usize>::new();
    for one in &marks {
        let end = one.block.end();
        let middle = end.checked_add(-3 * HOUR).unwrap();
        let cell = |table: &BTreeMap<String, String>, time: UtcSecond| {
            let cell = table.get(&time.to_string()).map_or("", String::as_str);
            (!cell.is_empty()).then(|| cell == "1.0")
        };
        let expected = at_least(1, &[cell(&short, middle), cell(&whole, end)]);
        *counts.entry((expected, one.outcome())).or_default() += 1;
    }
    let expected = [
        ((None, None), 83),
        ((Some(false), None), 268),
        // The node has none of the three reports with these marks, all of 5 December.
        ((Some(true), None), 2),
        ((Some(true), Some(true)), 43),
    ];
    assert_eq!(counts, expected.into());
}

#[test]
fn corrected_weather_keeps_the_earlier_cutoff() {
    let time = "2026-12-29T03:00:00Z";
    let snow = json!("CONTINUOUS FALL OF SNOWFLAKES");
    let (node, features) = node_with(vec![feature(time, 0, "present_weather", Value::Null, snow)]);
    let mut valley = server("weather-correction", &node);
    let window = (unix("2026-12-29T00:00:00Z"), unix("2026-12-29T06:00:00Z"));
    let read = |valley: &Valley<Node>, cutoff: &str| {
        let cutoff = cutoff.parse::<UtcHour>().unwrap();
        let stations = valley.stations();
        stations.close(cutoff).unwrap();
        let all = (second(window.0).into(), second(window.1).into());
        let known = stations.known_at(cutoff, &WIS2.parse().unwrap(), all);
        let [report] = weather_reports(cutoff, &known.unwrap())
            .unwrap()
            .try_into()
            .unwrap();
        let when = report.present.usable().map(|one| one.precipitation);
        (when, report.revision)
    };
    valley
        .at(unix("2026-12-29T06:30:00Z"))
        .load(window.0, window.1);
    let (seven, eight) = ("2026-12-29T07:00:00Z", "2026-12-29T08:00:00Z");
    assert_eq!(read(&valley, seven), (Some(Precipitation::Now), 1));
    features.lock().unwrap()[0]["properties"]["description"] = json!("PRECIPITATION");
    valley
        .at(unix("2026-12-29T07:30:00Z"))
        .load(window.0, window.1);
    // The words that nobody knows do not give the old ones back.
    assert_eq!(read(&valley, eight), (None, 2));
    assert_eq!(read(&valley, seven), (Some(Precipitation::Now), 1));
}

/// The same reports in SYNOP: the amounts agree with the groups 6RRRt, the words with
/// the codes of the present weather.
#[test]
fn precipitation_agrees_with_the_original_reports() {
    let (groups, codes) = (synop("group6"), synop("ww"));

    let source = WIS2.parse().unwrap();
    let features = archive();
    let asked = Asked {
        station: ALA_ARCHA.to_owned(),
        from: unix("2026-09-22T00:00:00Z"),
        to: unix("2026-12-30T00:00:00Z"),
        limit: usize::MAX,
    };
    let question = Question {
        channel: ALA_ARCHA.to_owned(),
        fields: BTreeSet::new(),
        window: (second(asked.from), second(asked.to)),
    };
    let answer = answer(&features, &asked).to_string();
    let samples = features::read(&source, answer.as_bytes(), &question).unwrap();
    let of_field = |field: &'static str| {
        let series = samples
            .iter()
            .filter(move |(series, _)| series.field == field);
        series.flat_map(|(series, all)| all.iter().map(move |one| (series, one)))
    };

    let mut amounts = BTreeMap::new();
    for (series, one) in of_field(RAIN) {
        assert_eq!(
            one.observed_at.nanos_since(one.since.unwrap()),
            12 * 3_600_000_000_000
        );
        let read = precipitation(series, one).unwrap();
        amounts.insert(one.observed_at.to_string(), *read.usable().unwrap());
    }
    let mut unknown = 0;
    let times: BTreeSet<_> = samples
        .values()
        .flatten()
        .map(|one| one.observed_at)
        .collect();
    for time in times {
        let sent = groups[&time.to_string()].as_str();
        let amount = amounts.remove(&time.to_string());
        if sent.is_empty() || sent == "6////" {
            // Nobody has measured, that is not a dry time.
            unknown += 1;
            assert_eq!(amount, None, "{time}");
            continue;
        }
        // The last digit are 12 hours.
        assert!(sent.starts_with('6') && sent.ends_with('2'), "{sent}");
        let expected = match sent[1..4].parse::<u32>().unwrap() {
            0 => Amount::ZeroOrTrace,
            whole @ 1..=989 => Amount::Millimetres(f64::from(whole)),
            tenths => Amount::Millimetres(f64::from(tenths - 990) * 0.1),
        };
        assert_eq!(amount, Some(expected), "{time}");
    }
    assert!(amounts.is_empty());
    assert_eq!(unknown, 692 - 32);

    let mut words = BTreeMap::<_, BTreeSet<_>>::new();
    for (_, one) in of_field("present_weather") {
        let code = codes[&one.observed_at.to_string()].as_str();
        if !code.is_empty() {
            words
                .entry(code)
                .or_default()
                .insert(one.text.as_deref().unwrap());
        }
    }
    let words: Vec<_> = words
        .into_iter()
        .map(|(code, words)| (code, words.into_iter().collect::<Vec<_>>()))
        .collect();
    assert_eq!(
        words,
        [
            ("02", vec!["STATE OF SKY ON THE WHOLE UNCHANGED"]),
            ("22", vec!["SNOW"]),
            ("25", vec!["SHOWER(S) OF RAIN"]),
            ("26", vec!["SHOWER(S) OF SNOW, OR OF RAIN AND SNOW"]),
            ("71", vec!["CONTINUOUS FALL OF SNOWFLAKES"]),
            ("77", vec!["SNOW GRAINS (WITH OR WITHOUT FOG)"]),
            ("80", vec!["RAIN SHOWER(S), SLIGHT"]),
            ("85", vec!["SNOW SHOWER(S), SLIGHT"]),
        ]
    );
}

/// The first version stays what an earlier forecast has seen.
#[test]
fn correction_after_a_cutoff_is_a_revision() {
    let (node, features) = node_with(fixture());
    let mut valley = server("correction", &node);
    let window = (unix("2026-10-02T00:00:00Z"), unix("2026-10-02T06:00:00Z"));
    let hour = |text: &str| text.parse::<UtcHour>().unwrap();
    let rain_at = |valley: &Valley<Node>, cutoff: &str| {
        let stations = valley.stations();
        stations.close(hour(cutoff)).unwrap();
        let all = (second(window.0).into(), second(window.1).into());
        let known = stations
            .known_at(hour(cutoff), &WIS2.parse().unwrap(), all)
            .unwrap();
        let rain = samples_of(&known, RAIN);
        rain.iter()
            .map(|(_, one)| (one.since, one.value))
            .collect::<Vec<_>>()
    };
    valley
        .at(unix("2026-10-02T06:30:00Z"))
        .load(window.0, window.1);
    let (long, short) = (
        Some(instant("2026-10-01T15:00:00Z")),
        Some(instant("2026-10-01T21:00:00Z")),
    );
    let first = [(long, Some(9.0))];
    assert_eq!(rain_at(&valley, "2026-10-02T07:00:00Z"), first);

    // Another amount, later another length of it, and the parts get other numbers.
    let id = format!("{ALA_ARCHA}-202610020300-17");
    features.lock().unwrap()[3]["id"] = json!(id);
    features.lock().unwrap()[3]["properties"]["value"] = json!(8.0);
    let report = valley
        .at(unix("2026-10-02T07:30:00Z"))
        .load(window.0, window.1);
    assert_eq!(
        (
            report.taken.revised,
            report.taken.withdrawn,
            report.taken.known
        ),
        (1, 0, 3)
    );
    let time = json!("2026-10-01T21:00:00Z/2026-10-02T03:00:00Z");
    features.lock().unwrap()[3]["properties"]["phenomenonTime"] = time;
    let report = valley
        .at(unix("2026-10-02T08:30:00Z"))
        .load(window.0, window.1);
    assert_eq!(
        (report.taken.new, report.taken.withdrawn, report.taken.known),
        (1, 1, 3)
    );

    assert_eq!(rain_at(&valley, "2026-10-02T07:00:00Z"), first);
    assert_eq!(
        rain_at(&valley, "2026-10-02T08:00:00Z"),
        [(long, Some(8.0))]
    );
    let last = [(long, None), (short, Some(8.0))];
    assert_eq!(rain_at(&valley, "2026-10-02T09:00:00Z"), last);
}

fn sample(since: Option<&str>, value: Option<f64>) -> StationSample {
    StationSample {
        observed_at: instant("2026-12-30T15:00:00Z"),
        since: since.map(instant),
        is_rounded: false,
        value,
        text: None,
        message: None,
        qc: if value.is_some() {
            Quality::Ok
        } else {
            Quality::Missing
        },
    }
}

#[test]
fn trace_zero_and_silence_are_different() {
    let series = |field: &str, unit: &str| StationSeries {
        source: WIS2.parse().unwrap(),
        station: "Ala-Archa".to_owned(),
        channel: ALA_ARCHA.to_owned(),
        host: String::new(),
        device: String::new(),
        field: field.to_owned(),
        unit: unit.to_owned(),
    };
    let rain = series(RAIN, "kg m-2");
    let long = Some("2026-12-30T03:00:00Z");
    let invalid = Reading::Missing(Gap::Invalid);
    for (since, value, expected) in [
        (long, Some(-0.1), Reading::Valid(Amount::Trace)),
        (long, Some(0.0), Reading::Valid(Amount::ZeroOrTrace)),
        (long, Some(0.4), Reading::Valid(Amount::Millimetres(0.4))),
        (long, None, Reading::Missing(Gap::Absent)),
        (long, Some(-0.2), invalid),
        (long, Some(1e9), invalid),
        // An automatic station does not tell over what time.
        (None, Some(0.0), invalid),
        (None, Some(1.7), invalid),
    ] {
        assert_eq!(
            precipitation(&rain, &sample(since, value)),
            Some(expected),
            "{value:?}"
        );
    }
    let inches = series(RAIN, "in");
    assert_eq!(
        precipitation(&inches, &sample(long, Some(1.0))),
        Some(invalid)
    );
    assert_eq!(read(&rain, &sample(long, Some(1.0))), None);

    let highest = series(
        "maximum_temperature_at_height_and_over_period_specified",
        "Celsius",
    );
    let air = series("air_temperature", "Celsius");
    assert_eq!(precipitation(&air, &sample(None, Some(1.0))), None);
    for (series, since, value, expected) in [
        (&highest, long, Some(5.0), Reading::Valid(5.0)),
        (&highest, None, Some(5.0), Reading::Missing(Gap::Invalid)),
        (&air, None, Some(0.0), Reading::Valid(0.0)),
        (&air, long, Some(5.0), Reading::Missing(Gap::Invalid)),
        (&air, None, Some(55.1), Reading::Missing(Gap::Invalid)),
        (&air, None, None, Reading::Missing(Gap::Absent)),
        (
            &series("air_temperature", "K"),
            None,
            Some(5.0),
            Reading::Missing(Gap::Invalid),
        ),
    ] {
        assert_eq!(read(series, &sample(since, value)), Some(expected));
    }
}

#[test]
fn deep_snow_is_doubted_only_beside_other_reports() {
    let at = |hour: i64| UtcInstant::from(second(DAY + hour * HOUR));
    let found = |samples: &[(i64, f64)]| {
        let samples: Vec<_> = samples
            .iter()
            .map(|(hour, depth)| (at(*hour), *depth))
            .collect();
        check_snow_depth(&samples).len()
    };
    assert_eq!(found(&[(0, 3.92)]), 0);
    assert_eq!(found(&[(0, 0.3), (24, 3.92)]), 2);
    assert_eq!(found(&[(0, 0.3), (25, 3.92)]), 0);
    // A new level is not a mistake.
    assert_eq!(found(&[(0, 0.3), (24, 0.3), (48, 1.5), (72, 1.5)]), 0);
}

/// Every one of them has correct parts, which must not pass for the whole.
#[test]
fn damaged_answers_are_refused() {
    let question = Question {
        channel: ALA_ARCHA.to_owned(),
        fields: BTreeSet::new(),
        window: (
            second(unix("2026-10-02T00:00:00Z")),
            second(unix("2026-12-23T00:00:00Z")),
        ),
    };
    let source = WIS2.parse().unwrap();
    let parsed = |answer: &Value| {
        features::read(&source, answer.to_string().as_bytes(), &question)
            .map(|samples| samples.values().map(Vec::len).sum::<usize>())
            .map_err(|error| error.to_string())
    };
    let whole: Value = serde_json::from_str(FIXTURE).unwrap();
    assert_eq!(parsed(&whole), Ok(5));
    let of = "/features/3/properties";
    for (place, value, reason) in [
        ("/numberMatched".to_owned(), json!(6), "5 of 6 features"),
        ("/numberMatched".to_owned(), json!(4), "the database has 4"),
        ("/numberReturned".to_owned(), json!(4), "5 rows"),
        (
            format!("{of}/wigos_station_identifier"),
            json!("0-417-0-38355"),
            "a station was not",
        ),
        (
            format!("{of}/reportTime"),
            json!("2026-10-01T23:59:59Z"),
            "a report was not",
        ),
        (
            format!("{of}/reportTime"),
            json!("2026-12-23T00:00:01Z"),
            "a report was not",
        ),
        (
            format!("{of}/reportTime"),
            json!("2026-10-02T06:00:00Z"),
            "does not end",
        ),
        (
            format!("{of}/reportTime"),
            json!("2026-10-02 03:00"),
            "2026-10-02 03:00",
        ),
        (
            format!("{of}/phenomenonTime"),
            json!("2026-10-02T03:00:00Z/2026-10-02T03:00:00Z"),
            "does not end",
        ),
        (
            format!("{of}/phenomenonTime"),
            json!("2026-10-02T02:00:00Z"),
            "does not end",
        ),
        (format!("{of}/reportId"), json!("other"), "not a part"),
        (
            "/features/3/id".to_owned(),
            json!("0-417-0-38486-202610020300-x"),
            "not a part",
        ),
        (
            "/features/3/id".to_owned(),
            json!("0-417-0-38486-202610020300-16"),
            "comes twice",
        ),
        (format!("{of}/value"), json!("9"), "not an answer"),
        (format!("{of}/name"), json!("a\nb"), "not a text"),
        (format!("{of}/units"), json!(""), "not a text"),
        (
            format!("{of}/description"),
            json!("x".repeat(2001)),
            "too long",
        ),
    ] {
        let mut answer = whole.clone();
        *answer.pointer_mut(&place).unwrap() = value;
        let error = parsed(&answer).unwrap_err();
        assert!(error.contains(reason), "{place}: {error}");
    }
    // Another format, not a gap.
    for name in ["value", "description"] {
        let mut answer = whole.clone();
        answer["features"][3]["properties"]
            .as_object_mut()
            .unwrap()
            .remove(name);
        assert!(parsed(&answer).unwrap_err().contains("missing field"));
    }
    assert!(parsed(&json!({"code": "NoApplicableCode"})).is_err());

    // A part without a number and words is a gap.
    let mut gap = whole.clone();
    gap["features"][3]["properties"]["value"] = Value::Null;
    let samples = features::read(&source, gap.to_string().as_bytes(), &question).unwrap();
    let rain = samples
        .iter()
        .find(|(series, _)| series.field == RAIN)
        .unwrap();
    assert_eq!((rain.1[0].value, rain.1[0].qc), (None, Quality::Missing));
}

/// Reports of Ala-Archa every three hours.
fn regular(from: i64, to: i64) -> Vec<Value> {
    let times = (from..to).filter(|time| time % (3 * HOUR) == 0);
    times
        .flat_map(|time| {
            let time = second(time).to_string();
            [
                feature(&time, 0, "air_temperature", json!(1.0), Value::Null),
                feature(&time, 1, "present_weather", Value::Null, json!("SNOW")),
            ]
        })
        .collect()
}

/// 2026-12-29T00:00:00Z.
const START: i64 = 1_798_502_400;

#[test]
fn polls_overlap_and_look_back_once_a_day() {
    let (node, features) = node_with(regular(START - 10 * DAY, START));
    let mut valley = server("polls", &node);
    let windows = |node: &Emulator<Asked>| -> Vec<_> {
        let asked = node.asked();
        assert!(asked.iter().all(|one| one.limit == 5000));
        let of_one = asked.into_iter().filter(|one| one.station == ALA_ARCHA);
        of_one
            .map(|one| ((one.from - START) / 60, (one.to - START) / 60))
            .collect()
    };
    assert!(valley.at(START).poll().is_complete());
    assert_eq!(windows(&node), [(-72 * 60, 0)]);
    assert!(valley.at(START + 600).poll().is_complete());
    assert_eq!(windows(&node), [(10 - 7 * 60, 10)]);

    // The report of 03:00 comes five hours late, after a poll that would have had it.
    valley.at(START + 4 * HOUR).poll();
    features
        .lock()
        .unwrap()
        .extend(regular(START, START + 4 * HOUR));
    windows(&node);
    // The first pause leaves no hole, the second one does: what was too young at the last
    // poll is asked for again.
    assert!(valley.at(START + 20 * HOUR).poll().is_complete());
    // An answer without any report is asked for twice.
    let last_hours = (13 * 60, 20 * 60);
    assert_eq!(windows(&node), [last_hours, last_hours, (-2 * 60, 13 * 60)]);
    let last = |valley: &Valley<Node>| {
        let known = valley.known();
        let samples = samples_of(&known, "air_temperature");
        samples.iter().map(|(_, one)| one.observed_at).max()
    };
    assert_eq!(last(&valley), Some(second(START + 3 * HOUR).into()));
    valley.at(START + 24 * HOUR).poll();
    assert_eq!(windows(&node), [((24 - 72) * 60, 24 * 60)]);

    // Every station is asked, the silent ones as well.
    valley.at(START + 24 * HOUR + 600).poll();
    let stations: BTreeSet<_> = node.asked().into_iter().map(|one| one.station).collect();
    let all: BTreeSet<_> = STATIONS.iter().map(|one| one.wigos.to_owned()).collect();
    assert_eq!(stations, all);
}

/// Otherwise a part of the past would be lost for a day.
#[test]
fn failed_look_back_is_repeated() {
    let is_broken = Arc::new(Mutex::new(true));
    let shared = Arc::clone(&is_broken);
    let node = Emulator::new(understand, move |asked| {
        if asked.station == ALA_ARCHA && *shared.lock().unwrap() {
            return (200, "{}".to_owned());
        }
        (200, answer(&[], asked).to_string())
    });
    let mut valley = server("back", &node);
    let lengths = |node: &Emulator<Asked>| -> BTreeMap<_, _> {
        let asked = node.asked().into_iter();
        asked
            .map(|one| (one.station, (one.to - one.from) / HOUR))
            .collect()
    };
    assert_eq!(valley.at(START).poll().failures.len(), 1);
    assert!(lengths(&node).values().all(|hours| *hours == 72));
    *is_broken.lock().unwrap() = false;
    assert!(valley.at(START + 600).poll().is_complete());
    let lengths = lengths(&node);
    assert_eq!(lengths[ALA_ARCHA], 72);
    assert_eq!(lengths.values().filter(|hours| **hours == 7).count(), 3);
}

/// What the node has forgotten was measured nevertheless.
#[test]
fn forgotten_time_is_never_asked_for() {
    let (node, features) = node_with(regular(START - 5 * DAY, START));
    let mut valley = server("forgotten", &node);
    let first = valley.at(START).load(START - 5 * DAY, START);
    assert_eq!(first.taken.new, 80);
    node.asked();
    features.lock().unwrap().clear();
    let later = START + 100 * DAY;
    let report = valley.at(later).load(START - 5 * DAY, START);
    assert!(matches!(report.stopped, Some(PollError::Forgotten)));
    assert!(node.asked().is_empty());
    // Not even when all the holes have had their turn.
    while !valley.poll().is_complete() {}
    assert!(node.asked().iter().all(|one| one.from >= later - 95 * DAY));
    let known = valley.known();
    assert!(
        known
            .values()
            .flatten()
            .all(|one| one.sample.qc == Quality::Ok)
    );
    assert_eq!(number(&known), 80);
}

/// The node tells how many features it has, even when it does not give all of them.
#[test]
fn too_many_features_divide_the_window() {
    let features = regular(START - 2 * DAY, START);
    let node = Emulator::new(understand, move |asked| {
        let asked = Asked {
            limit: 10,
            ..asked.clone()
        };
        (200, answer(&features, &asked).to_string())
    });
    let mut valley = server("divide", &node);
    let report = valley.at(START).load(START - 2 * DAY, START);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.taken.new, 32);
    assert_eq!(number(&valley.known()), 32);
}

/// All sums and temperatures of the archive as the truth at the station itself.
#[test]
fn truth_of_the_archive_is_counted_once() {
    let (node, _) = node_with(archive());
    let mut valley = server("truth", &node);
    let (middle, end) = (unix("2026-11-10T00:00:00Z"), unix("2026-12-30T00:00:00Z"));
    let start = unix("2026-09-22T00:00:00Z");
    valley.at(middle).load(start, middle);
    valley.at(end).load(middle, end);
    let known = valley.known();
    let cutoff: UtcHour = "2026-12-30T01:00:00Z".parse().unwrap();
    let hut = LonLat {
        lon: 74.528937,
        lat: 42.53494,
    };
    let points = control_points(ControlPoint::hut(hut, 3370.0));
    let id = format!("{WIS2}/{ALA_ARCHA}");

    let window = (second(start).into(), second(end).into());
    let sums = waters(window, cutoff, &points, &known).unwrap();
    let water = availability(&sums).remove(&id).unwrap();
    let refused: usize = water.refused.values().sum();
    assert_eq!(water.usable + refused, 32);
    assert!(water.refused.keys().all(|one| *one == Refusal::Trace));
    assert_eq!(
        water.covered_ns,
        water.usable as i128 * 12 * 3_600_000_000_000
    );

    // A day with one report of eight missing, no other hours have any.
    let mut truths = Vec::new();
    for hour in 0..24 {
        let hour = UtcHour::floor(second(end - DAY + hour * HOUR));
        truths.extend(temperatures(hour, cutoff, &points, &[], &known).unwrap());
    }
    let counted = availability(&truths).remove(&id).unwrap();
    assert_eq!(counted.usable, 7);
    assert_eq!(counted.refused, [(Refusal::NoSample, 17)].into());
}

/// The series of the journal are told apart by these names as well.
#[test]
fn chosen_stations_are_asked_instead_of_the_usual_ones() {
    const OTHER: &str = "0-20000-0-36974";
    assert_eq!(
        stations(None)
            .iter()
            .map(|one| name_of(one))
            .collect::<Vec<_>>(),
        ["Ala-Archa", "Baytik", "Bishkek", "Teo-Ashuu"]
    );
    let chosen = [OTHER.to_owned(), ALA_ARCHA.to_owned()];
    let mut features = fixture();
    let theirs = features.clone().into_iter().map(|one| {
        let text = one.to_string().replace("38486", "36974");
        let text = text.replace("0-417-0-36974", OTHER);
        serde_json::from_str::<Value>(&text).unwrap()
    });
    features.extend(theirs.collect::<Vec<_>>());
    let (node, _) = node_with(features);
    let network = Node::new(&node.url, stations(Some(&chosen))).unwrap();
    let mut valley = Valley::new("chosen", network);
    let (from, to) = (unix("2026-10-02T00:00:00Z"), unix("2026-10-03T00:00:00Z"));
    assert!(
        valley
            .at(unix("2026-10-04T00:00:00Z"))
            .load(from, to)
            .is_complete()
    );
    let asked: BTreeSet<_> = node.asked().into_iter().map(|one| one.station).collect();
    assert_eq!(asked, chosen.clone().into());
    let known = valley.known();
    let names: BTreeSet<_> = (known.keys())
        .map(|one| (one.station.as_str(), one.channel.as_str()))
        .collect();
    assert_eq!(names, [("Ala-Archa", ALA_ARCHA), (OTHER, OTHER)].into());
    let lines = summary(&chosen, &known);
    assert_eq!(lines.len(), 2);
    assert!(
        lines[0].starts_with(&format!("{OTHER} {OTHER}: ")),
        "{lines:?}"
    );
    assert!(
        lines[1].starts_with(&format!("Ala-Archa {ALA_ARCHA}: ")),
        "{lines:?}"
    );
}
