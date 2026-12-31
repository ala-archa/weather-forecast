//! Asks the real process of the map for the forecast of one cell.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::ops::Range;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use common::map::{Map, schema};
use common::{fixtures, marked, renumbered};

/// Fields and divisors in the order of the format, written down once more.
const FIELDS: [(&str, f64); 18] = [
    ("t2", 10.0),
    ("u10", 10.0),
    ("v10", 10.0),
    ("gust", 10.0),
    ("rh2", 1.0),
    ("ps", 10.0),
    ("precip", 100.0),
    ("phase", 1.0),
    ("snowline", 1.0),
    ("freezing", 1.0),
    ("cloud", 1.0),
    ("p_wet", 1.0),
    ("p_gust", 1.0),
    ("chill", 10.0),
    ("t_p10", 10.0),
    ("t_p90", 10.0),
    ("snow_state", 1.0),
    ("flags", 1.0),
];

fn path(seq: u64, (row, col): (usize, usize), first: u32, count: u32) -> String {
    format!("/map/v1/releases/{seq}/point?col={col}&row={row}&first={first}&count={count}")
}

/// The station, a part of the release is enough where values do not matter.
fn hours(seq: u64, hours: Range<u32>) -> String {
    path(seq, (17, 25), hours.start, hours.end - hours.start)
}

fn point(map: &Map, path: &str) -> Value {
    let answer = map.request("GET", path);
    assert_eq!(answer.code, 200, "{path}: {}", answer.body);
    assert_eq!(answer.headers["cache-control"], "no-store");
    assert_eq!(answer.headers["content-type"], "application/json");
    let point = serde_json::from_str(&answer.body).unwrap();
    follows_contract(&point);
    point
}

fn follows_contract(point: &Value) {
    let names = |value: &Value| -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    let schema = schema("Point");
    assert_eq!(names(point), names(&schema["properties"]));
    let series = point["series"].as_array().unwrap();
    assert!((1..=72).contains(&series.len()));
    for hour in series {
        let hour_schema = &schema["properties"]["series"]["items"]["properties"];
        assert_eq!(names(hour), names(hour_schema));
        for (name, value) in hour.as_object().unwrap() {
            let fits = match name.as_str() {
                "start" => value.as_str().unwrap().ends_with('Z'),
                _ => value.is_number() || value.is_null(),
            };
            assert!(fits, "{name}: {value}");
        }
    }
}

fn installed(test: &str) -> Map {
    let map = Map::start(test);
    install(&map, 1);
    map
}

fn install(map: &Map, seq: u64) {
    let release = map.edge.dir.join(format!("release-{seq}"));
    renumbered(&release, seq);
    assert!(map.edge.import(&release).status.success());
}

/// Reads a number straight from the file, with the address from the specification.
fn number(raw: &[u8], field: usize, (row, col): (usize, usize)) -> Option<f64> {
    let at = 2 * (field * 27_889 + row * 167 + col);
    let stored = i16::from_le_bytes([raw[at], raw[at + 1]]);
    (stored != -32_768).then_some(f64::from(stored))
}

#[test]
fn series_equals_the_decoded_files() {
    let map = installed("point-values");
    let raw = |name: &str| {
        let bytes = fs::read(fixtures().join(format!("complete/{name}.zst"))).unwrap();
        zstd::decode_all(&bytes[..]).unwrap()
    };
    let (terrain, frames) = (
        raw("static"),
        (0..72).map(|hour| raw(&format!("h{hour:03}"))),
    );
    let frames: Vec<_> = frames.collect();
    let mut directions = 0;
    for cell in [(17, 25), (0, 0), (0, 166), (166, 0), (166, 166)] {
        let point = point(&map, &path(1, cell, 0, 72));
        assert_eq!(point["seq"], 1);
        assert_eq!(
            (&point["row"], &point["col"]),
            (&cell.0.into(), &cell.1.into())
        );
        assert_eq!(point["z_m"].as_f64(), number(&terrain, 0, cell));
        assert_eq!(point["ice_percent"].as_f64(), number(&terrain, 1, cell));
        let series = point["series"].as_array().unwrap();
        assert_eq!(series.len(), 72);
        for (offset, (hour, frame)) in series.iter().zip(&frames).enumerate() {
            let start = format!("2026-01-{:02}T{:02}:00:00Z", offset / 24 + 1, offset % 24);
            assert_eq!(hour["start"], start);
            for (field, (name, divisor)) in FIELDS.iter().enumerate() {
                let expected = number(frame, field, cell).map(|stored| stored / divisor);
                assert_eq!(hour[name].as_f64(), expected, "{name} at {offset}");
            }
            let part = |field| number(frame, field, cell).unwrap() / 10.0;
            let (u, v) = (part(1), part(2));
            let speed = hour["wind_speed"].as_f64().unwrap();
            assert!((speed - (u * u + v * v).sqrt()).abs() <= 0.005 + 1e-9);
            let calm = u * u + v * v < 0.25 - 1e-9;
            assert_eq!(hour["wind_from_deg"].is_null(), calm);
            if let Some(from) = hour["wind_from_deg"].as_f64() {
                // The wind that comes from there blows with the same components.
                let (sin, cos) = from.to_radians().sin_cos();
                assert!((u + speed * sin).abs() < 0.02 * speed + 0.01);
                assert!((v + speed * cos).abs() < 0.02 * speed + 0.01);
                directions += 1;
            }
        }
    }
    assert!(directions > 0);
}

