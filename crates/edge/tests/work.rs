//! The node outside of the test stand, by the time of the system.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{self, Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ala::domain::{Sha256Digest, UtcInstant};
use serde_json::Value;

use common::map::{Map, frame, keep_frame_in};
use common::text;

struct Server(Child);

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn command(map: &Map, service: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_weather-forecast-edge"));
    let config = map.edge.dir.join("config");
    command.arg(service).args(
        [
            "weather-forecast-project.yaml",
            "weather-forecast-edge.yaml",
        ]
        .map(|name| config.join(name)),
    );
    command
}

/// The settings of the repository with a state directory and an address of their own.
fn node(test: &str) -> Map {
    let map = Map::start(test);
    let own = |name: &str| map.edge.dir.join(name).to_str().unwrap().to_owned();
    map.edit("edge", "/var/lib/weather-forecast", &own("work"));
    map.edit(
        "edge",
        "/run/credentials/weather-forecast/edge.pem",
        &own("own.pem"),
    );
    map.edit(
        "edge",
        "/run/credentials/weather-forecast/edge.key",
        &own("key.pem"),
    );
    map.edit("edge", "/etc/weather-forecast/sync-ca.pem", &own("own.pem"));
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
    let (unset, set) = ("clock_synced_file: null", "clock_synced_file: /none");
    edit(unset, set);
    edit("127.0.0.1:9443", "10.0.0.2:9443");
    edit("valley.test", "valley.ala.kg");
    for service in ["run", "map"] {
        assert!(refusal(&map, service).contains("use shadow"), "{service}");
    }
    edit("mode: operational", "mode: shadow");
    edit(set, unset);
    edit("10.0.0.2:9443", "127.0.0.1:0");
    assert!(refusal(&map, "run").contains("sync.listen"));
    edit("127.0.0.1:0", "127.0.0.1:9443");

    edit("frames_enabled: false", "frames_enabled: true");
    for service in ["run", "map"] {
        let error = refusal(&map, service);
        assert!(error.contains("local.camera_url: is required"), "{error}");
    }
    edit(
        "camera_url: null",
        "camera_url: http://user:secret@127.0.0.1:1/",
    );
    let error = refusal(&map, "run");
    assert!(error.contains("local.camera_url") && error.contains("password"));
    assert!(!error.contains("secret"), "{error}");
    edit("user:secret@", "");
    assert!(!map.edge.dir.join("work").exists());

    let error = refusal(&map, "run");
    assert!(error.contains("own.pem"), "{error}");
}

/// The node has to be told its port beforehand. One that the kernel has given and got back
/// may go to another test at once, so this is below those that it gives by itself.
fn free_address() -> String {
    static TAKEN: AtomicUsize = AtomicUsize::new(0);
    let first = process::id() as usize * 8;
    let mut ports = (0..1000).map(|_| {
        let number = first + TAKEN.fetch_add(1, Ordering::SeqCst);
        format!("127.0.0.1:{}", 20_000 + number % 10_000)
    });
    ports.find(|one| TcpListener::bind(one).is_ok()).unwrap()
}

/// Gives the node a free port and a certificate and waits until it has started.
fn started(map: &Map) -> Server {
    let dir = &map.edge.dir;
    let address = free_address();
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

    let mut service = command(map, "run");
    service.stdout(Stdio::null());
    service.stderr(fs::File::create(dir.join("journal")).unwrap());
    let mut server = Server(service.spawn().unwrap());
    wait(map, &mut server, || {
        journal(map).contains(&format!("listening on {address}"))
    });
    server
}

fn journal(map: &Map) -> String {
    fs::read_to_string(map.edge.dir.join("journal")).unwrap()
}

fn wait(map: &Map, server: &mut Server, is_done: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_done() {
        let is_working = server.0.try_wait().unwrap().is_none();
        assert!(is_working, "{}", journal(map));
        let is_late = started.elapsed() > Duration::from_secs(20);
        assert!(!is_late, "{}", journal(map));
        thread::sleep(Duration::from_millis(50));
    }
}

/// A server that gives every client the same answer, or none at all, and counts them.
fn serve(answer: Option<&'static str>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap().to_string();
    let count = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&count);
    thread::spawn(move || {
        let mut silent = Vec::new();
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            counted.fetch_add(1, Ordering::SeqCst);
            let Some(body) = answer else {
                silent.push(stream);
                continue;
            };
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            while lines.next().is_some_and(|line| !line.unwrap().is_empty()) {}
            let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}", body.len());
            let _ = write!(stream, "{head}\r\n\r\n{body}");
        }
    });
    (address, count)
}

