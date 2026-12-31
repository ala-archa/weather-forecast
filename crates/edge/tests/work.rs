//! The node outside of the test stand, by the time of the system.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ala::domain::UtcInstant;
use serde_json::Value;

use common::map::Map;
use common::text;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(map: &Map, service: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_edge"));
    let config = map.edge.dir.join("config");
    command
        .arg(service)
        .args(["project.yaml", "edge.yaml"].map(|name| config.join(name)));
    command
}

/// The settings of the repository with a state directory and an address of their own.
fn node(test: &str) -> Map {
    let map = Map::start(test);
    let own = |name: &str| map.edge.dir.join(name).to_str().unwrap().to_owned();
    map.edit("edge", "/var/lib/ala", &own("work"));
    map.edit("edge", "/run/credentials/ala/edge.pem", &own("own.pem"));
    map.edit("edge", "/run/credentials/ala/edge.key", &own("key.pem"));
    map.edit("edge", "/etc/ala/sync-ca.pem", &own("own.pem"));
    // Nobody listens there, a real server of the hut must not be asked by the tests.
    map.edit("edge", "http://127.0.0.1:9090", "http://127.0.0.1:1");
    map
}

fn refusal(map: &Map, service: &str) -> String {
    let out = command(map, service).output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", text(&out));
    assert!(out.stdout.is_empty(), "{}", text(&out));
    String::from_utf8(out.stderr).unwrap()
}

#[test]
fn node_does_not_start_without_what_it_needs() {
    let map = node("work-refusals");
    let edit = |from: &str, to: &str| map.edit("edge", from, to);
    edit("mode: shadow", "mode: operational");
    edit("127.0.0.1:9443", "10.0.0.2:9443");
    edit("valley.test", "valley.ala.kg");
    for service in ["run", "map"] {
        assert!(refusal(&map, service).contains("use shadow"), "{service}");
    }
    edit("mode: operational", "mode: shadow");
    edit("10.0.0.2:9443", "127.0.0.1:0");
    assert!(refusal(&map, "run").contains("sync.listen"));
    edit("127.0.0.1:0", "127.0.0.1:9443");

    edit("frames_enabled: false", "frames_enabled: true");
    edit("camera_url: null", "camera_url: http://127.0.0.1:1/");
    for service in ["run", "map"] {
        assert!(refusal(&map, service).contains("camera is not supported"));
    }
    edit("frames_enabled: true", "frames_enabled: false");
    assert!(!map.edge.dir.join("work").exists());

    let error = refusal(&map, "run");
    assert!(error.contains("own.pem"), "{error}");
}

#[test]
fn node_and_map_work_by_the_real_clock() {
    let mut map = node("work-real");
    let dir = map.edge.dir.clone();
    // The kernel gives a free port, nobody else asks for it so soon.
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = free.local_addr().unwrap().to_string();
    drop(free);
    map.edit("edge", "127.0.0.1:9443", &address);
    let made = Command::new("openssl")
        .args(["req", "-x509", "-newkey", "ec", "-nodes", "-days", "2"])
        .args(["-pkeyopt", "ec_paramgen_curve:P-256"])
        .args(["-subj", "/CN=valley.test", "-keyout"])
        .arg(dir.join("key.pem"))
        .arg("-out")
        .arg(dir.join("own.pem"))
        .output()
        .unwrap();
    assert!(made.status.success(), "{}", text(&made));

    let mut service = command(&map, "run");
    service.stdout(Stdio::null());
    service.stderr(fs::File::create(dir.join("journal")).unwrap());
    let mut server = Server(service.spawn().unwrap());
    let journal = || fs::read_to_string(dir.join("journal")).unwrap();
    let started = Instant::now();
    while !journal().contains(&format!("listening on {address}")) {
        assert!(server.0.try_wait().unwrap().is_none(), "{}", journal());
        assert!(started.elapsed() < Duration::from_secs(20), "{}", journal());
        thread::sleep(Duration::from_millis(50));
    }
    // A second one must not work on the same state.
    let error = refusal(&map, "run");
    assert!(error.contains("lock"), "{error}");

    let shown = command(&map, "map");
    map.run(shown);
    let status = map.request("GET", "/map/v1/status");
    assert_eq!(status.code, 200, "{}", status.body);
    let status: Value = serde_json::from_str(&status.body).unwrap();
    assert_eq!(status["state"], "empty");
    let time: UtcInstant = status["now"].as_str().unwrap().parse().unwrap();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let late = i64::try_from(now.as_secs()).unwrap() - time.second().unix();
    assert!((-1..20).contains(&late), "{late}");
    assert!(server.0.try_wait().unwrap().is_none(), "{}", journal());
}
