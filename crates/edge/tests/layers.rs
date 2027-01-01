//! Asks the real process of the map for layers, terrain and manifests.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fs;

use ala::domain::Sha256Digest;
use serde_json::Value;

use common::map::{Answer, Map, schema};
use common::{complete, marked};

/// Names and divisors in the order of the format, written down once more.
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
const LAYER_BYTES: usize = 110_450;
const MANIFEST: &str = "/map/v1/releases/1";
const STATIC: &str = "/map/v1/releases/1/static";

fn layer(seq: u64, hour: u32, field: &str) -> String {
    format!("/map/v1/releases/{seq}/layers/{hour}/{field}")
}

fn installed(test: &str) -> Map {
    let map = Map::start(test);
    let output = map.edge.import(complete());
    assert!(output.status.success());
    map
}

/// Contents of a file of the synthetic release, unpacked without our decoder.
fn raw(name: &str) -> Vec<u8> {
    let bytes = fs::read(complete().join(format!("{name}.zst"))).unwrap();
    zstd::decode_all(&bytes[..]).unwrap()
}

/// Successful answer with the headers of unchanged bytes.
fn get(map: &Map, path: &str) -> Answer {
    let answer = map.request("GET", path);
    assert_eq!(answer.code, 200, "{path}: {}", answer.body);
    assert_eq!(answer.headers["cache-control"], "no-cache");
    assert_eq!(answer.headers["x-content-type-options"], "nosniff");
    let length = answer.bytes.len().to_string();
    assert_eq!(answer.headers["content-length"], length);
    let head = map.request("HEAD", path);
    assert_eq!((head.code, head.bytes.len()), (200, 0));
    for name in ["content-length", "content-type", "etag"] {
        assert_eq!(head.headers[name], answer.headers[name]);
    }
    answer
}

/// Answer to a client that has something already.
fn get_if_none(map: &Map, path: &str, known: &str) -> Answer {
    map.request_with("GET", path, &format!("If-None-Match: {known}\r\n"))
}

fn refusal(code: u16, error: &str) -> (u16, String) {
    (code, error.to_owned())
}

#[test]
fn layers_are_exact_planes_of_the_files() {
    let map = installed("layers-bytes");
    let terrain = get(&map, STATIC);
    assert_eq!(terrain.bytes.len(), 220_900);
    assert_eq!(terrain.bytes, raw("static"));
    assert_eq!(terrain.headers["content-type"], "application/octet-stream");
    for hour in [0, 71] {
        let file = raw(&format!("h{hour:03}"));
        assert_eq!(file.len(), FIELDS.len() * LAYER_BYTES);
        let mut tags = BTreeSet::new();
        for (index, (field, _)) in FIELDS.iter().enumerate() {
            let answer = get(&map, &layer(1, hour, field));
            assert_eq!(answer.headers["content-type"], "application/octet-stream");
            let expected = &file[index * LAYER_BYTES..][..LAYER_BYTES];
            assert!(answer.bytes == expected, "{field} at {hour}");
            tags.insert(answer.headers["etag"].clone());
        }
        assert_eq!(tags.len(), FIELDS.len());
    }
}

#[test]
fn manifest_is_the_original_and_describes_the_area() {
    let map = installed("layers-manifest");
    let answer = get(&map, MANIFEST);
    let original = fs::read(complete().join("manifest.json")).unwrap();
    assert_eq!(answer.bytes, original);
    assert_eq!(answer.headers["content-type"], "application/json");
    let digest = Sha256Digest::of(&original);
    assert_eq!(answer.headers["etag"], format!("\"{digest}\""));

    let manifest: Value = serde_json::from_str(&answer.body).unwrap();
    let schema = schema("Manifest");
    let names = |value: &Value| -> BTreeSet<String> {
        value.as_object().unwrap().keys().cloned().collect()
    };
    let required = schema["required"].as_array().unwrap().iter();
    let required: BTreeSet<_> = required.map(|one| one.as_str().unwrap().into()).collect();
    assert_eq!(names(&manifest), required);
    let mut all = required;
    // Only a release that knows the relief around the wind has it.
    all.insert("wind".to_owned());
    assert_eq!(names(&schema["properties"]), all);
    let grid = &manifest["grid"];
    for (name, value) in [
        ("west", 459_531),
        ("north", 4_710_825),
        ("size", 30),
        ("cols", 235),
        ("rows", 235),
        ("epsg", 32_643),
    ] {
        assert_eq!(grid[name], value, "{name}");
    }
}