#[test]
fn only_hours_of_the_window_are_given() {
    let mut map = installed("point-window");
    let outside = (422, "outside_window".to_owned());
    let refused = |map: &Map, range| assert_eq!(map.refusal("GET", &hours(1, range)), outside);
    assert_eq!(
        point(&map, &hours(1, 71..72))["series"][0]["start"],
        "2026-01-03T23:00:00Z"
    );
    refused(&map, 1..73);
    refused(&map, 72..73);

    // The hour asked for has passed since the status was read.
    assert!(map.request("GET", &hours(1, 0..1)).code == 200);
    map.advance(3600);
    refused(&map, 0..1);
    map.advance(12 * 3600);
    refused(&map, 12..13);
    assert_eq!(
        point(&map, &hours(1, 13..14))["series"][0]["start"],
        "2026-01-01T13:00:00Z"
    );
    assert_eq!(
        point(&map, &hours(1, 83..84))["series"][0]["start"],
        "2026-01-04T11:00:00Z"
    );
    refused(&map, 13..85);

    map.set_clock_back(1800);
    let unknown = (503, "clock_unknown".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 13..14)), unknown);
    map.restart();
    assert_eq!(map.request("GET", &hours(1, 13..14)).code, 200);
    map.advance(72 * 3600);
    refused(&map, 83..84);
}

#[test]
fn earlier_release_is_given_until_it_is_removed() {
    let map = Map::start("point-releases");
    let refusal = |code, error: &str| (code, error.to_owned());
    let unknown = refusal(404, "release_unknown");
    assert_eq!(map.refusal("GET", &hours(1, 0..1)), unknown);
    install(&map, 1);
    install(&map, 2);
    for seq in [1, 2] {
        assert_eq!(point(&map, &hours(seq, 0..2))["seq"], seq);
    }
    assert_eq!(map.refusal("GET", &hours(3, 0..1)), unknown);
    install(&map, 3);
    let gone = refusal(410, "release_gone");
    assert_eq!(map.refusal("GET", &hours(1, 0..1)), gone);
    assert_eq!(point(&map, &hours(2, 0..1))["seq"], 2);
}

#[test]
fn damaged_hour_is_never_left_out() {
    let mut map = installed("point-damaged");
    let file = map.edge.root().join("releases/1/h005.zst");
    let mut bytes = fs::read(&file).unwrap();
    bytes[100] ^= 1;
    fs::write(&file, bytes).unwrap();
    let damaged = (503, "release_damaged".to_owned());
    for _ in 0..2 {
        assert_eq!(map.refusal("GET", &hours(1, 0..72)), damaged);
        assert_eq!(map.refusal("GET", &hours(1, 5..6)), damaged);
        // Requests that work must not bring the message back.
        assert_eq!(map.request("GET", "/map/v1/status").code, 200);
        point(&map, &hours(1, 0..5));
        point(&map, &hours(1, 6..8));
    }
    wait_for(&map, "release 1 is answered from its files only");
    assert_eq!(map.log().matches("h005").count(), 1, "{}", map.log());

    map.edit("lab", "demo-compact-v1", "other-stream-v1");
    map.restart();
    let foreign = (503, "release_foreign".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 0..1)), foreign);
}

