//! Asks the real process of the map over HTTP.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

use ala::clock::LabClock;
use ala::domain::UtcSecond;
use serde_json::Value;

use common::{Edge, fixtures, renumbered, text};

const CONTRACT: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../contracts/map.openapi.json"
);
const STATUS: &str = "/map/v1/status";

struct Map {
    edge: Edge,
    address: SocketAddr,
    process: Option<Child>,
}

/// Address below the range that the kernel gives out by itself, so it stays free
/// while the process of the map restarts.
fn free_address() -> SocketAddr {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    let start = 20_000 + u16::try_from(std::process::id() % 1000).unwrap() * 10;
    loop {
        let port = start + NEXT.fetch_add(1, Ordering::Relaxed);
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        if TcpListener::bind(address).is_ok() {
            return address;
        }
    }
}

struct Answer {
    code: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Map {
    fn start(test: &str) -> Self {
        let edge = Edge::new(test);
        let address = free_address();
        let mut map = Self {
            edge,
            address,
            process: None,
        };
        map.edit("edge", "127.0.0.1:9080", &address.to_string());
        map.restart();
        map
    }

    fn edit(&self, file: &str, from: &str, to: &str) {
        let path = self.edge.dir.join(format!("config/{file}.yaml"));
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains(from));
        fs::write(path, content.replace(from, to)).unwrap();
    }

    fn log_file(&self) -> PathBuf {
        self.edge.dir.join("map.log")
    }

    fn log(&self) -> String {
        fs::read_to_string(self.log_file()).unwrap()
    }

    fn restart(&mut self) {
        self.stop();
        let log = fs::File::create(self.log_file()).unwrap();
        let mut child = self
            .edge
            .on_stand("map")
            .stdout(Stdio::piped())
            .stderr(log)
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        self.process = Some(child);
        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "{}", self.log());
    }

    fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.kill().unwrap();
            process.wait().unwrap();
        }
    }

    fn request(&self, method: &str, path: &str) -> Answer {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let request = format!("{method} {path} HTTP/1.1\r\nHost: hut\r\nConnection: close\r\n\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (head, body) = answer.split_once("\r\n\r\n").unwrap();
        let mut lines = head.lines();
        let code = lines.next().unwrap().split(' ').nth(1).unwrap();
        Answer {
            code: code.parse().unwrap(),
            headers: lines
                .map(|line| line.split_once(": ").unwrap())
                .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
                .collect(),
            body: body.to_owned(),
        }
    }

    /// Successful status that follows the contract.
    fn status(&self) -> Value {
        let answer = self.request("GET", STATUS);
        assert_eq!(answer.code, 200, "{}", answer.body);
        assert_eq!(answer.headers["cache-control"], "no-store");
        assert_eq!(answer.headers["content-type"], "application/json");
        let status = serde_json::from_str(&answer.body).unwrap();
        follows_contract(&status);
        status
    }

    fn state(&self) -> String {
        self.status()["state"].as_str().unwrap().to_owned()
    }

    /// Code of a refusal, its body follows the contract and tells nothing else.
    fn refusal(&self, method: &str, path: &str) -> (u16, String) {
        let answer = self.request(method, path);
        assert_eq!(answer.headers["cache-control"], "no-store");
        assert_eq!(answer.headers["content-type"], "application/json");
        let body: Value = serde_json::from_str(&answer.body).unwrap();
        let fields = body.as_object().unwrap();
        assert_eq!(fields.len(), 1);
        let error = fields["error"].as_str().unwrap();
        assert!(!error.is_empty() && error.len() <= 80);
        let allowed = |symbol: u8| symbol.is_ascii_alphanumeric() || b"_.-".contains(&symbol);
        assert!(error.bytes().all(allowed), "{error}");
        (answer.code, error.to_owned())
    }

    /// Moves only the wall clock, as someone who sets the time by hand.
    fn set_clock_back(&self, seconds: i64) {
        let file = self.edge.dir.join("state/clock.json");
        let mut time: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        time["offset_s"] = (time["offset_s"].as_i64().unwrap() - seconds).into();
        fs::write(file.with_extension("new"), time.to_string()).unwrap();
        fs::rename(file.with_extension("new"), file).unwrap();
    }

    fn advance(&self, seconds: u32) {
        let clock = LabClock::open(self.edge.dir.join("state/clock.json"));
        clock.advance(seconds).unwrap();
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        self.stop();
    }
}

fn follows_contract(status: &Value) {
    let contract: Value = serde_json::from_slice(&fs::read(CONTRACT).unwrap()).unwrap();
    let schema = &contract["components"]["schemas"]["PublicStatus"];
    let (fields, properties) = (
        status.as_object().unwrap(),
        schema["properties"].as_object().unwrap(),
    );
    let required = schema["required"].as_array().unwrap();
    assert_eq!(fields.len(), properties.len());
    assert!(
        required
            .iter()
            .all(|name| fields.contains_key(name.as_str().unwrap()))
    );
    for (name, value) in fields {
        let rule = &properties[name];
        let within = |rule: &Value| {
            let value = value.as_u64().unwrap();
            assert!(value >= rule["minimum"].as_u64().unwrap(), "{name}");
            assert!(value <= rule["maximum"].as_u64().unwrap(), "{name}");
        };
        match name.as_str() {
            "seq" if value.is_null() => assert_eq!(rule["oneOf"][1]["type"], "null"),
            "seq" => within(&rule["oneOf"][0]),
            "first_offset" | "usable_hours" => within(rule),
            "state" => assert!(rule["enum"].as_array().unwrap().contains(value)),
            "now" => {
                let now = value.as_str().unwrap();
                assert!(now.ends_with('Z') && now.parse::<UtcSecond>().is_ok());
            }
            _ => assert_eq!(
                (name.as_str(), rule["type"].as_str()),
                ("stream", Some("string"))
            ),
        }
    }
}

