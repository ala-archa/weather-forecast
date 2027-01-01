//! The page that the process of the map serves.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeSet;
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use ala::domain::Sha256Digest;
use common::map::{Map, another_place, copy_background, keep_frame, set_background, show_frames};
use common::{complete, renumbered};

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/web");
const CSS: &str = "text/css; charset=utf-8";
const SCRIPT: &str = "text/javascript; charset=utf-8";
/// Written here, name and kind.
const FILES: [(&str, &str); 8] = [
    ("style.css", CSS),
    ("app.js", SCRIPT),
    ("camera.js", SCRIPT),
    ("data.js", SCRIPT),
    ("map.js", SCRIPT),
    ("plots.js", SCRIPT),
    ("table.js", SCRIPT),
    ("theme.js", SCRIPT),
];

/// Files of the tab that is there only when the settings ask for it, as those of the examples do.
const DEPARTURES: [(&str, &str); 3] = [
    ("departures.css", CSS),
    ("departures.js", SCRIPT),
    ("summary.js", SCRIPT),
];

/// Taken from elsewhere or made by `tools/basemap.py`: where the source lies, name and kind.
const TAKEN: [(&str, &str, &str); 7] = [
    ("", "licenses.txt", "text/plain; charset=utf-8"),
    ("terrain/", "base.json", "application/json"),
    ("terrain/", "relief.jpg", "image/jpeg"),
    ("vendor/", "leaflet.js", SCRIPT),
    ("vendor/", "leaflet.css", CSS),
    ("vendor/", "JetBrainsMono-Regular.woff2", "font/woff2"),
    ("vendor/", "JetBrainsMono-Bold.woff2", "font/woff2"),
];

/// Of the published releases: Leaflet 1.9.4 from npm, JetBrains Mono 2.304 from GitHub.
const PUBLISHED: [(&str, &str); 4] = [
    (
        "leaflet.js",
        "db49d009c841f5ca34a888c96511ae936fd9f5533e90d8b2c4d57596f4e5641a",
    ),
    (
        "leaflet.css",
        "a7837102824184820dfa198d1ebcd109ff6d0ff9a2672a074b9a1b4d147d04c6",
    ),
    (
        "JetBrainsMono-Regular.woff2",
        "a9cb1cd82332b23a47e3a1239d25d13c86d16c4220695e34b243effa999f45f2",
    ),
    (
        "JetBrainsMono-Bold.woff2",
        "c503cc5ec5f8b2c7666b7ecda1adf44bd45f2e6579b2eba0fc292150416588a2",
    ),
];

fn source(name: &str) -> String {
    fs::read_to_string(format!("{WEB}/{name}")).unwrap()
}

#[test]
fn page_is_served_with_a_strict_policy() {
    let map = Map::start("page-files");
    let mut total = 0;
    let kept = kept_assets(&map);
    let html = index(&map).replace("\"/assets/", &format!("\"{kept}"));
    let html = html.into_bytes();
    let mut files = vec![("/".to_owned(), html, "text/html; charset=utf-8")];
    let own = FILES
        .iter()
        .chain(&DEPARTURES)
        .map(|(name, kind)| ("", *name, *kind));
    for (place, name, content_type) in own.chain(TAKEN) {
        let content = fs::read(format!("{WEB}/{place}{name}")).unwrap();
        files.push((format!("/assets/{name}"), content, content_type));
    }
    for (path, content, content_type) in files {
        let path = path.as_str();
        let answer = map.request("GET", path);
        assert_eq!(answer.code, 200);
        assert!(answer.bytes == content, "{path}");
        assert_eq!(answer.headers["content-type"], content_type);
        assert_eq!(answer.headers["cache-control"], "no-cache");
        let policy = &answer.headers["content-security-policy"];
        assert!(policy.starts_with("default-src 'none';"));
        assert!(!policy.contains("unsafe") && !policy.contains('*'));
        let known = format!("If-None-Match: {}\r\n", answer.headers["etag"]);
        assert_eq!(map.request_with("GET", path, &known).code, 304);
        assert_eq!(map.refusal("POST", path).0, 405);
        total += answer.bytes.len();
    }
    // The first visit reads all of it through the network of the hut.
    assert!(total < 1_300_000, "{total}");
    for path in [
        "/index.html",
        "/assets/",
        "/assets/test",
        "/assets/vendor/leaflet.js",
        "/assets/..%2Fapp.js",
    ] {
        assert_eq!(map.refusal("GET", path), (404, "not_found".to_owned()));
    }
}

