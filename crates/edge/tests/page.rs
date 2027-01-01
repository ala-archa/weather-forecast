//! The page that the process of the map serves.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use ala::domain::Sha256Digest;
use common::map::{Map, keep_frame, show_frames};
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

/// Files of the tab that is built in only with the feature.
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
    let html = index().into_bytes();
    let mut files = vec![("/".to_owned(), html, "text/html; charset=utf-8")];
    let tab = DEPARTURES.iter().filter(|_| cfg!(feature = "departures"));
    let own = FILES
        .iter()
        .chain(tab)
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

/// The page as it has to be served by this build.
fn index() -> String {
    let index = source("index.html");
    if !cfg!(feature = "departures") {
        return index;
    }
    let place = "<section id=\"hours\" aria-label=\"По часам\">";
    let (before, after) = index.split_once(place).unwrap();
    [before, &source("departures.html"), place, after].concat()
}

#[test]
fn tab_of_departures_is_only_in_its_own_build() {
    let program = fs::read(env!("CARGO_BIN_EXE_edge")).unwrap();
    let holds = |text: &str| {
        program
            .windows(text.len())
            .any(|part| part == text.as_bytes())
    };
    assert!(holds("Час и точка"));
    assert_eq!(holds("По времени выхода"), cfg!(feature = "departures"));
    if !cfg!(feature = "departures") {
        let map = Map::start("page-without-tab");
        for (name, _) in DEPARTURES {
            let path = format!("/assets/{name}");
            assert_eq!(map.refusal("GET", &path), (404, "not_found".to_owned()));
        }
    }
}

#[test]
fn page_refers_to_nothing_outside() {
    let html = [("index.html", ""), ("departures.html", "")];
    for (name, _) in FILES.into_iter().chain(DEPARTURES).chain(html) {
        // Fonts are our own files.
        let text = source(name).replace("url(/assets/", "");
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

/// Started by `make check-page`, which names Chrome and leaves only loopback.
#[test]
#[ignore = "needs Node and Chrome"]
fn page_works_in_a_browser() {
    in_chrome("browser", |_| {});
}

#[cfg(feature = "departures")]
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

fn in_chrome(script: &str, prepare: impl FnOnce(&mut Map)) {
    let chrome = std::env::var("CHROME").expect("CHROME is the path of the browser");
    let mut map = Map::start(&format!("page-{script}"));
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
                map.wait_for_shown(2, Duration::from_secs(10));
            }
            "clock back" => map.set_clock_back(7200),
            "clock forward" => map.set_clock_back(-7200),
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