/// All files of the node with their contents, without the ones that `SQLite` keeps
/// to coordinate its readers.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(files(&path));
        } else if !path.ends_with("state.db-shm") && !path.ends_with("state.db-wal") {
            let content = fs::read(&path).unwrap();
            found.insert(path, content);
        }
    }
    found
}

#[test]
fn empty_node_says_so_and_then_shows_the_release() {
    let map = Map::start("map-empty");
    let status = map.status();
    assert_eq!(status["state"], "empty");
    assert!(status["seq"].is_null());
    assert_eq!(status["usable_hours"], 0);
    // It does not create the state of the node.
    assert!(!map.edge.root().exists());

    let output = map.edge.import(&fixtures().join("complete"));
    assert!(output.status.success(), "{}", text(&output));
    let before = files(&map.edge.root());
    let status = map.status();
    assert_eq!(status["state"], "fresh");
    assert_eq!(status["seq"], 1);
    assert_eq!(status["usable_hours"], 72);
    assert_eq!(files(&map.edge.root()), before);
}

#[test]
fn only_reading_of_known_paths_is_allowed() {
    let map = Map::start("map-requests");
    let head = map.request("HEAD", STATUS);
    assert_eq!((head.code, head.body.as_str()), (200, ""));
    assert_eq!(
        head.headers["content-length"],
        map.request("GET", STATUS).body.len().to_string()
    );
    for method in ["POST", "PUT", "DELETE", "PATCH", "OPTIONS"] {
        let expected = (405, "method_not_allowed".to_owned());
        assert_eq!(map.refusal(method, STATUS), expected, "{method}");
    }
    assert_eq!(map.request("POST", STATUS).headers["allow"], "GET,HEAD");
    for path in [
        "/",
        "/map/v1",
        "/map/v1/status/",
        "/map/v1/../../etc/passwd",
        "/sync/v1/status",
        "/config/edge.yaml",
    ] {
        let expected = (404, "not_found".to_owned());
        assert_eq!(map.refusal("GET", path), expected, "{path}");
        assert_eq!(map.refusal("POST", path), expected, "{path}");
    }
}

#[test]
fn wrong_clock_hides_the_hours() {
    let mut map = Map::start("map-clock");
    assert!(
        map.edge
            .import(&fixtures().join("complete"))
            .status
            .success()
    );
    map.advance(3600);
    assert_eq!(map.status()["first_offset"], 1);

    map.set_clock_back(1800);
    let status = map.status();
    assert_eq!(status["state"], "clock_unknown");
    assert_eq!(
        (&status["seq"], &status["usable_hours"]),
        (&1.into(), &0.into())
    );
    map.set_clock_back(-1800);
    assert_eq!(map.state(), "fresh");

    // A clock that is wrong from the start does not jump.
    map.set_clock_back(20 * 365 * 86_400);
    map.restart();
    assert_eq!(map.state(), "clock_unknown");
}

#[test]
fn damaged_and_foreign_releases_are_not_shown() {
    let mut map = Map::start("map-damaged");
    let release = map.edge.dir.join("release-2");
    renumbered(&release, 2);
    assert!(
        map.edge
            .import(&fixtures().join("complete"))
            .status
            .success()
    );
    let manifest = map.edge.root().join("releases/1/manifest.json");
    let mut body = fs::read(&manifest).unwrap();
    body[100] ^= 1;
    fs::write(&manifest, body).unwrap();
    for _ in 0..3 {
        let expected = (503, "release_damaged".to_owned());
        assert_eq!(map.refusal("GET", STATUS), expected);
    }
    // The reason is in the log, once for all requests.
    assert_eq!(map.log().matches("unusable").count(), 1);

    assert!(map.edge.import(&release).status.success());
    assert_eq!(map.status()["seq"], 2);

    map.edit("lab", "demo-compact-v1", "other-stream-v1");
    map.restart();
    let expected = (503, "release_foreign".to_owned());
    assert_eq!(map.refusal("GET", STATUS), expected);
}

#[test]
fn map_answers_while_a_release_is_installed() {
    let map = Map::start("map-import");
    assert!(
        map.edge
            .import(&fixtures().join("complete"))
            .status
            .success()
    );
    let mut last = 1;
    for seq in 2..=4 {
        let release = map.edge.dir.join(format!("release-{seq}"));
        renumbered(&release, seq);
        let mut import = map.edge.command(&release).spawn().unwrap();
        while import.try_wait().unwrap().is_none() {
            let shown = map.status()["seq"].as_u64().unwrap();
            assert!((last..=seq).contains(&shown), "{shown} after {last}");
            last = shown;
        }
        assert!(import.wait().unwrap().success());
        assert_eq!(map.status()["seq"], seq);
    }
}