/// The page as it has to be served by this build, without the digest in the addresses.
fn index(map: &Map) -> String {
    let place = map.request("GET", "/map/v1/place").body;
    document()
        .replace("{area}", "Ала-Арча")
        .replace("{timezone}", "Asia/Bishkek")
        .replace("{cell_m}", "30")
        .replace("{marks}", r#"{"cold":-20.0,"gust":15.0,"water":1.0}"#)
        .replace("{place}", &place)
}

/// The tab goes before it.
const HOURS: &str = "<section id=\"hours\" aria-label=\"По часам\">";

fn document() -> String {
    let index = source("index.html");
    let (before, after) = index.split_once(HOURS).unwrap();
    [before, &source("departures.html"), HOURS, after].concat()
}

/// Where the files lie that may be kept for ever, as the page names it.
fn kept_assets(map: &Map) -> String {
    let html = map.request("GET", "/").body;
    let (_, rest) = html.split_once("\"/assets/").unwrap();
    let digest = rest.split_once('/').unwrap().0;
    assert!(digest.parse::<Sha256Digest>().is_ok(), "{digest}");
    format!("/assets/{digest}/")
}

fn names() -> impl Iterator<Item = &'static str> {
    let own = FILES.iter().chain(&DEPARTURES).map(|(name, _)| *name);
    own.chain(TAKEN.iter().map(|(_, name, _)| *name))
}

#[test]
fn files_of_the_page_are_packed_unless_they_are_already() {
    let map = Map::start("page-packed");
    let kept = kept_assets(&map);
    map.check_forms("/");
    for name in names() {
        for path in [format!("{kept}{name}"), format!("/assets/{name}")] {
            if name.ends_with(".jpg") || name.ends_with(".woff2") {
                let headers = map.packed(&path).headers;
                assert!(!headers.contains_key("content-encoding"), "{path}");
                assert!(!headers.contains_key("vary"), "{path}");
            } else {
                map.check_forms(&path);
            }
        }
    }
}

#[test]
fn only_an_address_with_the_digest_is_kept_for_ever() {
    let map = Map::start("page-kept");
    let kept = kept_assets(&map);
    let forever = "public, max-age=31536000, immutable";
    for name in names() {
        let old = map.request("GET", &format!("/assets/{name}"));
        let new = map.request("GET", &format!("{kept}{name}"));
        assert!(new.code == 200 && new.bytes == old.bytes, "{name}");
        assert_eq!(old.headers["cache-control"], "no-cache");
        assert_eq!(new.headers["cache-control"], forever);
        for header in ["etag", "content-type", "content-security-policy"] {
            assert_eq!(new.headers[header], old.headers[header], "{name}");
        }
    }
    assert_eq!(map.request("GET", "/").headers["cache-control"], "no-cache");
    // A tab of an earlier build must not take the present files for its own.
    let other = format!("/assets/{}/", Sha256Digest::of(b"another build"));
    for path in [
        format!("{other}app.js"),
        format!(
            "{}app.js",
            kept.to_uppercase().replace("/ASSETS", "/assets")
        ),
        format!("{kept}test"),
        kept.clone(),
        format!("{kept}{kept}app.js"),
    ] {
        assert_eq!(map.refusal("GET", &path), (404, "not_found".to_owned()));
    }
}