#[test]
fn cells_of_layers_are_where_the_point_finds_them() {
    let map = installed("layers-area");
    let hour = 7;
    let layers = FIELDS.map(|(field, _)| get(&map, &layer(1, hour, field)).bytes);
    let terrain = get(&map, STATIC).bytes;
    let number = |bytes: &[u8], at: usize| {
        let stored = i16::from_le_bytes([bytes[2 * at], bytes[2 * at + 1]]);
        (stored != -32_768).then_some(f64::from(stored))
    };
    let mut heights = BTreeSet::new();
    for (row, col) in [(51, 59), (0, 0), (0, 234), (234, 0), (234, 234)] {
        let path = format!("/map/v1/releases/1/point?col={col}&row={row}&first={hour}&count=1");
        let point: Value = serde_json::from_str(&map.request("GET", &path).body).unwrap();
        let at = row * 235 + col;
        assert_eq!(point["z_m"].as_f64(), number(&terrain, at));
        assert_eq!(point["ice_percent"].as_f64(), number(&terrain, 55_225 + at));
        heights.insert(point["z_m"].as_i64());
        for ((field, divisor), layer) in FIELDS.iter().zip(&layers) {
            let expected = number(layer, at).map(|stored| stored / divisor);
            assert_eq!(point["series"][0][field].as_f64(), expected, "{field}");
        }
    }
    // Otherwise a flipped grid would look the same.
    assert_eq!(heights.len(), 5);
}

#[test]
fn known_bytes_are_not_sent_again() {
    let map = installed("layers-tags");
    for path in [MANIFEST, STATIC, &layer(1, 3, "t2")] {
        let tag = get(&map, path).headers["etag"].clone();
        for known in [
            tag.clone(),
            "*".to_owned(),
            format!("W/{tag}"),
            format!("\"other\", {tag}"),
        ] {
            let answer = get_if_none(&map, path, &known);
            assert_eq!((answer.code, answer.bytes.len()), (304, 0), "{known}");
            assert_eq!(answer.headers["etag"], tag);
            assert_eq!(answer.headers["cache-control"], "no-cache");
        }
        let bare = tag.trim_matches('"');
        for unknown in ["", "\"other\"", bare, "\"", ",,", "W/"] {
            assert_eq!(get_if_none(&map, path, unknown).code, 200, "{unknown}");
        }
    }
    let tag = get(&map, &layer(1, 3, "t2")).headers["etag"].clone();
    for other in [layer(1, 3, "chill"), layer(1, 4, "t2"), STATIC.to_owned()] {
        assert_eq!(get_if_none(&map, &other, &tag).code, 200, "{other}");
    }
}

#[test]
fn packed_bytes_are_the_same() {
    let map = installed("layers-packed");
    for path in [MANIFEST, STATIC] {
        map.check_forms(path);
    }
    for (field, _) in FIELDS {
        map.check_forms(&layer(1, 7, field));
    }
}

#[test]
fn time_ends_layers_but_not_the_description() {
    let map = installed("layers-window");
    let path = layer(1, 0, "t2");
    let tag = get(&map, &path).headers["etag"].clone();
    let refused = |path: &str, expected: (u16, String)| {
        assert_eq!(map.refusal("GET", path), expected);
        // Bytes that the client keeps are not allowed either.
        let known = get_if_none(&map, path, &tag);
        assert_eq!(known.code, expected.0);
        assert_eq!(known.headers["cache-control"], "no-store");
    };
    refused(&layer(1, 72, "t2"), refusal(422, "outside_window"));
    map.advance(3600);
    refused(&path, refusal(422, "outside_window"));
    get(&map, &layer(1, 72, "t2"));

    map.set_clock_back(1800);
    refused(&layer(1, 5, "t2"), refusal(503, "clock_unknown"));
    get(&map, MANIFEST);
    get(&map, STATIC);
    map.set_clock_back(-1800);
    map.advance(83 * 3600);
    refused(&layer(1, 83, "t2"), refusal(422, "outside_window"));
    get(&map, MANIFEST);
    get(&map, STATIC);
}

