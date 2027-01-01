//! Asks the real process of the map for the forecast of one cell.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ala::domain::Mode;
use ala::geo::{Grid, Zone};
use ala::store::ReleaseStore;
use ala::wire::Expected;
use serde_json::Value;

use common::map::{Map, schema};
use common::{complete, marked, renumbered};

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
    path(seq, (51, 59), hours.start, hours.end - hours.start)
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
    let at = 2 * (field * 55_225 + row * 235 + col);
    let stored = i16::from_le_bytes([raw[at], raw[at + 1]]);
    (stored != -32_768).then_some(f64::from(stored))
}

#[test]
fn series_equals_the_decoded_files() {
    let map = installed("point-values");
    let raw = |name: &str| {
        let bytes = fs::read(complete().join(format!("{name}.zst"))).unwrap();
        zstd::decode_all(&bytes[..]).unwrap()
    };
    let (terrain, frames) = (
        raw("static"),
        (0..72).map(|hour| raw(&format!("h{hour:03}"))),
    );
    let frames: Vec<_> = frames.collect();
    let mut directions = 0;
    for cell in [(51, 59), (0, 0), (0, 234), (234, 0), (234, 234)] {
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
fn packed_series_is_the_same() {
    let map = installed("point-packed");
    let whole = map.packed(&path(1, (51, 59), 0, 72));
    assert_eq!(whole.headers["content-encoding"], "gzip");
    assert_eq!(whole.headers["vary"], "accept-encoding");
    // These fit in one packet as they are.
    for short in [&path(1, (51, 59), 0, 1), "/map/v1/status", "/map/v1/camera"] {
        let headers = map
            .request_with("GET", short, "Accept-Encoding: gzip\r\n")
            .headers;
        assert!(!headers.contains_key("content-encoding"), "{short}");
    }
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

    map.edit("lab", "demo-area7-v1", "other-stream-v1");
    map.restart();
    let foreign = (503, "release_foreign".to_owned());
    assert_eq!(map.refusal("GET", &hours(1, 0..1)), foreign);
}

#[test]
fn malformed_requests_are_refused() {
    let map = installed("point-requests");
    let good = "col=59&row=51&first=0&count=1";
    let expected = (400, "bad_request".to_owned());
    for query in [
        "",
        "col=59&row=51&first=0",
        "col=59&row=51&first=0&count=1&count=1",
        "col=59&row=51&first=0&count=1&z=1",
        "col=-1&row=51&first=0&count=1",
        "col=1.5&row=51&first=0&count=1",
        "col=&row=51&first=0&count=1",
        "col=235&row=51&first=0&count=1",
        "col=59&row=235&first=0&count=1",
        "col=59&row=51&first=84&count=1",
        "col=59&row=51&first=0&count=0",
        "col=59&row=51&first=0&count=73",
        "col=59&row=51&first=0&count=99999999999999999999",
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
        (51, 59),
        (0, 0),
        (0, 234),
        (41, 3),
        (42, 3),
        (234, 0),
        (234, 234),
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
    small.edit("edge", "cache_mib: 64", "cache_mib: 1");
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

/// Installs the next release whose preparation stops at its last hour until something is
/// written into the returned file. Reading of a pipe without a writer waits.
fn install_held(map: &Map, release: &Path) -> PathBuf {
    map.signal("STOP");
    assert!(map.edge.import(release).status.success());
    let seq = map.edge.active().unwrap();
    let last = map.edge.root().join(format!("releases/{seq}/h071.zst"));
    fs::remove_file(&last).unwrap();
    assert!(
        Command::new("mkfifo")
            .arg(&last)
            .status()
            .unwrap()
            .success()
    );
    map.signal("CONT");
    last
}

/// A map that shows the first release and prepares the second one for as long as it takes.
fn with_held_second(test: &str) -> (Map, PathBuf) {
    let map = installed(test);
    wait_for(&map, "release 1 is ready for fast answers");
    let release = map.edge.dir.join("release-2");
    renumbered(&release, 2);
    let last = install_held(&map, &release);
    (map, last)
}

fn status(map: &Map) -> Value {
    let answer = map.request("GET", "/map/v1/status");
    assert_eq!(answer.code, 200, "{}", answer.body);
    serde_json::from_str(&answer.body).unwrap()
}

#[test]
fn release_is_prepared_without_any_request() {
    let map = installed("shown-quiet");
    wait_for(&map, "release 1 is ready for fast answers");
    install(&map, 2);
    wait_for(&map, "release 2 is ready for fast answers");
    // It is announced only after that, and the first point is a fast one.
    assert_eq!(status(&map)["seq"], 2);
}

#[test]
fn previous_release_is_shown_whole_during_the_preparation() {
    let (map, last) = with_held_second("shown-previous");
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(1) {
        let asked = Instant::now();
        assert_eq!(status(&map)["seq"], 1);
        assert_eq!(point(&map, &hours(1, 0..72))["seq"], 1);
        for part in ["", "/static", "/layers/71/t2"] {
            let path = format!("/map/v1/releases/1{part}");
            assert_eq!(map.request("GET", &path).code, 200, "{path}");
        }
        // Nobody waits for the work, and one thread does it for all of them.
        assert!(asked.elapsed() < Duration::from_secs(1));
        assert!(map.threads("series") <= 1);
    }
    assert_eq!(map.threads("series"), 1);
    assert!(!map.log().contains("release 2"));

    // A preparation that fails keeps nothing back, the points are read from the files.
    let held = fs::File::options().write(true).open(&last).unwrap();
    fs::remove_file(&last).unwrap();
    fs::write(&last, "damaged").unwrap();
    drop(held);
    map.wait_for_shown(2, Duration::from_secs(2));
    assert!(
        map.log()
            .contains("release 2 is answered from its files only")
    );
    assert_eq!(point(&map, &hours(2, 0..5))["seq"], 2);
    let damaged = (503, "release_damaged".to_owned());
    assert_eq!(map.refusal("GET", &hours(2, 0..72)), damaged);
}

#[test]
fn preparation_that_never_ends_keeps_nothing_back() {
    let (map, _last) = with_held_second("shown-limit");
    let waited = map.wait_for_shown(2, Duration::from_secs(80));
    assert!(waited > Duration::from_secs(50), "{waited:?}");
    assert_eq!(point(&map, &hours(2, 0..5))["seq"], 2);
    assert_eq!(map.threads("series"), 1);
}

#[test]
fn damaged_previous_release_is_not_kept() {
    let (map, _last) = with_held_second("shown-damaged");
    assert_eq!(status(&map)["seq"], 1);
    let file = map.edge.root().join("releases/1/h071.zst");
    fs::write(&file, "damaged").unwrap();
    let damaged = (503, "release_damaged".to_owned());
    assert_eq!(
        map.refusal("GET", "/map/v1/releases/1/layers/71/t2"),
        damaged
    );
    assert_eq!(status(&map)["seq"], 2);
}

#[test]
fn previous_release_without_fast_answers_is_not_kept() {
    let map = Map::start("shown-unprepared");
    map.signal("STOP");
    install(&map, 1);
    fs::write(map.edge.root().join("releases/1/h071.zst"), "damaged").unwrap();
    map.signal("CONT");
    wait_for(&map, "release 1 is answered from its files only");
    assert_eq!(status(&map)["seq"], 1);
    let release = map.edge.dir.join("release-2");
    renumbered(&release, 2);
    let _last = install_held(&map, &release);
    assert_eq!(status(&map)["seq"], 2);
}

#[test]
fn damaged_active_release_gives_way_to_the_earlier_one() {
    let map = installed("shown-back");
    install(&map, 2);
    map.wait_for_shown(2, Duration::from_secs(10));
    fs::write(map.edge.root().join("releases/2/h071.zst"), "damaged").unwrap();
    let expected = Expected {
        mode: Mode::Synthetic,
        stream: "demo-area7-v1".parse().unwrap(),
        grid: Grid::new(Zone::DEFAULT, 459_531, 4_710_825),
    };
    // The start of the node does the same.
    let mut store = ReleaseStore::open(&map.edge.root(), expected, 120, 2).unwrap();
    assert!(store.check_active().unwrap().damage.is_some());
    assert_eq!(status(&map)["seq"], 1);
}

#[test]
fn first_release_is_shown_at_once() {
    let mut map = Map::start("shown-first");
    assert_eq!(status(&map)["state"], "empty");
    let release = map.edge.dir.join("release-1");
    renumbered(&release, 1);
    let _last = install_held(&map, &release);
    assert_eq!(status(&map)["seq"], 1);
    assert_eq!(point(&map, &hours(1, 0..5))["seq"], 1);
    // The same after a restart, whatever was shown before.
    map.restart();
    assert_eq!(status(&map)["seq"], 1);
}

#[test]
fn old_release_keeps_its_age_and_gives_way_when_it_expires() {
    // The next release comes some hours later, only the last answer differs.
    for (age_h, seq, state) in [(4, 1, "aging"), (100, 2, "fresh")] {
        let map = installed(&format!("shown-age-{age_h}"));
        wait_for(&map, "release 1 is ready for fast answers");
        assert_eq!(status(&map)["seq"], 1);
        map.advance(age_h * 3600);
        let release = map.edge.dir.join("release-2");
        renumbered(&release, 2);
        let file = release.join("manifest.json");
        let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        let hour = format!("2026-01-{:02}T{:02}:00:00Z", 1 + age_h / 24, age_h % 24);
        for name in ["anchor", "cutoff", "generated"] {
            manifest[name] = hour.clone().into();
        }
        fs::write(&file, manifest.to_string()).unwrap();
        install_held(&map, &release);
        let shown = status(&map);
        assert_eq!(
            (&shown["seq"], &shown["state"]),
            (&seq.into(), &state.into())
        );
        let first = if seq == 1 { age_h } else { 0 };
        assert_eq!(shown["first_offset"], first);
    }
}

#[test]
fn releases_in_a_row_never_go_back() {
    let (map, last) = with_held_second("shown-row");
    let is_over = AtomicBool::new(false);
    let seen = thread::scope(|scope| {
        let clients = [0; 4].map(|_| {
            scope.spawn(|| {
                let mut seen = Vec::new();
                let start = Instant::now();
                // The limit is for a test that has failed meanwhile.
                while !is_over.load(Ordering::Relaxed) && start.elapsed().as_secs() < 60 {
                    seen.push(status(&map)["seq"].as_u64().unwrap());
                }
                seen.dedup();
                seen
            })
        });
        assert_eq!(status(&map)["seq"], 1);
        // The work goes on until this file is closed.
        let held = fs::File::options().write(true).open(&last).unwrap();
        // The node keeps two releases, the first one is gone and cannot be shown any more.
        install(&map, 3);
        assert_ne!(status(&map)["seq"], 1);
        drop(held);
        wait_for(&map, "release 3 is ready for fast answers");
        map.wait_for_shown(3, Duration::from_secs(5));
        install(&map, 4);
        map.wait_for_shown(4, Duration::from_secs(10));
        is_over.store(true, Ordering::Relaxed);
        clients.map(|client| client.join().unwrap())
    });
    for seen in seen {
        assert!(seen.is_sorted(), "{seen:?}");
        assert_eq!((seen.first(), seen.last()), (Some(&1), Some(&4)));
    }
}