#[test]
fn page_names_only_files_that_are_there() {
    let map = Map::start("page-names");
    let kept = kept_assets(&map);
    let html = map.request("GET", "/").body;
    let mut found = BTreeSet::new();
    for sign in ["href=\"", "src=\""] {
        for rest in html.split(sign).skip(1) {
            let address = rest.split_once('"').unwrap().0;
            if address != "data:," {
                let name = address.strip_prefix(&kept).expect(address);
                assert_eq!(map.request("GET", address).code, 200, "{address}");
                found.insert(name.to_owned());
            }
        }
    }
    // Otherwise one file is found only after another one has come.
    let all: BTreeSet<_> = names().map(str::to_owned).collect();
    assert_eq!(found, all);
    for (name, _) in FILES.into_iter().chain(DEPARTURES) {
        for font in source(name).split("url(").skip(1) {
            let font = font.split_once(')').unwrap().0;
            assert!(all.contains(font), "{font} in {name}");
        }
    }
}

const KEY: &str = "  departures: true\n";
const MARKS: &str = "  departure_marks:
    min_gust_ms: 15
    max_cold_c: -20
    min_water_mm: 1
";

/// Settings of an earlier version do not have the key, and the page stays as it was.
#[test]
fn page_has_the_tab_of_departures_only_when_it_is_asked_for() {
    let mut map = Map::start("page-without-tab");
    let usual = kept_assets(&map);
    let off = "  departures: false\n";
    for (from, to) in [(KEY, off), (off, ""), (MARKS, "")] {
        map.edit("edge", from, to);
        map.restart();
        let html = map.request("GET", "/").body;
        for trace in ["departure", "marks-data", "summary.js", "На время выхода"] {
            assert!(!html.contains(trace), "{trace}");
        }
        assert!(html.contains(HOURS));
        assert_ne!(kept_assets(&map), usual);
        for (name, _) in DEPARTURES {
            let path = format!("/assets/{name}");
            assert_eq!(map.refusal("GET", &path), (404, "not_found".to_owned()));
        }
    }
}

#[test]
fn tab_of_departures_has_the_marks_of_the_settings() {
    let mut map = Map::start("page-marks");
    let told = |map: &Map| {
        let html = map.request("GET", "/").body;
        let (_, rest) = html.split_once("id=\"marks-data\">").unwrap();
        let marks = rest.split_once("</script>").unwrap().0;
        serde_json::from_str::<serde_json::Value>(marks).unwrap()
    };
    let usual = serde_json::json!({ "gust": 15.0, "cold": -20.0, "water": 1.0 });
    assert_eq!(told(&map), usual);
    let one = "  departure_marks:\n    max_cold_c: -7.25\n";
    map.edit("edge", MARKS, one);
    map.restart();
    let wanted = serde_json::json!({ "gust": 15.0, "cold": -7.25, "water": 1.0 });
    assert_eq!(told(&map), wanted);
    map.edit("edge", one, "");
    map.restart();
    assert_eq!(told(&map), usual);
}

#[test]
fn page_refers_to_nothing_outside() {
    let html = [("index.html", ""), ("departures.html", "")];
    for (name, _) in FILES.into_iter().chain(DEPARTURES).chain(html) {
        // Fonts are our own files.
        let text = source(name).replace("url(JetBrainsMono-", "");
        for sign in ["://", "url(", "@import", "src=\"//", "href=\"//"] {
            assert!(!text.contains(sign), "{sign} in {name}");
        }
    }
}

#[test]
fn parts_of_others_are_as_they_were_published() {
    let licenses = source("licenses.txt");
    for (name, digest) in PUBLISHED {
        let content = fs::read(format!("{WEB}/vendor/{name}")).unwrap();
        assert_eq!(Sha256Digest::of(&content).to_string(), digest, "{name}");
        assert!(licenses.contains(name), "{name}");
    }
    for sign in [
        "Volodymyr Agafonkin",
        "SIL OPEN FONT LICENSE",
        "OpenStreetMap contributors",
    ] {
        assert!(licenses.contains(sign), "{sign}");
    }
}