#[test]
fn malformed_requests_are_refused() {
    let map = installed("point-requests");
    let good = "col=25&row=17&first=0&count=1";
    let expected = (400, "bad_request".to_owned());
    for query in [
        "",
        "col=25&row=17&first=0",
        "col=25&row=17&first=0&count=1&count=1",
        "col=25&row=17&first=0&count=1&z=1",
        "col=-1&row=17&first=0&count=1",
        "col=1.5&row=17&first=0&count=1",
        "col=&row=17&first=0&count=1",
        "col=167&row=17&first=0&count=1",
        "col=25&row=167&first=0&count=1",
        "col=25&row=17&first=84&count=1",
        "col=25&row=17&first=0&count=0",
        "col=25&row=17&first=0&count=73",
        "col=25&row=17&first=0&count=99999999999999999999",
    ] {
        let path = format!("/map/v1/releases/1/point?{query}");
        assert_eq!(map.refusal("GET", &path), expected, "{query}");
    }
    for seq in ["0", "-1", "x", "1.0", "9007199254740992"] {
        let path = format!("/map/v1/releases/{seq}/point?{good}");
        assert_eq!(map.refusal("GET", &path), expected, "{seq}");
    }
    let path = format!("/map/v1/releases/1/point?{good}");
    assert_eq!(map.refusal("POST", &path).0, 405);
    let head = map.request("HEAD", &path);
    assert_eq!((head.code, head.body.as_str()), (200, ""));
}

#[test]
fn series_stays_whole_while_releases_change() {
    let map = installed("point-import");
    let release = map.edge.dir.join("release-2");
    renumbered(&release, 2);
    let mut import = map.edge.command(&release).spawn().unwrap();
    while import.try_wait().unwrap().is_none() {
        let point = point(&map, &hours(1, 0..24));
        assert_eq!(
            (&point["seq"], point["series"].as_array().unwrap().len()),
            (&1.into(), 24)
        );
    }
    assert!(import.wait().unwrap().success());
    assert_eq!(point(&map, &hours(2, 0..24))["seq"], 2);
}

/// Waits until the release is rearranged in memory, or found impossible to be.
fn wait_for(map: &Map, message: &str) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while !map.log().contains(message) {
        assert!(Instant::now() < deadline, "{message}: {}", map.log());
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn fast_answers_are_the_same() {
    let map = installed("point-fast");
    let paths: Vec<_> = [
        (17, 25),
        (0, 0),
        (0, 166),
        (41, 3),
        (42, 3),
        (166, 0),
        (166, 166),
    ]
    .into_iter()
    .flat_map(|cell| [path(1, cell, 0, 72), path(1, cell, 7, 2)])
    .collect();
    let all = |map: &Map| -> Vec<_> {
        paths
            .iter()
            .map(|path| map.request("GET", path).body)
            .collect()
    };
    // Another process that has no room to keep anything.
    let mut small = Map::start("point-slow");
    install(&small, 1);
    small.edit("edge", "cache_mib: 32", "cache_mib: 1");
    small.restart();
    let slow = all(&small);
    wait_for(&small, "release 1 is answered from its files only");
    assert!(slow.iter().all(|body| body.starts_with("{\"seq\":1,")));
    assert_eq!(all(&small), slow);

    point(&map, &paths[0]);
    wait_for(&map, "release 1 is ready for fast answers");
    assert_eq!(all(&map), slow);

    // The rules stay the same: hours of the window only, and until the removal.
    map.advance(3600);
    let outside = (422, "outside_window".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 0..1)), outside);
    map.set_clock_back(1800);
    let unknown = (503, "clock_unknown".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 1..2)), unknown);
    map.set_clock_back(-1800);
    install(&map, 2);
    install(&map, 3);
    let gone = (410, "release_gone".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 1..2)), gone);
}

#[test]
fn every_release_has_its_own_fast_answers() {
    let map = Map::start("point-fast-versions");
    for seq in 1..=3 {
        let release = map.edge.dir.join(format!("release-{seq}"));
        marked(&release, seq);
        assert!(map.edge.import(&release).status.success());
        point(&map, &hours(seq, 0..1));
        wait_for(&map, &format!("release {seq} is ready for fast answers"));
        for seq in seq.max(2) - 1..=seq {
            let point = point(&map, &hours(seq, 0..72));
            assert_eq!((&point["seq"], &point["z_m"]), (&seq.into(), &seq.into()));
            for hour in point["series"].as_array().unwrap() {
                assert_eq!(hour["t2"].as_f64(), Some(seq as f64));
            }
        }
    }
}