fn now() -> UtcInstant {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    UtcInstant::from_unix(i64::try_from(now.as_secs()).unwrap(), 0).unwrap()
}

#[test]
fn trouble_with_the_camera_does_not_stop_the_journal() {
    let now = now();
    // It is also the answer to the question about the frame, and that is not a JPEG.
    let description = format!(
        r#"{{"contract_version":1,"captured_at":"{now}","frame":"2026-12-31__22-10-01.jpg"}}"#
    );
    for (name, answer, problem) in [
        (
            "work-broken",
            Some(&*description.leak()),
            "camera: the frame is not a JPEG",
        ),
        ("work-silent", None, ""),
    ] {
        let map = node(name);
        let (station, readings) = serve(Some(r#"{"status":"error"}"#));
        let (camera, frames) = serve(answer);
        let (analyzer, analyses) = serve(None);
        map.edit("edge", "http://127.0.0.1:1", &format!("http://{station}"));
        map.edit("edge", "poll_s: 120", "poll_s: 1");
        map.edit("edge", "frames_enabled: false", "frames_enabled: true");
        let url = format!("camera_url: http://{camera}/latest.json");
        map.edit("edge", "camera_url: null", &url);
        let url = format!("analyzer_url: http://{analyzer}/");
        map.edit("edge", "analyzer_url: null", &url);
        let mut server = started(&map);
        wait(&map, &mut server, || {
            frames.load(Ordering::SeqCst) > 0 && journal(&map).contains(problem)
        });
        // Every question follows a reading that was written into the journal.
        let before = readings.load(Ordering::SeqCst);
        wait(&map, &mut server, || {
            readings.load(Ordering::SeqCst) > before + 2
        });
        let journal = journal(&map);
        assert!(journal.contains("journal: continues as"), "{journal}");
        assert!(!journal.contains("are not kept"), "{journal}");
        assert!(!journal.contains(&camera), "{journal}");
        assert!(!map.edge.dir.join("work/camera").exists());
        assert_eq!(analyses.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn nothing_is_trusted_until_the_clock_is_set() {
    let mut map = node("work-unset-clock");
    let file = map.edge.dir.join("synced");
    let set = format!("clock_synced_file: {}", file.display());
    map.edit("edge", "clock_synced_file: null", &set);
    let mut server = started(&map);
    assert!(journal(&map).contains("the clock is not set yet"));
    wait(&map, &mut server, || {
        journal(&map).contains("time is unknown")
    });

    let shown = command(&map, "map");
    map.run(shown);
    let state = |map: &Map| {
        let status = map.request("GET", "/map/v1/status");
        let status: Value = serde_json::from_str(&status.body).unwrap();
        status["state"].as_str().unwrap().to_owned()
    };
    assert_eq!(state(&map), "clock_unknown");

    // Neither of the two is started again.
    fs::write(&file, "").unwrap();
    wait(&map, &mut server, || {
        journal(&map).contains("clock is trusted again") && state(&map) == "empty"
    });
    fs::remove_file(&file).unwrap();
    assert_eq!(state(&map), "empty");
}

#[test]
fn node_and_map_work_by_the_real_clock() {
    let mut map = node("work-real");
    // An address alone does not switch the camera on.
    let (camera, frames) = serve(None);
    let url = format!("camera_url: http://{camera}/latest.json");
    map.edit("edge", "camera_url: null", &url);
    let mut server = started(&map);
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
    assert!(server.0.try_wait().unwrap().is_none(), "{}", journal(&map));
    assert_eq!(frames.load(Ordering::SeqCst), 0);
    assert!(!map.edge.dir.join("work/camera").exists());
}

/// The stand has no camera, so this is checked outside of it.
#[test]
fn camera_that_works_is_not_yet_shown_to_everybody() {
    let mut map = node("work-frames");
    map.edit("edge", "frames_enabled: false", "frames_enabled: true");
    let url = "camera_url: http://127.0.0.1:1/latest.json";
    map.edit("edge", "camera_url: null", url);
    keep_frame_in(&map.edge.dir.join("work"), &now().to_string(), "day");
    let picture = format!("/map/v1/camera/{}", Sha256Digest::of(&frame("day")));
    for (is_public, code) in [(false, 404), (true, 200)] {
        let shown = command(&map, "map");
        map.run(shown);
        let status = map.request("GET", "/map/v1/camera").body;
        let status: Value = serde_json::from_str(&status).unwrap();
        assert_eq!(status["enabled"], is_public);
        assert_eq!(status["frame"].is_object(), is_public, "{status}");
        assert_eq!(map.request("GET", &picture).code, code);
        if !is_public {
            map.edit("edge", "frames_public: false", "frames_public: true");
        }
    }
}
