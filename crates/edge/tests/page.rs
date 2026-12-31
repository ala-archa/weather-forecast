//! The page that the process of the map serves.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};
use std::time::Duration;

use common::map::Map;
use common::{fixtures, renumbered};

const WEB: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/web");
const FILES: [(&str, &str, &str); 3] = [
    ("/assets/style.css", "style.css", "text/css; charset=utf-8"),
    ("/assets/app.js", "app.js", "text/javascript; charset=utf-8"),
    (
        "/assets/data.js",
        "data.js",
        "text/javascript; charset=utf-8",
    ),
];

/// Files of the tab that is built in only with the feature.
const DEPARTURES: [(&str, &str, &str); 3] = [
    (
        "/assets/departures.css",
        "departures.css",
        "text/css; charset=utf-8",
    ),
    (
        "/assets/departures.js",
        "departures.js",
        "text/javascript; charset=utf-8",
    ),
    (
        "/assets/summary.js",
        "summary.js",
        "text/javascript; charset=utf-8",
    ),
];

fn source(name: &str) -> String {
    fs::read_to_string(format!("{WEB}/{name}")).unwrap()
}

#[test]
fn page_is_served_with_a_strict_policy() {
    let map = Map::start("page-files");
    let mut total = 0;
    let mut files = vec![("/", index(), "text/html; charset=utf-8")];
    let tab = DEPARTURES.iter().filter(|_| cfg!(feature = "departures"));
    for (path, name, content_type) in FILES.iter().chain(tab) {
        files.push((path, source(name), content_type));
    }
    for (path, content, content_type) in files {
        let answer = map.request("GET", path);
        assert_eq!(answer.code, 200);
        assert_eq!(answer.body, content, "{path}");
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
    assert!(total < 100_000, "{total}");
    for path in [
        "/index.html",
        "/assets/",
        "/assets/test",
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
    let place = "<section aria-label=\"Час и точка\">";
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
        for (path, _, _) in DEPARTURES {
            assert_eq!(map.refusal("GET", path), (404, "not_found".to_owned()));
        }
    }
}

#[test]
fn page_refers_to_nothing_outside() {
    let html = [("", "index.html", ""), ("", "departures.html", "")];
    for (_, name, _) in FILES.into_iter().chain(DEPARTURES).chain(html) {
        let text = source(name);
        for sign in ["://", "url(", "@import", "src=\"//", "href=\"//"] {
            assert!(!text.contains(sign), "{sign} in {name}");
        }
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
    in_chrome("browser");
}

#[cfg(feature = "departures")]
#[test]
#[ignore = "needs Node and Chrome"]
fn departures_work_in_a_browser() {
    in_chrome("departures");
}

fn in_chrome(script: &str) {
    let chrome = std::env::var("CHROME").expect("CHROME is the path of the browser");
    let map = Map::start(&format!("page-{script}"));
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
                let release = fixtures().join("complete");
                assert!(map.edge.import(&release).status.success());
            }
            "import 2" => {
                let release = map.edge.dir.join("second");
                renumbered(&release, 2);
                assert!(map.edge.import(&release).status.success());
                map.wait_for_shown(2, Duration::from_secs(10));
            }
            "clock back" => map.set_clock_back(7200),
            "clock forward" => map.set_clock_back(-7200),
            "advance 1" => map.advance(3600),
            "advance 3" => map.advance(3 * 3600),
            "expire" => map.advance(78 * 3600),
            _ => panic!("{action}"),
        }
        answers.write_all(b"done\n").unwrap();
    }
    assert!(browser.wait().unwrap().success());
    println!("pictures are in {}", out.display());
}