#[test]
fn every_field_of_the_contract_can_be_chosen() {
    let contract = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts/fields.yaml");
    let contract = fs::read_to_string(contract).unwrap();
    let values = |key: &str| -> Vec<String> {
        let lines = contract
            .lines()
            .filter_map(|line| line.trim().strip_prefix(key));
        lines.map(|value| value.trim().to_owned()).collect()
    };
    let (ids, multipliers) = (values("id:"), values("multiply_for_storage:"));
    assert_eq!((ids.len(), multipliers.len()), (18, 18));
    let data = source("data.js");
    let layers = data.split("export const LAYERS").nth(1).unwrap();
    let layers = layers.split("\n];").next().unwrap();
    for (id, multiplier) in ids.iter().zip(&multipliers) {
        assert!(data.contains(&format!("\n  {id}: {multiplier},\n")), "{id}");
        assert!(layers.contains(&format!("'{id}'")), "{id}");
    }
}

/// The tests of the page in Node read the same as the page itself.
#[test]
fn tests_of_the_page_know_the_place() {
    let map = Map::start("page-place");
    let place = map.request("GET", "/map/v1/place").body;
    assert!(
        source("test/place.js").contains(&format!("'{place}'")),
        "{place}"
    );
}

/// Started by `make check-page`, which names Chrome and leaves only loopback.
#[test]
#[ignore = "needs Node and Chrome"]
fn page_works_in_a_browser() {
    in_chrome("browser", |_| {});
}

#[test]
#[ignore = "needs Node and Chrome"]
fn page_without_the_tab_works_in_a_browser() {
    in_chrome_as("browser", "browser-alone", |map| {
        map.edit("edge", KEY, "");
        map.restart();
    });
}

#[test]
#[ignore = "needs Node and Chrome"]
fn departures_work_in_a_browser() {
    in_chrome("departures", |_| {});
}

#[test]
#[ignore = "needs Node and Chrome"]
fn camera_works_in_a_browser() {
    in_chrome("camera", show_frames);
}

/// The same grid, so that the release suits it. Everything else is of another area.
#[test]
#[ignore = "needs Node and Chrome"]
fn another_area_works_in_a_browser() {
    in_chrome("area", |map| {
        another_place(map);
        let nowhere = map.edge.dir.join("maps");
        set_background(map, &nowhere);
        map.restart();
        assert!(map.log().contains("there is no background"));
    });
}

fn in_chrome(script: &str, prepare: impl FnOnce(&mut Map)) {
    in_chrome_as(script, script, prepare);
}

fn in_chrome_as(script: &str, name: &str, prepare: impl FnOnce(&mut Map)) {
    let chrome = std::env::var("CHROME").expect("CHROME is the path of the browser");
    let mut map = Map::start(&format!("page-{name}"));
    prepare(&mut map);
    let out = map.edge.dir.join("browser");
    fs::create_dir(&out).unwrap();
    let mut browser = Command::new("node")
        .arg(format!("{WEB}/test/{script}.js"))
        .args([map.origin(), chrome])
        .arg(&out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut answers = browser.stdin.take().unwrap();
    for line in BufReader::new(browser.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let Some(action) = line.strip_prefix("do: ") else {
            println!("{line}");
            continue;
        };
        match action {
            "import 1" => {
                let release = complete();
                assert!(map.edge.import(release).status.success());
            }
            "import 2" => {
                let release = map.edge.dir.join("second");
                renumbered(&release, 2);
                assert!(map.edge.import(&release).status.success());
                map.wait_for_shown(2, Duration::from_secs(60));
            }
            "clock back" => map.set_clock_back(7200),
            "clock forward" => map.set_clock_back(-7200),
            "background" => {
                copy_background(&map.edge.dir.join("maps"), |_| {});
                map.restart();
            }
            "frame" => keep_frame(&map, "2026-01-01T00:00:00Z", "day"),
            "frame of the night" => keep_frame(&map, "2026-01-01T00:30:00Z", "night"),
            "advance half" => map.advance(1800),
            "advance 1" => map.advance(3600),
            "advance 3" => map.advance(3 * 3600),
            "expire" => map.advance(78 * 3600),
            "another stream" => {
                let stream = "stream: demo-area7-v1";
                let later = format!("stream: later-area-v1\nstate_{stream}");
                map.edit("lab", stream, &later);
                map.restart();
            }
            _ => panic!("{action}"),
        }
        answers.write_all(b"done\n").unwrap();
    }
    assert!(browser.wait().unwrap().success());
    println!("pictures are in {}", out.display());
}