#[test]
fn versions_are_never_mixed() {
    let map = Map::start("layers-versions");
    let release = |seq: u64| map.edge.dir.join(format!("release-{seq}"));
    for seq in 1..=3 {
        marked(&release(seq), seq);
    }
    // Every cell of the answer has to belong to the asked release.
    let belongs = |seq: u64| {
        let holds = |bytes: &[u8], number: u64| {
            let number = i16::try_from(number).unwrap().to_le_bytes();
            bytes.as_chunks().0.iter().all(|stored| *stored == number)
        };
        let answer = map.request("GET", &layer(seq, 5, "t2"));
        assert!(answer.code == 200 && holds(&answer.bytes, seq * 10));
        let terrain = map.request("GET", &format!("/map/v1/releases/{seq}/static"));
        assert!(terrain.code == 200 && holds(&terrain.bytes[..LAYER_BYTES], seq));
        let manifest = map.request("GET", &format!("/map/v1/releases/{seq}"));
        let manifest: Value = serde_json::from_str(&manifest.body).unwrap();
        assert_eq!(manifest["seq"], seq);
        answer.headers["etag"].clone()
    };
    let paths = |seq: u64| {
        let release = format!("/map/v1/releases/{seq}");
        [layer(seq, 5, "t2"), format!("{release}/static"), release]
    };
    for path in paths(1) {
        assert_eq!(map.refusal("GET", &path), refusal(404, "release_unknown"));
    }
    assert!(map.edge.import(&release(1)).status.success());
    let first = belongs(1);

    let mut import = map.edge.command(&release(2)).spawn().unwrap();
    while import.try_wait().unwrap().is_none() {
        belongs(1);
    }
    assert!(import.wait().unwrap().success());
    belongs(1);
    let second = belongs(2);
    assert_ne!(first, second);
    assert_eq!(get_if_none(&map, &layer(2, 5, "t2"), &first).code, 200);

    assert!(map.edge.import(&release(3)).status.success());
    belongs(2);
    belongs(3);
    for path in paths(1) {
        assert_eq!(map.refusal("GET", &path), refusal(410, "release_gone"));
        assert_eq!(get_if_none(&map, &path, &first).code, 410);
    }
}

#[test]
fn damaged_objects_are_not_given() {
    let map = installed("layers-damaged");
    let spoil = |name: &str| {
        let file = map.edge.root().join(format!("releases/1/{name}.zst"));
        let mut bytes = fs::read(&file).unwrap();
        let middle = bytes.len() / 2;
        bytes[middle] ^= 1;
        fs::write(&file, bytes).unwrap();
    };
    spoil("h005");
    let damaged = refusal(503, "release_damaged");
    for (field, _) in FIELDS {
        assert_eq!(map.refusal("GET", &layer(1, 5, field)), damaged);
    }
    get(&map, &layer(1, 6, "t2"));
    get(&map, STATIC);
    spoil("static");
    assert_eq!(map.refusal("GET", STATIC), damaged);
    get(&map, &layer(1, 6, "t2"));
}

#[test]
fn malformed_requests_are_refused() {
    let map = installed("layers-requests");
    let releases = "/map/v1/releases";
    for path in [
        "0",
        "x",
        "9007199254740992",
        "0/static",
        "1/layers/84/t2",
        "1/layers/-1/t2",
        "1/layers/1.5/t2",
        "1/layers/h001/t2",
        "1/layers/1/T2",
        "1/layers/1/height",
        "1/layers/1/%FF",
        "1/layers/1/..%2Fstatic",
    ] {
        let answer = map.refusal("GET", &format!("{releases}/{path}"));
        assert_eq!(answer, refusal(400, "bad_request"), "{path}");
    }
    for path in [
        "",
        "1/",
        "1/layers",
        "1/layers/1",
        "1/layers/1/t2/x",
        "1/h001.zst",
    ] {
        let answer = map.refusal("GET", &format!("{releases}/{path}"));
        assert_eq!(answer, refusal(404, "not_found"), "{path}");
    }
    for path in [MANIFEST, STATIC, &layer(1, 1, "t2")] {
        let answer = map.refusal("POST", path);
        assert_eq!(answer, refusal(405, "method_not_allowed"));
    }
}
