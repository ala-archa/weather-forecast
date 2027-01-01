//! Every test builds a real stand, unprivileged user namespaces are required.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::mem::ManuallyDrop;
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use ala::config::{EDGE_HOST, load_valley};
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Level, Mode, Origin,
    Sha256Digest, SourceUnit, Statistic, SurfaceNode, Timing, UtcInstant, UtcSecond,
};
use ala::geo::Cell;
use ala::ingest::{Excerpt, IFS_ENSEMBLE, IFS_GRID};
use ala::store::{Catalog, Event, EventLog, OutingEntry, OutingLog, SnapshotStore};

#[path = "../../ala/tests/common/relief.rs"]
mod library;
#[path = "stand/rollback.rs"]
mod rollback;

use library::{Library, Parts, UNKNOWN};

const LAB: &str = env!("CARGO_BIN_EXE_weather-forecast-lab");
const SPEC: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0"
);
const REPOSITORY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");

/// The whole synthetic release.
fn complete() -> &'static str {
    lab::samples::release().unwrap().to_str().unwrap()
}

fn text(output: &Output) -> String {
    let (out, err) = (&output.stdout, &output.stderr);
    String::from_utf8_lossy(out).into_owned() + &String::from_utf8_lossy(err)
}

fn sh(script: &str) -> Output {
    Command::new("sh").args(["-c", script]).output().unwrap()
}

fn wait_until(what: &str, mut condition: impl FnMut() -> bool) {
    // The third repeated attempt of the courier comes after 14 s.
    let deadline = Instant::now() + Duration::from_secs(30);
    while !condition() {
        assert!(Instant::now() < deadline, "{what}");
        thread::sleep(Duration::from_millis(50));
    }
}

/// Program of the workspace, beside that of the stand.
fn program_of(node: &str) -> PathBuf {
    Path::new(LAB).with_file_name(format!("weather-forecast-{node}"))
}

/// Stand of one test, stopped even when the test fails.
struct Stand {
    dir: PathBuf,
}

impl Stand {
    fn prepared(test: &str) -> Self {
        for node in ["valley", "edge"] {
            let file = program_of(node);
            assert!(file.is_file(), "build the whole workspace first");
        }
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(test);
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        fs::create_dir_all(dir.join("config")).unwrap();
        for name in ["project", "valley", "edge", "lab"] {
            let text =
                fs::read_to_string(format!("{REPOSITORY}/config/weather-forecast-{name}.yaml"))
                    .unwrap();
            let text = text.replace("root: ../var/lab", "root: ../state");
            let text = text.replace("../geo/", &format!("{REPOSITORY}/geo/"));
            fs::write(
                dir.join(format!("config/weather-forecast-{name}.yaml")),
                text,
            )
            .unwrap();
        }
        // T17 and J22: the same scenarios with both experiments in the shadow.
        if std::env::var_os("LAB_SHADOW").is_some() {
            write_shadows(&dir);
        }
        let stand = Self {
            dir: dir.canonicalize().unwrap(),
        };
        stand.prepare();
        stand
    }

    fn prepare(&self) {
        let output = self.lab("prepare", &[SPEC]);
        assert!(output.status.success(), "{}", text(&output));
        // The server calculates no releases of its own unless a test asks for them.
        fs::remove_dir_all(self.state("models")).unwrap();
    }

    /// With the runs of a model, so that the server calculates releases, and a fast link.
    fn with_models(test: &str) -> Self {
        let stand = with_breaking_link(test);
        stand.configure(
            "lab",
            &[("fail_after_blocks: 7", "fail_after_blocks: 1000000")],
        );
        let output = stand.lab("prepare", &[SPEC]);
        assert!(output.status.success(), "{}", text(&output));
        stand
    }

    fn advance(&self, hours: u32) {
        let output = self.lab("advance", &[&(hours * 3600).to_string()]);
        assert!(output.status.success(), "{}", text(&output));
    }

    fn valley(&self, state: &str) {
        let output = self.lab("valley", &[state]);
        assert!(output.status.success(), "{}", text(&output));
        wait_until("the valley server is switched", || {
            self.processes("valley", "run").is_empty() == (state == "off")
        });
    }

    /// Waits for a line of the valley server.
    fn wait_for(&self, line: &str) {
        let deadline = Instant::now() + Duration::from_secs(120);
        while !self.log("valley").contains(line) {
            assert!(Instant::now() < deadline, "{line}: {}", self.log("valley"));
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Manifest of a release as the valley server has it.
    fn issued(&self, seq: u64) -> serde_json::Value {
        self.issued_at("valley/outbox", seq)
    }

    fn issued_at(&self, outbox: &str, seq: u64) -> serde_json::Value {
        let path = format!("{outbox}/releases/{seq}/manifest.json");
        serde_json::from_slice(&fs::read(self.state(&path)).unwrap()).unwrap()
    }

    /// Program of the build that this stand runs, usually that of the workspace.
    fn program(&self, name: &str) -> PathBuf {
        let own = self
            .dir
            .join("bin")
            .join(format!("weather-forecast-{name}"));
        if own.exists() { own } else { program_of(name) }
    }

    fn lab(&self, command: &str, args: &[&str]) -> Output {
        Command::new(self.program("lab"))
            .arg(command)
            .arg(self.dir.join("config"))
            .args(args)
            .output()
            .unwrap()
    }

    fn up(&self) {
        let output = self.lab("up", &[]);
        if !output.status.success() {
            // The directory with the logs goes away together with the stand.
            let log = |name| fs::read_to_string(self.state(&format!("logs/{name}.log")));
            panic!("{}\n{:?}\n{:?}", text(&output), log("valley"), log("edge"));
        }
    }

    fn down(&self) {
        let output = self.lab("down", &[]);
        assert!(output.status.success(), "{}", text(&output));
    }

    fn is_running(&self) -> bool {
        text(&self.lab("status", &[])).starts_with("running")
    }

    fn state(&self, path: &str) -> PathBuf {
        self.dir.join("state").join(path)
    }

    fn log(&self, name: &str) -> String {
        fs::read_to_string(self.state(&format!("logs/{name}.log"))).unwrap()
    }

    /// Processes of this stand that run the given program and command.
    fn processes(&self, program: &str, command: &str) -> Vec<u32> {
        let config = self.dir.join("config");
        let config = config.to_str().unwrap();
        fs::read_dir("/proc")
            .unwrap()
            .filter_map(|entry| entry.unwrap().file_name().to_str()?.parse().ok())
            .filter(|pid| {
                let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
                let line = String::from_utf8_lossy(&line);
                let mut args = line.split('\0');
                args.next().is_some_and(|name| name.ends_with(program))
                    && args.any(|arg| arg == command)
                    && line.contains(config)
            })
            .collect()
    }

    fn process(&self, program: &str, command: &str) -> u32 {
        let found = self.processes(program, command);
        assert_eq!(found.len(), 1, "{program} {command}: {found:?}");
        found[0]
    }

    fn import(&self, release: &str) {
        self.import_to("edge", release);
    }

    /// Changes the configuration of the stopped stand.
    fn configure(&self, name: &str, changes: &[(&str, &str)]) {
        let file = self
            .dir
            .join(format!("config/weather-forecast-{name}.yaml"));
        let mut text = fs::read_to_string(&file).unwrap();
        for (old, new) in changes {
            assert_eq!(text.matches(old).count(), 1, "{old}");
            text = text.replace(old, new);
        }
        fs::write(file, text).unwrap();
    }

    fn link(&self, state: &str) {
        let output = self.lab("link", &[state]);
        assert!(output.status.success(), "{}", text(&output));
    }

    /// Gives the stopped valley server a release of the current hour. One of its objects
    /// has eight blocks. The size is that of all objects.
    fn publish(&self, seq: u64) -> u64 {
        let source = complete();
        let dir = self.dir.join(format!("release-{seq}"));
        fs::create_dir(&dir).unwrap();
        let manifest = fs::read(format!("{source}/manifest.json")).unwrap();
        let mut manifest: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
        let status = text(&self.lab("status", &[]));
        let now = status.split_once("stand time ").unwrap().1.trim();
        let hour = format!("{}:00:00Z", &now[..13]);
        manifest["seq"] = seq.into();
        manifest["anchor"] = hour.clone().into();
        manifest["cutoff"] = hour.into();
        manifest["generated"] = now.into();
        let mut bytes = 0;
        for object in manifest["objects"].as_array_mut().unwrap() {
            let name = format!("{}.zst", object["id"].as_str().unwrap());
            let file = dir.join(&name);
            if name == "h003.zst" {
                let packed = fs::read(format!("{source}/{name}")).unwrap();
                let plain = without_compression(object, &packed);
                object["bytes"] = plain.len().into();
                object["sha256"] = ala::domain::Sha256Digest::of(&plain).to_string().into();
                fs::write(file, plain).unwrap();
            } else {
                std::os::unix::fs::symlink(format!("{source}/{name}"), file).unwrap();
            }
            bytes += object["bytes"].as_u64().unwrap();
        }
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        self.import_to("valley", dir.to_str().unwrap());
        bytes
    }

    fn import_to(&self, node: &str, release: &str) {
        let config = self.dir.join("config");
        let output = Command::new(program_of(node))
            .args(["import", "--lab"])
            .args(
                ["lab", "project", node]
                    .map(|name| config.join(format!("weather-forecast-{name}.yaml"))),
            )
            .arg(release)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", text(&output));
    }

    /// Whole answer of the map inside of the stand.
    fn answer(&self, path: &str) -> String {
        let (supervisor, map) = (
            self.process("lab", "supervise"),
            self.process("edge", "map"),
        );
        text(&ask_map(supervisor, map, path))
    }

    /// JSON of a successful answer.
    fn fetch(&self, path: &str) -> serde_json::Value {
        let answer = self.answer(path);
        assert!(answer.starts_with("HTTP/1.1 200 OK\r\n"), "{answer}");
        let body = answer.split_once("\r\n\r\n").unwrap().1;
        serde_json::from_str(body).unwrap()
    }

    /// Public status as a browser in the hut sees it: state, number, first hour, hours.
    fn status(&self) -> (String, Option<u64>, u64, u64) {
        let status = self.fetch("/map/v1/status");
        (
            status["state"].as_str().unwrap().to_owned(),
            status["seq"].as_u64(),
            status["first_offset"].as_u64().unwrap(),
            status["usable_hours"].as_u64().unwrap(),
        )
    }

    /// Moves only the wall clock, as someone who sets the time by hand.
    fn set_clock_back(&self, seconds: i64) {
        let clock = self.state("clock.json");
        let mut time: serde_json::Value =
            serde_json::from_slice(&fs::read(&clock).unwrap()).unwrap();
        time["offset_s"] = (time["offset_s"].as_i64().unwrap() - seconds).into();
        fs::write(clock.with_extension("new"), time.to_string()).unwrap();
        fs::rename(clock.with_extension("new"), &clock).unwrap();
    }

    fn snapshots(&self) -> Vec<(String, Vec<u8>)> {
        let mut files: Vec<_> = fs::read_dir(self.state("valley/snapshots"))
            .unwrap()
            .map(|entry| entry.unwrap())
            .map(|entry| {
                let name = entry.file_name().into_string().unwrap();
                (name, fs::read(entry.path()).unwrap())
            })
            .filter(|(name, _)| !name.starts_with('.'))
            .collect();
        files.sort();
        files
    }
}

/// The same hour in a valid frame that is not compressed.
fn without_compression(entry: &serde_json::Value, packed: &[u8]) -> Vec<u8> {
    let entry: ala::wire::ObjectEntry = serde_json::from_value(entry.clone()).unwrap();
    let ala::wire::Object::Hour(hour) = entry.unpack(packed).unwrap() else {
        panic!("not an hour");
    };
    let raw = hour.as_bytes();
    let mut frame = vec![0x28, 0xb5, 0x2f, 0xfd, 0xa0];
    frame.extend(u32::try_from(raw.len()).unwrap().to_le_bytes());
    let mut parts = raw.chunks(1 << 17).peekable();
    while let Some(part) = parts.next() {
        let last = u32::from(parts.peek().is_none());
        let header = last | u32::try_from(part.len()).unwrap() << 3;
        frame.extend(&header.to_le_bytes()[..3]);
        frame.extend(part);
    }
    frame
}

impl Drop for Stand {
    fn drop(&mut self) {
        self.lab("down", &[]);
    }
}

fn namespace(pid: u32, kind: &str) -> PathBuf {
    fs::read_link(format!("/proc/{pid}/ns/{kind}")).unwrap()
}

/// Runs a command of the stand in the network of a running node.
fn in_place_of(supervisor: u32, node: u32, command: &str) -> Output {
    sh(&format!(
        "exec {} '{LAB}' {command}",
        entering(supervisor, node)
    ))
}

fn ask_map(supervisor: u32, map: u32, path: &str) -> Output {
    in_place_of(supervisor, map, &format!("fetch 127.0.0.1:9080 '{path}'"))
}

/// Address where a browser reaches the public port of the map. While the node is off
/// nobody answers there.
fn outside(stand: &Stand) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let dir = stand.dir.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let dir = dir.clone();
            thread::spawn(move || pass(&dir, stream.unwrap()));
        }
    });
    origin
}

fn pass(dir: &Path, mut stream: TcpStream) {
    let mut request = String::new();
    // A browser opens connections in advance and may use none of them.
    if BufReader::new(&stream).read_line(&mut request).is_err() {
        return;
    }
    let Some(path) = request
        .strip_prefix("GET ")
        .and_then(|rest| rest.split(' ').next())
    else {
        return;
    };
    // It does not own the stand, so it must not stop it.
    let stand = ManuallyDrop::new(Stand {
        dir: dir.to_path_buf(),
    });
    let of = |program, command| stand.processes(program, command);
    if let ([supervisor], [map]) = (&of("lab", "supervise")[..], &of("edge", "map")[..]) {
        let answer = ask_map(*supervisor, *map, path);
        if answer.status.success() {
            let _ = stream.write_all(&answer.stdout);
        }
    }
}

/// Beginning of a shell command that has to run in the place of a node.
fn entering(supervisor: u32, node: u32) -> String {
    format!(
        "nsenter --preserve-credentials --user=/proc/{supervisor}/ns/user \
         --pid=/proc/{supervisor}/ns/pid \
         --net=/proc/{node}/ns/net --mount=/proc/{node}/ns/mnt \
         \"$(readlink -f \"$(command -v unshare)\")\" --user --map-user 1000"
    )
}

#[test]
fn two_isolated_processes_with_their_own_directories() {
    let stand = Stand::prepared("isolated");
    stand.up();
    let (valley, edge) = (stand.process("valley", "run"), stand.process("edge", "run"));

    let networks: HashSet<_> = [valley, edge, std::process::id()]
        .map(|pid| namespace(pid, "net"))
        .into();
    assert_eq!(networks.len(), 3);
    assert!(stand.state("valley/lock").is_file() && stand.state("edge/lock").is_file());
    assert!(stand.state("valley/snapshots").is_dir() && !stand.state("edge/snapshots").exists());

    // Repeat the check from the network of the running node. The host listens on its
    // loopback, and the test itself can reach it.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let host = listener.local_addr().unwrap();
    assert!(std::net::TcpStream::connect(host).is_ok());
    let supervisor = stand.process("lab", "supervise");
    for (node, peer) in [(valley, "10.77.0.2:9"), (edge, "10.77.0.1:9")] {
        let output = in_place_of(supervisor, node, &format!("probe {peer} {host}"));
        assert!(output.status.success(), "{}", text(&output));
    }

    let limits = fs::read_to_string(format!("/proc/{edge}/limits")).unwrap();
    let data = limits.lines().find(|line| line.starts_with("Max data"));
    assert!(data.unwrap().contains(&(512_u64 << 20).to_string()));
    let environment = fs::read(format!("/proc/{valley}/environ")).unwrap();
    assert!(environment.is_empty());
}

#[test]
fn probe_finds_a_broken_isolation() {
    // Not in the directory for test files: a socket path has to be short.
    let dir = std::env::temp_dir().join(format!("ala-probe-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let _socket = UnixListener::bind(dir.join("socket")).unwrap();
    let shown = dir.display();
    let base = "ip link set lo up";
    let route = "ip link add eth0 type dummy && ip addr add 10.77.0.1/30 dev eth0 \
                 && ip link set eth0 up && ip route add default dev eth0";
    let device = "ip link add other type dummy";
    let mount = format!("mount --bind '{shown}' /run");
    for (setup, expected) in [
        (route, "IPv4 route outside"),
        (device, "unexpected network device other"),
        (&mount, "socket of the host /run/socket is visible"),
        ("true", "the process has privileges"),
    ] {
        let script = format!("{base} && {setup} && exec '{LAB}' probe 127.0.0.1:9");
        let output = Command::new("unshare")
            .args(["-rnm", "sh", "-c", &script])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1), "{setup}");
        assert!(text(&output).contains(expected), "{}", text(&output));
    }
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn passed_hour_gives_one_snapshot_and_a_restart_keeps_it() {
    let stand = Stand::prepared("hours");
    stand.up();
    wait_until("first snapshot", || stand.snapshots().len() == 1);
    assert_eq!(stand.snapshots()[0].0, "20260101T00Z.json");

    // Data came after the first hour was closed.
    wait_until("inputs", || stand.log("valley").contains("inputs: 97 new"));
    let first = String::from_utf8(stand.snapshots()[0].1.clone()).unwrap();
    assert!(first.contains("\"inputs\": []"));

    assert!(stand.lab("advance", &["3600"]).status.success());
    // The server writes to its log after it has saved the snapshot.
    wait_until("second snapshot", || {
        stand.log("valley").matches("Z closed\n").count() == 2
    });
    let before = stand.snapshots();
    assert_eq!(before[1].0, "20260101T01Z.json");
    let content = String::from_utf8(before[1].1.clone()).unwrap();
    assert!(content.contains("synthetic-v1"));
    assert_eq!(content.matches("demo-nwp").count(), 97);

    // Without the models the forecast of the hut has only gaps.
    wait_until("forecasts of the hut", || {
        let log = stand.log("valley");
        log.matches("forecast of the hut for ").count() == 2 && log.contains("Z: 0 hours")
    });

    assert!(stand.log("edge").contains("there is no release yet"));
    stand.down();
    assert!(!stand.is_running());
    stand.import(complete());
    // Without the events only the reports suffer.
    for name in ["events.db-wal", "events.db-shm"] {
        let _ = fs::remove_file(stand.state("valley/events").join(name));
    }
    fs::write(stand.state("valley/events/events.db"), "damaged").unwrap();
    for name in ["forecasts.db-wal", "forecasts.db-shm"] {
        let _ = fs::remove_file(stand.state("valley/forecasts").join(name));
    }
    fs::write(stand.state("valley/forecasts/forecasts.db"), "damaged").unwrap();
    stand.prepare();
    stand.up();
    let release = "release 1 of 2026-01-01T00:00:00Z is active";
    assert!(stand.log("edge").contains(release));
    // Longer than the period of the node, so it has looked at the clock again.
    thread::sleep(Duration::from_millis(1200));
    assert_eq!(stand.snapshots(), before);
    assert!(!stand.log("valley").contains("time is unknown"));
    assert_eq!(stand.log("valley").matches("Z closed\n").count(), 2);
    assert!(stand.log("valley").contains("reports will have a gap"));
    assert!(stand.log("valley").contains("no forecast of the hut for "));
    assert!(stand.lab("advance", &["3600"]).status.success());
    wait_until("third hour", || {
        stand.log("valley").matches("Z closed\n").count() == 3
    });
    stand.down();
    // A damaged snapshot is of no use for the reports, but the server still starts.
    let last = stand
        .state("valley/snapshots")
        .join(&stand.snapshots()[2].0);
    fs::write(last, "damaged").unwrap();
    stand.up();
    wait_until("the damage is told", || {
        stand.log("valley").contains("the last snapshot: ")
    });
    assert!(stand.lab("advance", &["3600"]).status.success());
    wait_until("fourth hour", || {
        stand.log("valley").matches("Z closed\n").count() == 4
    });
}

/// T01 and J09: the two experiments are independent, and neither changes what is published,
/// whatever its mode is and even with a mistake in its file.
#[test]
fn experiments_do_not_depend_on_each_other() {
    let stand = with_breaking_link("window-eval");
    // The breaks have tests of their own, here they would only take time.
    let whole = "fail_after_blocks: 1000000";
    stand.configure("lab", &[("fail_after_blocks: 7", whole)]);
    let example = |name: &str| fs::read_to_string(format!("{REPOSITORY}/config/{name}")).unwrap();
    let shadow = |text: &str| text.replace("mode: \"off\"", "mode: shadow");
    let publish = |text: &str| text.replace("mode: \"off\"", "mode: publish");
    let (temperature, window) = (
        example("weather-forecast-temp-eval.yaml"),
        example("weather-forecast-window-eval.yaml"),
    );
    // As it stays on a server after an update.
    let former = shadow(&window)
        .replace("\"window-w1-hut\"", "\"window-w1\"")
        .replace("max_cold_c: -20", "max_cold_c: -10");
    let refused = "is off: ";
    let (off, on) = ("is off\n", "is in shadow, ");
    let mut before = None;
    let states = [
        (temperature.clone(), off, window.clone(), off),
        (shadow(&temperature), on, window.clone(), off),
        (temperature.clone(), off, shadow(&window), on),
        (shadow(&temperature), on, shadow(&window), on),
        (publish(&temperature), refused, former, refused),
    ];
    let mut seq = 0;
    let mut is_evaluated = false;
    for (temperature, its_state, window, state) in states {
        fs::write(
            stand.dir.join("config/weather-forecast-temp-eval.yaml"),
            temperature,
        )
        .unwrap();
        fs::write(
            stand.dir.join("config/weather-forecast-window-eval.yaml"),
            window,
        )
        .unwrap();
        // A delivery takes most of the time, the first and the last state are enough.
        if seq == 0 || state == refused {
            seq += 1;
            stand.publish(seq);
        }
        stand.up();
        wait_for_active(&stand, seq);
        let log = stand.log("valley");
        for (name, state) in [("temperature", its_state), ("window", state)] {
            let (_, report) = log.rsplit_once(&format!("{name} evaluation ")).unwrap();
            assert!(report.starts_with(state), "{seq}: {name} {report}");
            let (line, _) = report.split_once('\n').unwrap();
            if name == "window" && state == refused {
                assert!(
                    line.contains("must be window-w1-hut, got window-w1"),
                    "{line}"
                );
                assert!(line.contains("max_cold_c"), "{line}");
            } else if name == "window" && state == on {
                assert!(line.contains("events w15-c20-hut-1, "), "{line}");
            }
        }
        // Only the evaluation in shadow calculates anything.
        let candidates = || {
            stand
                .log("valley")
                .contains("valley: candidates of the temperature for ")
        };
        is_evaluated |= its_state == on;
        if is_evaluated {
            wait_until("candidates", candidates);
        }
        assert_eq!(candidates(), is_evaluated);
        let point = format!("/map/v1/releases/{seq}/point?col=59&row=51&first=0&count=72");
        let after = (stand.fetch(&point)["series"].clone(), stand.snapshots());
        assert_eq!(before.get_or_insert_with(|| after.clone()), &after);
        stand.down();
    }
}

/// Scenarios A01 and A13 of the specification.
#[test]
fn map_is_empty_first_and_then_shows_only_real_hours() {
    let stand = Stand::prepared("status");
    stand.up();
    assert_eq!(stand.status(), ("empty".to_owned(), None, 0, 0));
    stand.down();
    stand.import(complete());
    stand.up();
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(1), 0, 72));
    let point = stand.fetch("/map/v1/releases/1/point?col=59&row=51&first=0&count=72");
    assert_eq!(point["series"].as_array().unwrap().len(), 72);
    assert!(point["z_m"].is_i64());
    assert_eq!(stand.fetch("/map/v1/releases/1")["grid"]["cols"], 235);
    let layer = stand.answer("/map/v1/releases/1/layers/71/t2");
    assert!(layer.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(layer.contains("content-length: 110450\r\n"));
    for (hours, state, first, usable) in [
        (3, "aging", 3, 72),
        (9, "stale", 12, 72),
        (1, "stale", 13, 71),
        (71, "expired", 84, 0),
    ] {
        let seconds = (hours * 3600).to_string();
        assert!(stand.lab("advance", &[&seconds]).status.success());
        let expected = (state.to_owned(), Some(1), first, usable);
        assert_eq!(stand.status(), expected);
    }
    // Another process reads the state, but only the node itself owns it.
    assert!(!stand.log("map").contains("lock"));
}

/// Adds a file to the inputs, the index is replaced in one step.
fn add_input(stand: &Stand, key: &str, content: &str) {
    let name = format!("{key}.json");
    fs::write(stand.state("inputs").join(&name), content).unwrap();
    edit_index(stand, |text| {
        let item = format!(
            "\"items\": [{{\"source\": \"test\", \"key\": \"{key}\", \"file\": \"{name}\"}},"
        );
        text.replacen("\"items\": [", &item, 1)
    });
}

fn edit_index(stand: &Stand, edit: impl Fn(&str) -> String) {
    let index = stand.state("inputs/index.json");
    let text = fs::read_to_string(&index).unwrap();
    let changed = edit(&text);
    assert_ne!(changed, text);
    fs::write(index.with_extension("new"), changed).unwrap();
    fs::rename(index.with_extension("new"), index).unwrap();
}

#[test]
fn late_and_damaged_inputs_do_not_harm() {
    let stand = Stand::prepared("inputs");
    stand.up();
    wait_until("inputs", || stand.log("valley").contains("inputs: 97 new"));
    let before = stand.snapshots();
    let good = fs::read_to_string(stand.state("inputs/h001.json")).unwrap();

    add_input(&stand, "damaged", &good[..good.len() / 2]);
    let future = good
        .replace("2025-12-31T", "2026-01-05T")
        .replace("2026-01-01T", "2026-01-06T");
    add_input(&stand, "future", &future);
    add_input(&stand, "late", &good);
    wait_until("all problems", || {
        let log = stand.log("valley");
        log.contains("test damaged rejected: cannot decode")
            && log.contains("test future rejected: run 2026-01-05T18:00:00Z is in the future")
            && log.contains("1 new, ")
    });
    fs::write(stand.state("inputs/index.json"), "{").unwrap();
    wait_until("broken index", || {
        stand.log("valley").contains("inputs are not available")
    });
    assert_eq!(stand.snapshots(), before);

    assert!(stand.lab("advance", &["3600"]).status.success());
    wait_until("second snapshot", || stand.snapshots().len() == 2);
    let next = String::from_utf8(stand.snapshots()[1].1.clone()).unwrap();
    assert!(next.contains("\"key\": \"late\""));
    assert!(!next.contains("damaged") && !next.contains("\"key\": \"future\""));
    assert_eq!(stand.snapshots()[0], before[0]);
    assert_eq!(stand.log("valley").matches("not available").count(), 1);
}

#[test]
fn corrections_and_withdrawals_reach_the_snapshot() {
    let stand = Stand::prepared("revisions");
    let file = |hour: u32| fs::read_to_string(stand.state(&format!("inputs/h{hour:03}.json")));
    let (old, new) = (file(1).unwrap(), file(2).unwrap());
    for key in ["fixed", "withdrawn", "doubtful"] {
        add_input(&stand, key, &old);
    }
    let plain = |key: &str| format!("\"key\": \"{key}\", ");
    let stated = |key: &str, state: &str| format!("\"key\": \"{key}\", {state}, ");
    edit_index(&stand, |text| {
        text.replace(&plain("doubtful"), &stated("doubtful", "\"version\": 5"))
    });
    stand.up();
    wait_until("inputs", || stand.log("valley").contains("inputs: 100 new"));

    fs::write(stand.state("inputs/fixed.json"), &new).unwrap();
    // The same version with other contents.
    fs::write(stand.state("inputs/doubtful.json"), &new).unwrap();
    edit_index(&stand, |text| {
        let state = stated("withdrawn", "\"quality\": \"suspect\"");
        text.replace(&plain("withdrawn"), &state)
    });
    wait_until("changes", || {
        let log = stand.log("valley");
        log.contains("test doubtful conflict: contradicts a known version")
            && log.contains("inputs: 2 new, 97 repeated, 0 rejected, 1 in conflict")
    });
    // The good message once more.
    edit_index(&stand, |text| {
        text.replace(", \"quality\": \"suspect\"", "")
    });
    wait_until("repeat", || {
        stand.log("valley").contains("inputs: 0 new, 99 repeated")
    });

    assert!(stand.lab("advance", &["3600"]).status.success());
    wait_until("second snapshot", || stand.snapshots().len() == 2);
    let snapshot: serde_json::Value = serde_json::from_slice(&stand.snapshots()[1].1).unwrap();
    let revisions = |list: &str| -> Vec<(String, u64, String)> {
        let items = snapshot[list].as_array().unwrap().iter();
        items
            .filter(|item| item["source"] == "test")
            .map(|item| {
                let key = item["key"].as_str().unwrap().to_owned();
                let reason = item["reason"].as_str().unwrap_or_default().to_owned();
                (key, item["revision"].as_u64().unwrap(), reason)
            })
            .collect()
    };
    let entry = |key: &str, revision, reason: &str| (key.to_owned(), revision, reason.to_owned());
    assert_eq!(
        revisions("inputs"),
        [entry("doubtful", 1, ""), entry("fixed", 2, "")]
    );
    assert_eq!(
        revisions("excluded"),
        [
            entry("fixed", 1, "superseded"),
            entry("withdrawn", 1, "superseded"),
            entry("withdrawn", 2, "suspect"),
        ]
    );
}

#[test]
fn state_of_another_mode_is_refused() {
    let stand = Stand::prepared("owner");
    fs::create_dir_all(stand.state("valley")).unwrap();
    let owner = r#"{"node":"valley","mode":"operational","stream":"demo-area7-v1"}"#;
    fs::write(stand.state("valley/owner.json"), owner).unwrap();
    assert_eq!(stand.lab("up", &[]).status.code(), Some(1));
    assert!(
        stand
            .log("valley")
            .contains("belongs to operational valley")
    );
    assert!(!stand.state("valley/snapshots").exists());
}

#[test]
fn fixtures_are_read_on_a_clean_stand() {
    let stand = Stand::prepared("samples");
    let output = stand.lab("fixtures", &[]);
    assert!(output.status.success(), "{}", text(&output));
    assert_eq!(text(&output), "25 fixtures are intact, 7 fields match\n");
    let file = stand.state("fixtures/aifs072.grib2");
    fs::write(&file, &fs::read(&file).unwrap()[1..]).unwrap();
    let output = stand.lab("fixtures", &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output).contains("aifs072.grib2 is changed"));
}

#[test]
fn state_belongs_to_one_process() {
    let stand = Stand::prepared("single");
    // Nothing to stop yet.
    stand.down();
    stand.up();
    let valley = stand.process("valley", "run");
    let again = stand.lab("up", &[]);
    assert!(again.status.success() && text(&again).contains("already running"));
    assert_eq!(stand.process("valley", "run"), valley);

    let config = stand.dir.join("config");
    for node in ["valley", "edge"] {
        let output = Command::new(program_of(node))
            .args(["run", "--lab"])
            .arg(config.join("weather-forecast-lab.yaml"))
            .arg(config.join("weather-forecast-project.yaml"))
            .arg(config.join(format!("weather-forecast-{node}.yaml")))
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(1));
        assert!(text(&output).contains("held by another process"));
    }
    let output = stand.lab("prepare", &[SPEC]);
    assert!(text(&output).contains("stop the stand first"));
    stand.down();
    assert!(stand.processes("valley", "run").is_empty());
}

#[test]
fn nothing_survives_a_failure() {
    let stand = Stand::prepared("failure");
    // A node, the first process of the stand and its parent on the host.
    for (program, command) in [
        ("edge", "run"),
        ("edge", "map"),
        ("lab", "supervise"),
        ("unshare", "supervise"),
    ] {
        stand.up();
        let victim = stand.process(program, command);
        assert!(sh(&format!("kill -9 {victim}")).status.success());
        wait_until(program, || {
            !stand.is_running()
                && stand.processes("valley", "run").is_empty()
                && stand.processes("edge", "run").is_empty()
                && stand.processes("edge", "map").is_empty()
        });
    }
    for name in ["edge", "map"] {
        let message = format!("{name} ended unexpectedly");
        assert!(stand.log("stand").contains(&message));
    }
}

#[test]
fn stand_does_not_start_without_valid_certificates() {
    let stand = Stand::prepared("certificates");
    let certificate = stand.state("pki/edge.pem");
    let output = sh(&format!(
        "openssl req -x509 -newkey rsa:2048 -nodes -subj /CN=x -keyout /dev/null \
         -not_before 20250101000000Z -not_after 20250102000000Z -out '{}'",
        certificate.display()
    ));
    assert!(output.status.success(), "{}", text(&output));
    let output = stand.lab("up", &[]);
    assert_eq!(output.status.code(), Some(1));
    assert!(text(&output).contains("edge.pem") && text(&output).contains("lab-prepare"));
    assert!(!stand.is_running());

    stand.prepare();
    stand.up();
}

#[test]
fn unsupported_arguments_are_rejected() {
    for args in [&[][..], &["up"], &["advance", "config", "-1"], &["reset"]] {
        let output = Command::new(LAB).args(args).output().unwrap();
        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert!(text(&output).starts_with("Usage: weather-forecast-lab"));
    }
}

/// What the valley server gets from the private listener with the given certificate.
fn private_request(stand: &Stand, identity: &str, more: &str, request: &str) -> String {
    private_exchange(stand, identity, more, request, b"")
}

/// Code and JSON of an answer to the valley server.
fn private_call(stand: &Stand, request: &str, body: &[u8]) -> (u16, serde_json::Value) {
    let answer = private_exchange(stand, "valley", CHECKED, request, body);
    let answer = answer.split_once("HTTP/1.1 ").expect(&answer).1;
    let code = answer[..3].parse().unwrap();
    if code == 204 {
        return (code, serde_json::Value::Null);
    }
    let body = answer.split_once("\r\n\r\n").unwrap().1;
    // The client writes its own messages after the body.
    let mut values = serde_json::Deserializer::from_str(body).into_iter();
    (code, values.next().unwrap().unwrap())
}

fn private_exchange(
    stand: &Stand,
    identity: &str,
    more: &str,
    request: &str,
    body: &[u8],
) -> String {
    let message = stand.dir.join("request");
    let head = format!(
        "{request} HTTP/1.1\r\nHost: edge.test\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
        body.len()
    );
    fs::write(&message, [head.as_bytes(), body].concat()).unwrap();
    let (supervisor, valley) = (
        stand.process("lab", "supervise"),
        stand.process("valley", "run"),
    );
    let pki = stand.state("pki");
    let pki = pki.display();
    let identity = match identity {
        "" => String::new(),
        name => format!("-cert '{pki}/{name}.pem' -key '{pki}/{name}.key'"),
    };
    // The host lives in another time than the stand.
    let now = fs::read(stand.state("clock.json")).unwrap();
    let now: serde_json::Value = serde_json::from_slice(&now).unwrap();
    let host = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap();
    let now = i64::try_from(host.as_secs()).unwrap()
        + now["offset_s"].as_i64().unwrap()
        + now["advanced_s"].as_i64().unwrap();
    text(&sh(&format!(
        "cat '{}' | {} \"$(readlink -f \"$(command -v openssl)\")\" s_client -connect 10.77.0.2:9443 \
         -servername edge.test -verify_hostname edge.test -attime {now} \
         -CAfile '{pki}/test-ca.pem' -ign_eof -nocommands {identity} {more} 2>&1",
        message.display(),
        entering(supervisor, valley)
    )))
}

/// The client refuses the node as well, when its certificate is not good.
const CHECKED: &str = "-verify_return_error";
const PRIVATE_STATUS: &str = "GET /sync/v1/status";

#[test]
fn only_the_valley_server_reaches_the_private_listener() {
    let stand = Stand::prepared("private");
    stand.up();
    let answer = private_request(&stand, "valley", CHECKED, PRIVATE_STATUS);
    assert!(answer.contains("HTTP/1.1 200 OK"), "{answer}");
    assert!(answer.contains("TLSv1.3") && answer.contains("Verify return code: 0 (ok)"));
    // A resumed session would skip the check of the certificate.
    assert!(!answer.contains("New Session Ticket"), "{answer}");
    let (code, status) = private_call(&stand, PRIVATE_STATUS, b"");
    assert_eq!(code, 200);
    assert!(status["free_bytes"].as_u64().unwrap() > 0);
    let mut fields = status.as_object().unwrap().clone();
    fields.remove("free_bytes");
    let expected = serde_json::json!({
        "stream": "demo-area7-v1", "high_water": 0, "active": 0, "pending": 0, "clock_ok": true
    });
    assert_eq!(serde_json::Value::Object(fields), expected);

    for (identity, more, reason) in [
        ("", "", "certificate required"),
        ("stranger", "", "bad certificate"),
        // Its authority has the same name as ours, only the signature tells them apart.
        ("foreign", "", "decrypt error"),
        ("expired", "", "certificate expired"),
        ("edge", "", "unsupported certificate"),
        ("valley", "-tls1_2", "protocol version"),
    ] {
        let answer = private_request(&stand, identity, more, PRIVATE_STATUS);
        assert!(!answer.contains("HTTP/1.1"), "{identity}{more}: {answer}");
        assert!(
            answer.contains(&format!("alert {reason}")),
            "{identity}{more}: {answer}"
        );
    }
    // The first refusal is explained, the others only counted for a while.
    let log = stand.log("edge");
    assert_eq!(log.matches("client refused").count(), 1, "{log}");
    assert!(log.contains("peer sent no certificates"), "{log}");
    assert!(log.contains("own certificate is not valid in 30 days"));
    assert!(log.contains("certificate of the client ends in 30 days"));

    // Neither listener does the work of the other.
    let answer = private_request(&stand, "valley", "", "GET /map/v1/status");
    assert!(answer.contains("HTTP/1.1 404"), "{answer}");
    let answer = private_request(&stand, "valley", "", "PUT /sync/v1/status");
    assert!(answer.contains("HTTP/1.1 405"), "{answer}");
    assert!(stand.answer("/sync/v1/status").starts_with("HTTP/1.1 404"));
    let (supervisor, valley) = (
        stand.process("lab", "supervise"),
        stand.process("valley", "run"),
    );
    let outside = in_place_of(supervisor, valley, "fetch 10.77.0.2:9080 /map/v1/status");
    assert!(!outside.status.success(), "{}", text(&outside));
}

#[test]
fn certificates_follow_the_time_of_the_stand() {
    let stand = Stand::prepared("certificate-time");
    stand.up();
    // A wrong clock is told and does not open or close anything by itself.
    stand.set_clock_back(1800);
    let answer = private_request(&stand, "valley", "", PRIVATE_STATUS);
    assert!(answer.contains("\"clock_ok\":false"), "{answer}");
    let answer = private_request(&stand, "stranger", "", PRIVATE_STATUS);
    assert!(!answer.contains("HTTP/1.1"), "{answer}");
    stand.set_clock_back(-1800);
    let answer = private_request(&stand, "valley", "", PRIVATE_STATUS);
    assert!(answer.contains("\"clock_ok\":true"), "{answer}");

    // They end after two days of the stand.
    let output = stand.lab("advance", &[&(49 * 3600).to_string()]);
    assert!(output.status.success(), "{}", text(&output));
    let answer = private_request(&stand, "valley", "", PRIVATE_STATUS);
    assert!(!answer.contains("HTTP/1.1"), "{answer}");
    assert!(answer.contains("certificate expired"), "{answer}");
    stand.down();
    let output = stand.lab("up", &[]);
    assert!(text(&output).contains("lab-prepare"), "{}", text(&output));
    stand.prepare();
    stand.up();
    let answer = private_request(&stand, "valley", "", PRIVATE_STATUS);
    assert!(answer.contains("HTTP/1.1 200 OK"), "{answer}");
}

#[test]
fn announced_release_keeps_its_number() {
    let stand = Stand::prepared("announced");
    stand.up();
    let source = fs::read(format!("{}/manifest.json", complete())).unwrap();
    let source: serde_json::Value = serde_json::from_slice(&source).unwrap();
    let edited = |edit: &dyn Fn(&mut serde_json::Value)| {
        let mut manifest = source.clone();
        edit(&mut manifest);
        serde_json::to_vec(&manifest).unwrap()
    };
    let numbered = |seq: u64| edited(&|manifest| manifest["seq"] = seq.into());
    let put =
        |seq: u64, body: &[u8]| private_call(&stand, &format!("PUT /sync/v1/releases/{seq}"), body);
    let get = |seq: u64| private_call(&stand, &format!("GET /sync/v1/releases/{seq}"), b"");
    let refusal = |code: u16, error: &str| (code, serde_json::json!({ "error": error }));
    let numbers = || {
        let (_, status) = private_call(&stand, PRIVATE_STATUS, b"");
        ["active", "pending", "high_water"].map(|name| status[name].as_u64().unwrap())
    };

    assert_eq!(get(5), refusal(404, "release_unknown"));
    let five = numbered(5);
    let (code, missing) = put(5, &five);
    assert_eq!(code, 200, "{missing}");
    assert_eq!(missing.as_object().unwrap().len(), 3);
    assert_eq!(missing["seq"], 5);
    let digest = ala::domain::Sha256Digest::of(&five).to_string();
    assert_eq!(missing["manifest_sha256"], digest);
    let objects = missing["missing"].as_array().unwrap();
    assert_eq!(objects.len(), 85);
    assert_eq!(
        objects[0],
        serde_json::json!({ "id": "static", "blocks": [0] })
    );
    assert_eq!(numbers(), [0, 5, 5]);

    // Repeat, conflict and rollback are told apart, none of them changes anything.
    assert_eq!(put(5, &five), (200, missing.clone()));
    assert_eq!(get(5), (200, missing.clone()));
    let other = edited(&|manifest| {
        manifest["seq"] = 5.into();
        manifest["algorithm"] = "other".into();
    });
    assert_eq!(put(5, &other), refusal(409, "digest_conflict"));
    assert_eq!(put(4, &numbered(4)), refusal(409, "old_number"));
    assert_eq!(get(4), refusal(410, "release_gone"));

    // Errors that another attempt will not repair.
    let many = edited(&|manifest| manifest["sources"][0]["id"] = "x".repeat(66_000).into());
    let foreign = edited(&|manifest| manifest["stream"] = "other".into());
    let shadow = edited(&|manifest| manifest["kind"] = "shadow".into());
    let future = edited(&|manifest| manifest["generated"] = "2026-01-01T09:00:00Z".into());
    let short = edited(&|manifest| {
        manifest["objects"].as_array_mut().unwrap().pop();
    });
    let twice = [b"{\"seq\":1,", &source.to_string().as_bytes()[1..]].concat();
    for (body, code, error) in [
        (&b"{}"[..], 400, "manifest_malformed"),
        (&twice, 400, "manifest_malformed"),
        (&short, 422, "manifest_invalid"),
        (&many, 413, "too_large"),
    ] {
        assert_eq!(put(1, body), refusal(code, error));
    }
    let renumber = |body: &[u8]| {
        let mut manifest: serde_json::Value = serde_json::from_slice(body).unwrap();
        manifest["seq"] = 9.into();
        serde_json::to_vec(&manifest).unwrap()
    };
    assert_eq!(put(9, &five), refusal(422, "seq_mismatch"));
    assert_eq!(put(9, &renumber(&foreign)), refusal(422, "release_foreign"));
    assert_eq!(put(9, &renumber(&shadow)), refusal(422, "release_foreign"));
    assert_eq!(
        put(9, &renumber(&future)),
        refusal(422, "release_from_future")
    );
    let wrong = private_call(&stand, "PUT /sync/v1/releases/0", &five);
    assert_eq!(wrong, refusal(400, "bad_request"));
    assert_eq!(numbers(), [0, 5, 5]);

    // The number survives a restart, and a newer release takes its place.
    stand.down();
    stand.up();
    assert_eq!(numbers(), [0, 5, 5]);
    assert_eq!(get(5), (200, missing));
    assert_eq!(put(6, &numbered(6)).0, 200);
    assert_eq!(numbers(), [0, 6, 6]);
    assert_eq!(get(5), refusal(410, "release_gone"));
    assert_eq!(put(5, &five), refusal(409, "old_number"));
    // The map knows nothing about it yet.
    assert_eq!(stand.status().0, "empty");

    // Nothing new is accepted while the time is not known, but the state can be read.
    stand.set_clock_back(1800);
    assert_eq!(put(7, &numbered(7)), refusal(503, "clock_unknown"));
    assert_eq!(get(6).0, 200);
    assert_eq!(numbers(), [0, 6, 6]);
    stand.set_clock_back(-1800);
    assert_eq!(put(7, &numbered(7)).0, 200);
}

#[test]
fn blocks_reach_the_node_one_by_one() {
    let stand = Stand::prepared("blocks");
    stand.up();
    let release = complete();
    let manifest = fs::read(format!("{release}/manifest.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let seq = parsed["seq"].as_u64().unwrap();
    let object = |name: &str| fs::read(format!("{release}/{name}.zst")).unwrap();
    let request = |seq: u64, name: &str, block: &str, digest: &str| {
        format!(
            "PUT /sync/v1/releases/{seq}/objects/{name}/blocks/{block} HTTP/1.1\r\n\
             X-Block-SHA256: {digest}\r\nX-Rest:"
        )
    };
    let digest = |bytes: &[u8]| ala::domain::Sha256Digest::of(bytes).to_string();
    let put = |name: &str, block: &str, digest: &str, bytes: &[u8]| {
        private_call(&stand, &request(seq, name, block, digest), bytes)
    };
    let missing = || {
        let (code, answer) = private_call(&stand, &format!("GET /sync/v1/releases/{seq}"), b"");
        assert_eq!(code, 200);
        answer["missing"].as_array().unwrap().len()
    };
    let refusal = |code: u16, error: &str| (code, serde_json::json!({ "error": error }));
    let done = (204, serde_json::Value::Null);

    let hour = object("h005");
    let sha = digest(&hour);
    assert_eq!(
        put("h005", "0", &sha, &hour),
        refusal(404, "release_unknown")
    );
    let announce = format!("PUT /sync/v1/releases/{seq}");
    assert_eq!(private_call(&stand, &announce, &manifest).0, 200);
    assert_eq!(put("h005", "0", &sha, &hour), done);
    assert_eq!(put("h005", "0", &sha, &hour), done);
    let terrain = object("static");
    assert_eq!(put("static", "0", &digest(&terrain), &terrain), done);
    assert_eq!(missing(), 83);

    let other = object("h006");
    let mut changed = other.clone();
    changed[100] ^= 1;
    let long = vec![0; 262_145];
    let upper = digest(&other).to_uppercase();
    for (name, block, sha, bytes, code, error) in [
        ("h006", "0", digest(&other), &changed, 422, "block_digest"),
        (
            "h006",
            "0",
            digest(&changed),
            &changed,
            422,
            "object_digest",
        ),
        ("h006", "0", digest(b""), &vec![], 422, "block_length"),
        (
            "h006",
            "0",
            digest(&other[1..]),
            &other[1..].to_vec(),
            422,
            "block_length",
        ),
        ("h006", "0", digest(&long), &long, 413, "too_large"),
        ("h006", "1", digest(&other), &other, 422, "block_unknown"),
        ("h006", "-1", digest(&other), &other, 400, "bad_request"),
        ("h084", "0", digest(&other), &other, 400, "bad_request"),
        (
            "..%2Fstate",
            "0",
            digest(&other),
            &other,
            400,
            "bad_request",
        ),
        ("h006", "0", upper, &other, 400, "bad_request"),
        ("h006", "0", String::new(), &other, 400, "bad_request"),
    ] {
        assert_eq!(
            put(name, block, &sha, bytes),
            refusal(code, error),
            "{name}/{block}"
        );
    }
    assert_eq!(missing(), 83);
    stand.set_clock_back(1800);
    let sha = digest(&other);
    assert_eq!(
        put("h006", "0", &sha, &other),
        refusal(503, "clock_unknown")
    );
    assert_eq!(missing(), 83);
    stand.set_clock_back(-1800);
    assert_eq!(put("h006", "0", &sha, &other), done);
    assert_eq!(missing(), 82);
    // Only a whole release may become visible.
    assert_eq!(stand.status().0, "empty");
}

#[test]
fn release_is_continued_after_a_restart_of_both_nodes() {
    let stand = Stand::prepared("continued");
    stand.up();
    let release = complete();
    let manifest = fs::read(format!("{release}/manifest.json")).unwrap();
    let parsed: serde_json::Value = serde_json::from_slice(&manifest).unwrap();
    let path = format!("/sync/v1/releases/{}", parsed["seq"]);
    let (code, answer) = private_call(&stand, &format!("PUT {path}"), &manifest);
    assert_eq!(code, 200);
    let mut expected = answer;
    let send = |name: &str| {
        let bytes = fs::read(format!("{release}/{name}.zst")).unwrap();
        let digest = ala::domain::Sha256Digest::of(&bytes);
        let request = format!(
            "PUT {path}/objects/{name}/blocks/0 HTTP/1.1\r\nX-Block-SHA256: {digest}\r\nX-Rest:"
        );
        assert_eq!(private_call(&stand, &request, &bytes).0, 204, "{name}");
    };
    for name in ["static", "h000", "h007", "h083"] {
        send(name);
    }
    stand.down();
    // One of the files does not survive.
    let damaged = stand.state(&format!("edge/pending/{}/h007.0", parsed["seq"]));
    let mut bytes = fs::read(&damaged).unwrap();
    bytes[50] ^= 1;
    fs::write(&damaged, bytes).unwrap();
    stand.up();

    let objects = expected["missing"].as_array_mut().unwrap();
    objects.retain(|entry| !["static", "h000", "h083"].contains(&entry["id"].as_str().unwrap()));
    assert_eq!(objects.len(), 82);
    let get = || private_call(&stand, &format!("GET {path}"), b"");
    assert_eq!(get(), (200, expected.clone()));
    assert!(
        stand
            .log("edge")
            .contains("is continued, 82 blocks are missing")
    );
    send("h007");
    expected["missing"]
        .as_array_mut()
        .unwrap()
        .retain(|entry| entry["id"] != "h007");
    assert_eq!(get(), (200, expected.clone()));
    // The announcement gives the same answer as the question.
    assert_eq!(
        private_call(&stand, &format!("PUT {path}"), &manifest),
        (200, expected)
    );
}

#[test]
fn published_release_replaces_the_shown_one_at_once() {
    let stand = Stand::prepared("published");
    stand.up();
    let release = complete();
    let source = fs::read(format!("{release}/manifest.json")).unwrap();
    let source: serde_json::Value = serde_json::from_slice(&source).unwrap();
    let first = source["seq"].as_u64().unwrap();
    let refusal = |code: u16, error: &str| (code, serde_json::json!({ "error": error }));
    let done = (204, serde_json::Value::Null);
    let commit = |seq: u64, digest: &str| {
        let body = serde_json::json!({ "manifest_sha256": digest }).to_string();
        let request = format!("POST /sync/v1/releases/{seq}/commit");
        private_call(&stand, &request, body.as_bytes())
    };
    let send = |seq: u64| {
        let mut manifest = source.clone();
        manifest["seq"] = seq.into();
        let manifest = serde_json::to_vec(&manifest).unwrap();
        let path = format!("/sync/v1/releases/{seq}");
        let (code, answer) = private_call(&stand, &format!("PUT {path}"), &manifest);
        assert_eq!(code, 200);
        let digest = answer["manifest_sha256"].as_str().unwrap().to_owned();
        assert_eq!(commit(seq, &digest), refusal(409, "release_incomplete"));
        // The last objects go first.
        for object in answer["missing"].as_array().unwrap().iter().rev() {
            let name = object["id"].as_str().unwrap();
            let bytes = fs::read(format!("{release}/{name}.zst")).unwrap();
            let request = format!(
                "PUT {path}/objects/{name}/blocks/0 HTTP/1.1\r\nX-Block-SHA256: {}\r\nX-Rest:",
                ala::domain::Sha256Digest::of(&bytes)
            );
            assert_eq!(private_call(&stand, &request, &bytes), done, "{name}");
        }
        digest
    };
    let shown = |seq: u64| stand.answer(&format!("/map/v1/releases/{seq}"));

    let digest = send(first);
    assert_eq!(stand.status().0, "empty");
    assert_eq!(
        commit(first, &"0".repeat(64)),
        refusal(409, "digest_conflict")
    );
    let bad = private_call(
        &stand,
        &format!("POST /sync/v1/releases/{first}/commit"),
        b"{}",
    );
    assert_eq!(bad, refusal(400, "bad_request"));
    assert_eq!(commit(first, &digest), done);
    // The first answer was lost.
    assert_eq!(commit(first, &digest), done);
    assert_eq!(stand.status().1, Some(first));
    let held = shown(first);
    assert!(held.starts_with("HTTP/1.1 200"), "{held}");
    let body = |answer: &str| answer.split_once("\r\n\r\n").unwrap().1.to_owned();

    // Two clients hold the first release while the next ones come.
    let done_all = std::sync::atomic::AtomicBool::new(false);
    thread::scope(|scope| {
        let clients = [0, 1].map(|_| {
            scope.spawn(|| {
                let mut codes = Vec::new();
                while !done_all.load(std::sync::atomic::Ordering::Relaxed) {
                    let answer = shown(first);
                    if answer.starts_with("HTTP/1.1 200") {
                        assert_eq!(body(&answer), body(&held));
                    } else {
                        assert!(answer.starts_with("HTTP/1.1 410"), "{answer}");
                    }
                    codes.push(answer[9..12].to_owned());
                    thread::sleep(Duration::from_millis(20));
                }
                codes.dedup();
                codes
            })
        });
        for seq in [first + 1, first + 2] {
            let digest = send(seq);
            assert_eq!(stand.status().1, Some(seq - 1));
            assert_eq!(commit(seq, &digest), done);
            wait_until("the release is prepared and shown", || {
                stand.status().1 == Some(seq)
            });
        }
        thread::sleep(Duration::from_millis(200));
        done_all.store(true, std::sync::atomic::Ordering::Relaxed);
        for client in clients {
            assert_eq!(client.join().unwrap(), ["200", "410"]);
        }
    });
    assert_eq!(commit(first, &digest), refusal(410, "release_gone"));
    assert!(shown(first + 1).starts_with("HTTP/1.1 200"));

    // The active release is spoiled while the node is stopped.
    stand.down();
    let file = stand.state(&format!("edge/releases/{}/h003.zst", first + 2));
    fs::write(file, b"other").unwrap();
    stand.up();
    assert_eq!(stand.status().1, Some(first + 1));
    let log = stand.log("edge");
    assert!(log.contains("went back to an earlier release"), "{log}");
    let (_, status) = private_call(&stand, PRIVATE_STATUS, b"");
    assert_eq!(status["high_water"], first + 2);
}

/// Stand whose link is fast, but breaks after every seventh block.
fn with_breaking_link(test: &str) -> Stand {
    let stand = Stand::prepared(test);
    stand.configure(
        "lab",
        &[
            ("rate_bps: 800000", "rate_bps: 80000000"),
            ("rtt_ms: 300", "rtt_ms: 4"),
        ],
    );
    stand.configure(
        "valley",
        &[
            ("poll_seconds: 120", "poll_seconds: 1"),
            ("max_backoff_s: 300", "max_backoff_s: 2"),
        ],
    );
    stand
}

fn numbers(stand: &Stand) -> [u64; 3] {
    let (_, status) = private_call(stand, PRIVATE_STATUS, b"");
    ["active", "pending", "high_water"].map(|name| status[name].as_u64().unwrap())
}

/// Objects that the node still needs.
fn needed(stand: &Stand, seq: u64) -> usize {
    let (code, answer) = private_call(stand, &format!("GET /sync/v1/releases/{seq}"), b"");
    if code == 200 {
        answer["missing"].as_array().unwrap().len()
    } else {
        usize::MAX
    }
}

fn wait_for_active(stand: &Stand, seq: u64) {
    // A link that breaks after every second block needs a pause for each pair of them.
    let deadline = Instant::now() + Duration::from_secs(120);
    while numbers(stand)[0] != seq {
        assert!(Instant::now() < deadline, "{seq}: {}", stand.log("valley"));
        thread::sleep(Duration::from_millis(200));
    }
    // The map prepares it first.
    wait_until("the release is shown", || stand.status().1 == Some(seq));
}

/// Runs until the node has some of the release, but no more than the given share of
/// it is missing, and breaks the link.
fn receive_a_part(stand: &Stand, seq: u64, objects_left: usize) -> usize {
    stand.link("up");
    stand.up();
    let deadline = Instant::now() + Duration::from_secs(60);
    while needed(stand, seq) > objects_left {
        assert!(Instant::now() < deadline, "{}", stand.log("valley"));
        thread::sleep(Duration::from_millis(20));
    }
    stand.link("down");
    // What was on its way has to arrive.
    thread::sleep(Duration::from_millis(300));
    needed(stand, seq)
}

#[test]
fn breaking_link_does_not_repeat_confirmed_blocks() {
    let stand = with_breaking_link("breaking");
    let bytes = stand.publish(1);
    stand.up();
    wait_for_active(&stand, 1);
    assert_eq!(stand.status().1, Some(1));
    wait_until("the delivery is reported", || {
        stand.log("valley").contains("release 1 is delivered")
    });
    // The next poll finds nothing to do.
    thread::sleep(Duration::from_secs(2));
    let polls = |log: &str| log.matches("connection").count();
    assert!(polls(&stand.log("relay")) > 5);
    stand.down();

    let log = stand.log("relay");
    let breaks = log.matches("broken on purpose").count() as u64;
    assert!(breaks >= bytes / (7 * 262_144), "{log}");
    let sent: u64 = log
        .lines()
        .filter_map(|line| {
            line.split_once(" bytes to the edge")?
                .0
                .rsplit(' ')
                .next()?
                .parse::<u64>()
                .ok()
        })
        .sum();
    // Every break loses one block at most, 10 kB are for the requests of a connection.
    // The server tells what it has cost, once.
    let told = stand.log("valley");
    let numbers: Vec<u64> = told
        .lines()
        .filter_map(|line| line.split_once("release 1 is delivered, attempts "))
        .flat_map(|(_, rest)| rest.split(", blocks sent again "))
        .map(|number| number.parse().unwrap())
        .collect();
    let [attempts, sent_again] = numbers[..] else {
        panic!("{told}");
    };
    assert!(attempts > breaks / 2 && attempts <= breaks + 1, "{told}");
    assert!(sent_again <= breaks, "{told}");
    assert!(told.contains("the node answers again, failed attempts "));
    let version = concat!("valley: version ", env!("CARGO_PKG_VERSION"), ", sources ");
    assert_eq!(told.matches(version).count(), 1, "{told}");
    let connections = polls(&log) as u64;
    let allowed = bytes + bytes / 20 + breaks * 262_144 + connections * 10_000;
    assert!(sent > bytes && sent < allowed, "{sent} of {bytes}: {log}");
}

#[test]
fn outage_of_six_hours() {
    miss_releases("outage-6", 6);
}

#[test]
fn outage_of_two_days() {
    miss_releases("outage-48", 48);
}

#[test]
fn outage_of_a_week() {
    miss_releases("outage-168", 7 * 24);
}

fn miss_releases(test: &str, hours: u64) {
    let stand = with_breaking_link(test);
    stand.publish(1);
    // Breaks so often that even a busy machine stops it long before the half.
    let (often, seldom) = ("fail_after_blocks: 2", "fail_after_blocks: 7");
    stand.configure("lab", &[(seldom, often)]);
    let left = receive_a_part(&stand, 1, 84);
    assert!(left > 43, "{left}");
    assert_eq!(numbers(&stand), [0, 1, 1]);
    stand.down();
    stand.configure("lab", &[(often, seldom)]);
    // The valley server makes two more releases, only the last one is of use.
    for (seq, hours) in [(2, hours - 1), (3, 1)] {
        let seconds = (hours * 3600).to_string();
        assert!(stand.lab("advance", &[&seconds]).status.success());
        stand.publish(seq);
    }
    // Certificates of the stand live for two days.
    stand.prepare();
    stand.link("up");
    stand.up();
    wait_for_active(&stand, 3);
    assert_eq!(numbers(&stand), [3, 0, 3]);
    let log = stand.log("edge");
    assert!(!log.contains("release 2 is announced"), "{log}");
    assert!(!log.contains("release 1 is active"), "{log}");
    assert_eq!(told_events(&stand), (hours - 1, vec![1, 2, 3], vec![3]));
}

/// Counts the missed hours and lists the releases and the confirmed ones, when the
/// valley server has written down the last delivery.
fn told_events(stand: &Stand) -> (u64, Vec<u64>, Vec<u64>) {
    let log = EventLog::open(&stand.state("valley")).unwrap();
    let end = "9999-01-01T00:00:00Z".parse().unwrap();
    let mut events = Vec::new();
    wait_until("the delivery is written down", || {
        events = log.known_at(end, i64::MAX).unwrap();
        let mut events = events.iter();
        events.any(|one| matches!(one.event, Event::Confirmed { .. }))
    });
    let (mut missed, mut released, mut confirmed) = (0, Vec::new(), Vec::new());
    for one in events {
        match one.event {
            Event::Missed { .. } => missed += 1,
            Event::Released { seq, .. } => released.push(seq.get()),
            Event::Confirmed { seq, recipient, .. } => {
                assert_eq!(recipient, EDGE_HOST);
                confirmed.push(seq.get());
            }
            Event::Closed { .. } | Event::Refused { .. } => {}
        }
    }
    (missed, released, confirmed)
}

#[test]
fn nearly_received_release_is_finished_first() {
    let stand = with_breaking_link("nearly");
    stand.publish(1);
    let left = receive_a_part(&stand, 1, 40);
    assert!(left > 0 && left <= 40, "{left}");
    stand.down();
    stand.publish(2);
    stand.link("up");
    stand.up();
    wait_for_active(&stand, 2);
    let log = stand.log("edge");
    let active: Vec<_> = log
        .lines()
        .filter(|line| line.ends_with("is active"))
        .collect();
    assert_eq!(
        active,
        ["sync: release 1 is active", "sync: release 2 is active"]
    );
}

#[test]
fn refused_release_is_offered_once() {
    let stand = with_breaking_link("refused");
    stand.publish(1);
    stand.up();
    wait_for_active(&stand, 1);
    stand.down();
    // The hut has gone further, for example after the database of the valley was lost.
    stand.import_to("edge", stand.dir.join("release-1").to_str().unwrap());
    let ahead = stand.dir.join("release-9");
    stand.publish(9);
    stand.import_to("edge", ahead.to_str().unwrap());
    fs::remove_dir_all(stand.state("valley/outbox")).unwrap();
    stand.publish(5);
    stand.up();
    wait_until("the problem is reported", || {
        stand
            .log("valley")
            .contains("the node has accepted number 9, release 5 is not newer")
    });
    assert_eq!(numbers(&stand), [9, 0, 9]);
    stand.down();
    stand.publish(10);
    // It ends while the stand is stopped, so the node will not take it.
    assert!(
        stand
            .lab("advance", &[&(90 * 3600).to_string()])
            .status
            .success()
    );
    stand.prepare();
    stand.up();
    wait_until("the refusal is reported", || {
        stand
            .log("valley")
            .contains("release 10 is refused: release_expired")
    });
    thread::sleep(Duration::from_secs(3));
    assert_eq!(
        stand
            .log("edge")
            .matches("all hours of the release")
            .count(),
        1
    );
}

#[test]
fn valley_server_gives_nothing_to_another_node() {
    let stand = with_breaking_link("impostor");
    stand.publish(1);
    // Our authority has signed it, but for another name.
    for kind in ["pem", "key"] {
        let from = stand.state(&format!("pki/impostor.{kind}"));
        fs::copy(from, stand.state(&format!("pki/edge.{kind}"))).unwrap();
    }
    stand.up();
    wait_until("the certificate is refused", || {
        stand.log("valley").contains("not valid for name")
    });
    let log = stand.log("edge");
    assert!(!log.contains("announced"), "{log}");
}

#[test]
fn delivery_waits_for_the_time_of_the_node() {
    let stand = with_breaking_link("no-time");
    stand.publish(1);
    stand.link("down");
    stand.up();
    stand.set_clock_back(1800);
    stand.link("up");
    wait_until("the reason is reported", || {
        stand
            .log("valley")
            .contains("the node does not know the time")
    });
    assert_eq!(numbers(&stand), [0, 0, 0]);
    stand.set_clock_back(-1800);
    wait_for_active(&stand, 1);
}

#[test]
fn valley_server_learns_that_its_certificate_is_refused() {
    let stand = with_breaking_link("refused-client");
    for kind in ["pem", "key"] {
        let from = stand.state(&format!("pki/stranger.{kind}"));
        fs::copy(from, stand.state(&format!("pki/valley.{kind}"))).unwrap();
    }
    stand.up();
    wait_until("the refusal is reported", || {
        stand
            .log("valley")
            .contains("received fatal alert: BadCertificate")
    });
}

#[test]
fn journal_survives_a_restart_and_its_damage_leaves_the_map() {
    let stand = Stand::prepared("journal");
    stand.import(complete());
    let epoch = |stand: &Stand| {
        let log = stand.log("edge");
        let (_, epoch) = log.rsplit_once("journal: continues as ").expect(&log);
        epoch.lines().next().unwrap().to_owned()
    };
    stand.up();
    let first = epoch(&stand);
    stand.down();
    stand.up();
    assert_eq!(epoch(&stand), first);
    assert_eq!(
        stand.log("edge").matches("journal: continues as ").count(),
        2
    );
    stand.down();

    // Without its log the database cannot repair itself.
    fs::remove_file(stand.state("edge/journal/journal.db-wal")).unwrap();
    fs::write(stand.state("edge/journal/journal.db"), b"not a database").unwrap();
    stand.up();
    assert_ne!(epoch(&stand), first);
    assert!(stand.log("edge").contains("journal: damaged, moved to"));
    assert_eq!(stand.status().1, Some(1));
}

#[test]
fn journal_notes_restarts_and_changes_of_the_clock() {
    let stand = Stand::prepared("periods");
    stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
    let periods = |stand: &Stand| -> Vec<(String, String)> {
        let log = stand.log("edge");
        log.lines()
            .filter_map(|line| line.strip_prefix("journal: new period, boot "))
            .map(|line| line.split_once(", clock is ").unwrap())
            .map(|(boot, clock)| (boot.to_owned(), clock.to_owned()))
            .collect()
    };
    let wait_for = |count: usize| {
        wait_until("a new period", || periods(&stand).len() == count);
    };
    stand.up();
    stand.set_clock_back(1800);
    wait_for(2);
    stand.set_clock_back(-1800);
    wait_for(3);
    stand.down();
    stand.up();
    wait_for(4);
    let boot = fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap();
    let expected = ["trusted", "changed", "trusted", "trusted"];
    let expected = expected.map(|clock| (boot.trim().to_owned(), clock.to_owned()));
    assert_eq!(periods(&stand), expected);

    // A clock without a battery shows an old time after a start.
    stand.down();
    stand.import(complete());
    stand.set_clock_back(24 * 3600);
    stand.prepare();
    stand.up();
    wait_for(5);
    assert_eq!(periods(&stand)[4].1, "behind");
}

/// Everything that the stopped node has in its journal.
fn journal_of(stand: &Stand) -> (Vec<ala::wire::Sample>, ala::store::Journal) {
    let (mut journal, damaged) = ala::store::Journal::open(&stand.state("edge"), 0).unwrap();
    assert_eq!(damaged, None);
    let (mut samples, mut after) = (Vec::new(), 0);
    loop {
        let page = journal.page(None, after).unwrap();
        if page.samples.is_empty() {
            return (samples, journal);
        }
        after = page.next_after;
        samples.extend(page.samples);
    }
}

#[test]
fn station_is_recorded_once_and_its_history_is_asked_later() {
    let stand = Stand::prepared("station");
    stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
    let questions = |stand: &Stand| stand.log("station").matches("query=").count();
    let wait_for_more = |count: usize| {
        let count = questions(&stand) + count;
        wait_until("the station is asked", || questions(&stand) >= count);
    };
    stand.up();
    wait_for_more(3);
    // The node waits for its next reading, two hours pass meanwhile.
    assert!(stand.lab("advance", &["7200"]).status.success());
    wait_for_more(14);
    stand.down();

    let (samples, journal) = journal_of(&stand);
    assert_eq!(journal.skipped(900).unwrap(), None);
    let of = |key: &str| {
        let mut found: Vec<_> = samples
            .iter()
            .filter(|one| one.key.to_string() == key)
            .collect();
        found.sort_by_key(|one| one.observed_at);
        found
    };
    // The first window and two hours without a hole, four samples in five minutes.
    let temperatures = of("bsbmp_temp_celsius");
    let times: Vec<_> = temperatures
        .iter()
        .map(|one| one.observed_at.second().unix())
        .collect();
    assert!((106..=112).contains(&times.len()), "{}", times.len());
    let steps: std::collections::BTreeSet<_> =
        times.windows(2).map(|pair| pair[1] - pair[0]).collect();
    assert_eq!(steps, [60, 120].into());
    let invalid: Vec<_> = temperatures
        .iter()
        .filter(|one| one.value.is_none())
        .collect();
    assert!(!invalid.is_empty());
    assert!(invalid.iter().all(|one| one.qc.to_string() == "invalid"));
    // Millimetres are there only where pascals are not.
    let times = |key: &str| {
        of(key)
            .iter()
            .map(|one| one.observed_at)
            .collect::<Vec<_>>()
    };
    let (mmhg, pascals) = (times("bsbmp_pressure_mmhg"), times("bsbmp_pressure_pascal"));
    assert!(!mmhg.is_empty() && mmhg.iter().all(|time| !pascals.contains(time)));
    assert!(of("webcam_weather_fog").is_empty());
    // It has been 100 % all the time. Nobody knows the clock before the first reading.
    // The first quarters were recorded before the hour was over, their reasons came later.
    let humidity = of("bsbmp_humidity_percent");
    let with = |qc: &str| {
        humidity
            .iter()
            .filter(|one| one.qc.to_string() == qc)
            .count()
    };
    assert!(with("clock_unknown") > 0 && with("suspect") > 40);
    let (source, key) = (
        "hut".parse().unwrap(),
        "bsbmp_humidity_percent".parse().unwrap(),
    );
    let findings = journal.findings(&source, &key).unwrap();
    for one in &humidity {
        let is_found = findings
            .iter()
            .any(|(finding, _)| finding.observed_at == one.observed_at);
        let is_timed = one.qc.to_string() != "clock_unknown";
        assert_eq!(is_found, is_timed, "{}", one.observed_at);
    }
}

#[test]
fn refused_question_does_not_stop_the_others() {
    let stand = Stand::prepared("station-refused");
    stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
    stand.up();
    let has = |text: &str| stand.log("edge").contains(text);
    wait_until("the station is asked", || {
        has("the first measurements are recorded")
    });
    // The stand has started two minutes after midnight.
    let start: ala::domain::UtcSecond = "2026-01-01T00:00:00Z".parse().unwrap();
    let refused = format!("{} {}", start.unix() + 3600, start.unix() + 4500);
    fs::write(stand.state("station.refused"), refused).unwrap();
    assert!(stand.lab("advance", &["7200"]).status.success());
    wait_until("the window is given up", || {
        has("station: nothing is known from 2026-01-01T00:")
    });
    let asked = stand.log("station").matches("query=").count();
    wait_until("others are asked", || {
        stand.log("station").matches("query=").count() > asked + 8
    });
    stand.down();
    let (samples, journal) = journal_of(&stand);
    assert_eq!(journal.skipped(900).unwrap(), None);
    let minutes: std::collections::BTreeSet<_> = samples
        .iter()
        .map(|one| (one.observed_at.second().unix() - start.unix()).div_euclid(900))
        .collect();
    // Only one quarter of an hour is not whole, the one before it is.
    assert!(minutes.len() >= 8, "{minutes:?}");
}

/// Opens what the valley server has received, also while it works.
fn archive_of(stand: &Stand) -> ala::store::Archive {
    let stream = "demo-area7-v1".parse().unwrap();
    ala::store::Archive::open(&stand.state("valley"), stream).unwrap()
}

/// All measurements that the valley server knew at the hour after the given time.
fn known_after(stand: &Stand, time: &str) -> Vec<ala::store::Received> {
    let archive = archive_of(stand);
    let time: ala::domain::UtcSecond = time.parse().unwrap();
    let day = |days: i64| time.checked_add(days * 86_400).unwrap().into();
    let hour = ala::domain::UtcHour::floor(time);
    archive.known_at(hour, (day(-3), day(3))).unwrap()
}

#[test]
fn observations_reach_the_valley_once() {
    let stand = Stand::prepared("observations");
    stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
    stand.configure(
        "valley",
        &[
            ("poll_seconds: 120", "poll_seconds: 1"),
            ("max_backoff_s: 300", "max_backoff_s: 2"),
        ],
    );
    stand.up();
    let valley = |text: &str| stand.log("valley").contains(text);
    let confirmed = || {
        let (code, page) = private_call(&stand, "GET /sync/v1/observations?after=0", b"");
        assert_eq!(code, 200);
        (page["epoch"].as_str().unwrap().to_owned(), page)
    };
    wait_until("the journal is read", || valley(" is read"));
    let (first, page) = confirmed();
    let cursor =
        |after: &str, epoch: &str| format!("GET /sync/v1/observations?after={after}&epoch={epoch}");
    let error = |request: &str, body: &[u8]| {
        let (code, answer) = private_call(&stand, request, body);
        (code, answer["error"].as_str().unwrap_or("").to_owned())
    };
    assert!(!page["samples"].as_array().unwrap().is_empty());
    let expected = |code, text: &str| (code, text.to_owned());
    assert_eq!(
        error(&cursor("0", "other"), b""),
        expected(409, "epoch_changed")
    );
    for request in [
        "GET /sync/v1/observations",
        "GET /sync/v1/observations?after=x",
        "GET /sync/v1/observations?after=9007199254740992",
        "GET /sync/v1/observations?after=0&x=1",
        "GET /sync/v1/observations?after=0&epoch=",
    ] {
        assert_eq!(
            error(request, b""),
            expected(400, "bad_request"),
            "{request}"
        );
    }
    let ack = "POST /sync/v1/observations/ack";
    let other = br#"{"epoch":"other","through":1}"#;
    assert_eq!(error(ack, other), expected(409, "epoch_changed"));
    let zero = format!(r#"{{"epoch":"{first}","through":0}}"#);
    assert_eq!(error(ack, zero.as_bytes()), expected(400, "bad_request"));
    // An earlier confirmation takes nothing back.
    let one = format!(r#"{{"epoch":"{first}","through":1}}"#);
    assert_eq!(private_call(&stand, ack, one.as_bytes()).0, 204);

    // Two hours without the link. The hour is closed without the measurements.
    stand.link("down");
    assert!(stand.lab("advance", &["7200"]).status.success());
    let asked = stand.log("station").matches("query=").count();
    wait_until("the hut goes on", || {
        stand.log("station").matches("query=").count() > asked + 14
    });
    wait_until("the hour is closed", || {
        valley("cutoff 2026-01-01T02:00:00Z closed")
    });
    stand.link("up");
    let (_, status) = private_call(&stand, &cursor("1", &first), b"");
    let all = status["next_after"].as_u64().unwrap();
    wait_until("all of them have come", || {
        archive_of(&stand)
            .cursor()
            .unwrap()
            .is_some_and(|cursor| cursor.through >= all)
    });
    stand.down();

    let before = known_after(&stand, "2026-01-01T02:00:00Z");
    assert!(!before.is_empty());
    let late = |one: &ala::store::Received| one.sample.observed_at.to_string();
    assert!(
        before
            .iter()
            .all(|one| late(one).as_str() < "2026-01-01T00:10")
    );
    // What the hut has recorded since the last page is lost with its journal.
    let through = archive_of(&stand).cursor().unwrap().unwrap().through;
    let (mut samples, _) = journal_of(&stand);
    samples.retain(|one| one.id <= through);
    assert!(samples.len() as u64 >= all);

    // The node is installed anew while the valley server knows the old journal.
    fs::remove_dir_all(stand.state("edge").join("journal")).unwrap();
    stand.up();
    wait_until("the new journal is read", || {
        stand.log("valley").matches(" is read").count() == 2
    });
    stand.down();
    assert!(stand.lab("advance", &["3600"]).status.success());
    stand.up();
    wait_until("the next hour is closed", || {
        valley("cutoff 2026-01-01T03:00:00Z closed")
    });
    stand.down();
    assert_ne!(
        archive_of(&stand)
            .cursor()
            .unwrap()
            .unwrap()
            .epoch
            .to_string(),
        first
    );
    assert_eq!(known_after(&stand, "2026-01-01T02:00:00Z"), before);
    let after = known_after(&stand, "2026-01-01T03:00:00Z");
    // Everything of the first journal is there and as good as it was.
    for sample in &samples {
        let found: Vec<_> = after
            .iter()
            .filter(|one| {
                (&one.sample.key, one.sample.observed_at) == (&sample.key, sample.observed_at)
            })
            .collect();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].sample, *sample);
    }
}

const FIRST_RUN: &str = "ifs025 of 2025-12-31T18:00:00Z: ";

/// The whole way of a forecast: the runs of a model, the calculation, the delivery and the
/// map, that goes on without the valley server and without the link.
#[test]
fn calculated_release_reaches_the_map_and_stays_there_without_the_valley() {
    let stand = Stand::with_models("whole-way");
    stand.up();
    stand.wait_for(FIRST_RUN);
    // The run has come after the first hour was closed.
    stand.wait_for("no release from 2026-01-01T00:00:00Z: no run of the models is known");
    assert_eq!(stand.status(), ("empty".to_owned(), None, 0, 0));

    stand.advance(1);
    wait_for_active(&stand, 1);
    let log = stand.log("valley");
    assert!(log.contains("release 1 from 2026-01-01T01:00:00Z: 84 hours, 1 sources"));
    let manifest = stand.issued(1);
    assert_eq!(manifest["kind"], "synthetic");
    assert_eq!(manifest["algorithm"], "synthetic-v1");
    assert_eq!(manifest["sources"][0]["id"], "ifs025");
    assert_eq!(manifest["sources"][0]["init"], "2025-12-31T18:00:00Z");
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(1), 0, 72));
    let point = "/map/v1/releases/1/point?col=59&row=51&first=0&count=72";
    let series = stand.fetch(point)["series"].clone();
    let first = &series[0];
    assert_eq!(first["start"], "2026-01-01T01:00:00Z");
    assert_eq!(first["flags"].as_u64().unwrap() & 64, 64);
    let terrain = manifest["terrain"].as_str().unwrap();
    assert!(terrain.starts_with("cop30-demo-rgi7-"), "{terrain}");
    for hour in series.as_array().unwrap() {
        for field in ["t2", "gust", "precip", "wind_speed", "rh2"] {
            assert!(hour[field].is_number(), "{field}: {hour}");
        }
    }
    // The server has not waited for the calculation.
    let place = |line: &str| log.find(line).unwrap();
    assert!(
        place("forecast of the hut for 2026-01-01T01:00:00Z") < place("release 1 from"),
        "{log}"
    );

    // The hour has its release already, and the next one gets the next number.
    stand.valley("off");
    stand.valley("on");
    stand.wait_for("the release from 2026-01-01T01:00:00Z is already there");
    stand.link("down");
    stand.advance(1);
    stand.wait_for("release 2 from 2026-01-01T02:00:00Z");
    // An hour of the shown release has passed.
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(1), 1, 72));
    stand.link("up");
    wait_for_active(&stand, 2);
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(2), 0, 72));

    // Nothing of the valley is left, and the age of the release is still true.
    stand.valley("off");
    let layer = || {
        let answer = stand.answer("/map/v1/releases/2/layers/20/t2");
        // Everything but the time of the answer.
        let lines = answer.split("\r\n");
        let lines: Vec<_> = lines.filter(|one| !one.starts_with("date: ")).collect();
        lines.join("\r\n")
    };
    let shown = layer();
    stand.advance(7);
    assert_eq!(stand.status(), ("stale".to_owned(), Some(2), 7, 72));
    assert_eq!(layer(), shown);
    stand.valley("on");
    wait_for_active(&stand, 3);
    // Those hours will never have a release.
    assert_eq!(stand.issued(3)["anchor"], "2026-01-01T09:00:00Z");
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(3), 0, 72));
    let (missed, released, _) = told_events(&stand);
    assert_eq!((missed, released), (6, vec![1, 2, 3]));
    let log = EventLog::open(&stand.state("valley")).unwrap();
    let end = "9999-01-01T00:00:00Z".parse().unwrap();
    let events = log.known_at(end, i64::MAX).unwrap().into_iter();
    let cutoffs = events.filter_map(|one| match one.event {
        Event::Released { cutoff, .. } => Some(cutoff.unwrap().to_string()),
        _ => None,
    });
    let wanted = ["01", "02", "09"].map(|hour| format!("2026-01-01T{hour}:00:00Z"));
    assert_eq!(cutoffs.collect::<Vec<_>>(), wanted);
}

/// A stop in the middle of the calculation, a lost database and models that have fallen
/// silent.
#[test]
fn only_whole_releases_with_new_numbers_and_fresh_inputs_are_issued() {
    let stand = Stand::with_models("numbers");
    // Only the first run ever comes.
    let index = stand.state("models/index.json");
    let mut runs: serde_json::Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    let items = runs["items"].as_array_mut().unwrap();
    items.retain(|item| item["key"] == "2025-12-31T18:00:00Z");
    assert_eq!(items.len(), 1);
    fs::write(&index, runs.to_string()).unwrap();
    stand.up();
    stand.wait_for(FIRST_RUN);
    stand.advance(1);
    let unfinished = stand.state("valley/calculation");
    wait_until("the calculation goes on", || {
        unfinished.join("h000.zst").exists()
    });
    stand.valley("off");
    assert!(unfinished.exists());
    assert!(!stand.log("valley").contains("release 1 from"));
    assert!(!stand.state("valley/outbox/releases/1").exists());
    stand.valley("on");
    wait_for_active(&stand, 1);
    assert_eq!(stand.issued(1)["anchor"], "2026-01-01T01:00:00Z");
    assert!(!unfinished.exists());
    stand.advance(1);
    wait_for_active(&stand, 2);

    // The hut remembers the numbers when the valley has lost them.
    stand.valley("off");
    fs::remove_dir_all(stand.state("valley/outbox")).unwrap();
    stand.valley("on");
    // The release of the hour is lost here as well, so it is calculated again.
    wait_for_active(&stand, 3);
    assert_eq!(stand.issued(3)["anchor"], "2026-01-01T02:00:00Z");

    // The run has come two minutes after midnight.
    stand.advance(10);
    wait_for_active(&stand, 4);
    assert_eq!(stand.issued(4)["anchor"], "2026-01-01T12:00:00Z");
    stand.advance(1);
    stand.wait_for(
        "no release from 2026-01-01T13:00:00Z: no new run of the models has come for 12 hours",
    );
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(4), 1, 72));
    assert_eq!(numbers(&stand), [4, 0, 4]);
}

/// T11: the candidates of the temperature change nothing that is published, whether they
/// are calculated, stop before their result or fail.
#[test]
fn published_release_does_not_depend_on_the_candidates() {
    let original = Stand::with_models("candidates");
    let run = "2025-12-31T18:00:00Z";
    add_aifs(&original, run);
    original.up();
    original.wait_for(FIRST_RUN);
    original.wait_for(&format!("aifs025 of {run}: "));
    original.wait_for("forecast of the hut for 2026-01-01T00:00:00Z");
    original.down();
    // What only the candidates read. Reading of a pipe without a writer never ends.
    let catalog = Catalog::open(&original.state("valley"), Mode::Synthetic).unwrap();
    let objects = |source: &str| -> HashSet<_> {
        let fields = catalog.loaded(&source.parse().unwrap(), run.parse().unwrap());
        let fields = fields.unwrap().into_iter();
        fields.map(|one| one.record.sha256.to_string()).collect()
    };
    let own = &objects("aifs025") - &objects("ifs025");
    assert!(!own.is_empty());

    // Every copy goes on from the same inputs, they are in the catalog already.
    let example = fs::read_to_string(format!(
        "{REPOSITORY}/config/weather-forecast-temp-eval.yaml"
    ))
    .unwrap();
    let shadow = shadow_settings();
    let copy = |name: &str, settings: &str| {
        let dir = original.dir.with_file_name(format!("candidates-{name}"));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        let (from, to) = (original.dir.display(), dir.display());
        assert!(sh(&format!("cp -a '{from}' '{to}'")).status.success());
        fs::remove_dir_all(dir.join("state/models")).unwrap();
        fs::write(dir.join("config/weather-forecast-temp-eval.yaml"), settings).unwrap();
        Stand { dir }
    };
    let off = copy("off", &example);
    let calculated = copy("shadow", &shadow);
    let stopped = copy("stopped", &shadow);
    for name in &own {
        let object = stopped.state("valley/objects").join(name);
        fs::remove_file(&object).unwrap();
        let output = sh(&format!("mkfifo '{}'", object.display()));
        assert!(output.status.success(), "{}", text(&output));
    }
    let failed = copy("failed", &shadow);
    for name in ["forecasts.db-wal", "forecasts.db-shm"] {
        let _ = fs::remove_file(failed.state("valley/forecasts").join(name));
    }
    fs::write(failed.state("valley/forecasts/forecasts.db"), "damaged").unwrap();

    let stands = [&off, &calculated, &stopped, &failed];
    for stand in stands {
        stand.up();
        stand.advance(1);
    }
    for stand in stands {
        wait_for_active(stand, 1);
    }
    calculated.wait_for("valley: candidates of the temperature for 2026-01-01T01:00:00Z");
    failed.wait_for("no candidates of the temperature for 2026-01-01T01:00:00Z");
    for stand in [&off, &stopped] {
        let log = stand.log("valley");
        assert!(!log.contains("candidates of the temperature for 2026-01-01T01"));
        assert!(log.contains("forecast of the hut for 2026-01-01T01:00:00Z: 84 hours"));
    }
    let wanted = published(&off, 1);
    assert_eq!(wanted.objects.len(), 85);
    for stand in &stands[1..] {
        let found = published(stand, 1);
        let name = stand.dir.display();
        assert_eq!(found.manifest, wanted.manifest, "{name}");
        // Not compared as a whole, the bytes would fill the screen.
        assert!(found.objects == wanted.objects, "{name}: objects");
        assert!(
            found.received == wanted.received,
            "{name}: received objects"
        );
        assert_eq!(found.answers, wanted.answers, "{name}");
        assert_eq!(numbers(stand), [1, 0, 1]);
        assert_eq!(told_events(stand).1, [1], "{name}");
    }
}

/// The runs of the stand have only the surface. This adds a wind high above the ground.
fn add_free_wind(stand: &Stand) {
    let index = fs::read(stand.state("models/index.json")).unwrap();
    let index: serde_json::Value = serde_json::from_slice(&index).unwrap();
    for item in index["items"].as_array().unwrap() {
        let path = stand.state("models").join(item["file"].as_str().unwrap());
        let mut run: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let messages = run["messages"].as_array_mut().unwrap();
        let moments = messages.iter().filter(|one| one["variable"] == "10u");
        let moments: Vec<_> = moments.cloned().collect();
        for moment in moments {
            for (hpa, height) in [(700, 3000.0), (500, 5600.0)] {
                for (variable, unit, value) in [
                    ("gh", "m", height),
                    ("u", "m s**-1", 12.0),
                    ("v", "m s**-1", 5.0),
                ] {
                    let mut level = moment.clone();
                    level["variable"] = variable.into();
                    level["unit"] = unit.into();
                    level["level"] = serde_json::json!({ "pressure_hpa": hpa });
                    for node in level["nodes"].as_array_mut().unwrap() {
                        node["value"] = value.into();
                    }
                    messages.push(level);
                }
            }
        }
        fs::write(&path, run.to_string()).unwrap();
    }
}

/// The library of the wind over the relief is switched on and off in the settings of the
/// valley alone. Afterwards nothing tells that it has ever been there.
#[test]
fn wind_over_the_relief_is_switched_on_and_off_again() {
    let stand = Stand::with_models("relief");
    add_free_wind(&stand);
    stand.up();
    stand.wait_for(FIRST_RUN);
    stand.advance(1);
    wait_for_active(&stand, 1);
    let first = published(&stand, 1);
    assert!(first.manifest.get("wind").is_none());

    stand.down();
    // The copy goes on from the same state and never has a library.
    let twin = Stand {
        dir: stand.dir.with_file_name("relief-twin"),
    };
    if twin.dir.exists() {
        fs::remove_dir_all(&twin.dir).unwrap();
    }
    let (from, to) = (stand.dir.display(), twin.dir.display());
    assert!(sh(&format!("cp -a '{from}' '{to}'")).status.success());
    let both = [&stand, &twin];

    // Nothing is left of the wind, so it cannot be mistaken for the usual one.
    let config = [
        "weather-forecast-project.yaml",
        "weather-forecast-valley.yaml",
    ]
    .map(|name| stand.dir.join("config").join(name));
    let grid = load_valley(&config[0], &config[1]).unwrap();
    let calm: Parts = (0.0, 0.0, 0.0, 0);
    let mut library = Library::even(grid.project.area.grid(), &[calm; 8]);
    // The second of the two places that are asked below.
    let unknown = Cell::new(184, 134).unwrap();
    for (_, cells) in &mut library.directions {
        cells[unknown.index()] = UNKNOWN;
    }
    let library = library.bytes();
    let digest = Sha256Digest::of(&library).to_string();
    let file = stand.dir.join("wind.bin");
    fs::write(&file, library).unwrap();
    let plain = "  min_valid_pct: 80\n";
    let with_relief = format!(
        "{plain}  wind: {{file: '{}', sha256: \"{digest}\", height_m: 1000, from_ms: 0, full_ms: 1}}\n",
        file.display()
    );
    stand.configure("valley", &[(plain, &with_relief)]);
    for one in both {
        one.up();
        one.advance(1);
        wait_for_active(one, 2);
    }
    let name = format!("relief-{}", &digest[..12]);
    assert!(stand.log("valley").contains(&format!("the wind is {name}")));
    let (changed, usual) = (published(&stand, 2), published(&twin, 2));
    assert_eq!(changed.manifest["wind"], *name);
    assert!(usual.manifest.get("wind").is_none());
    assert!(changed.objects != usual.objects);
    // Both the release and its points are answers of the map.
    assert_eq!(changed.answers[3]["wind"], *name);
    for (place, is_known) in [(1, true), (2, false)] {
        let hours = |answers: &[serde_json::Value]| answers[place]["series"].clone();
        let (found, usual) = (hours(&changed.answers), hours(&usual.answers));
        let pairs = found
            .as_array()
            .unwrap()
            .iter()
            .zip(usual.as_array().unwrap());
        for (hour, usual) in pairs {
            let marks = hour["flags"].as_u64().unwrap() & 1024;
            assert_eq!(marks == 0, is_known, "{hour}");
            assert_eq!(hour["wind_speed"] == 0.0, is_known, "{hour}");
            assert_eq!(
                hour["wind_speed"] == usual["wind_speed"],
                !is_known,
                "{hour}"
            );
            assert_eq!(hour["t2"], usual["t2"]);
            assert_eq!(hour["precip"], usual["precip"]);
        }
    }

    stand.valley("off");
    twin.valley("off");
    stand.configure("valley", &[(&with_relief, plain)]);
    // Not even the file is needed any more.
    fs::remove_file(file).unwrap();
    for one in both {
        one.valley("on");
        one.advance(1);
        wait_for_active(one, 3);
    }
    let (found, wanted) = (published(&stand, 3), published(&twin, 3));
    assert_eq!(found.manifest, wanted.manifest);
    assert!(found.objects == wanted.objects, "objects");
    assert!(found.received == wanted.received, "received objects");
    assert_eq!(found.answers, wanted.answers);
}

/// J20: the forecasts for whole outings change nothing that is published, whether they are
/// calculated, never end, fail or have no place left.
#[test]
fn published_release_does_not_depend_on_the_outings() {
    let original = Stand::with_models("outings");
    // So that the values of the ensemble are read by the outings only.
    let ensembles = ("ensembles: [ifs_ens025, gefs025]", "ensembles: [gefs025]");
    original.configure("project", &[ensembles]);
    // Whatever LAB_SHADOW says, only the copies begin with the outings.
    let example = fs::read_to_string(format!(
        "{REPOSITORY}/config/weather-forecast-window-eval.yaml"
    ))
    .unwrap();
    fs::write(
        original
            .dir
            .join("config/weather-forecast-window-eval.yaml"),
        &example,
    )
    .unwrap();
    original.up();
    original.wait_for(FIRST_RUN);
    original.advance(11);
    wait_for_active(&original, 1);
    original.wait_for("ifs025 of 2026-01-01T06:00:00Z: ");
    original.down();
    let own = add_ensemble(&original, "2026-01-01T00:00:00Z", "2026-01-01T11:30:00Z");

    let shadow = example.replace("mode: \"off\"", "mode: shadow");
    let copy = |name: &str, settings: &str| {
        let dir = original.dir.with_file_name(format!("outings-{name}"));
        if dir.exists() {
            fs::remove_dir_all(&dir).unwrap();
        }
        let (from, to) = (original.dir.display(), dir.display());
        assert!(sh(&format!("cp -a '{from}' '{to}'")).status.success());
        fs::remove_dir_all(dir.join("state/models")).unwrap();
        fs::write(
            dir.join("config/weather-forecast-window-eval.yaml"),
            settings,
        )
        .unwrap();
        Stand { dir }
    };
    let off = copy("off", &example);
    let calculated = copy("shadow", &shadow);
    let stopped = copy("stopped", &shadow);
    for name in &own {
        let object = stopped.state("valley/objects").join(name.to_string());
        fs::remove_file(&object).unwrap();
        let output = sh(&format!("mkfifo '{}'", object.display()));
        assert!(output.status.success(), "{}", text(&output));
    }
    let failed = copy("failed", &shadow);
    fs::create_dir(failed.state("valley/outings")).unwrap();
    fs::write(failed.state("valley/outings/outings.db"), "damaged").unwrap();
    let full = copy("full", &shadow);
    fs::create_dir(full.state("valley/outings")).unwrap();
    let ballast = fs::File::create(full.state("valley/outings/ballast")).unwrap();
    ballast.set_len(1 << 30).unwrap();

    let stands = [&off, &calculated, &stopped, &failed, &full];
    for stand in stands {
        stand.up();
        stand.advance(1);
    }
    for stand in stands {
        wait_for_active(stand, 2);
    }
    let evening = "2026-01-01T12:00:00Z";
    calculated.wait_for(&format!(
        "outings after {evening}: 207 forecasts, 12 without a share"
    ));
    failed.wait_for("no outings: outing database: file is not a database");
    full.wait_for(&format!(
        "outings after {evening} are left out: the quota of the experiment is used up"
    ));
    assert!(!off.state("valley/outings").exists());
    assert!(!stopped.log("valley").contains("outings after"));
    // The thread has begun and hangs on the first value.
    let log = OutingLog::open(&stopped.state("valley/outings")).unwrap();
    assert_eq!(log.read(evening.parse().unwrap()).unwrap(), []);
    let log = OutingLog::open(&calculated.state("valley/outings")).unwrap();
    let entries = log.read(evening.parse().unwrap()).unwrap();
    let mut entries = entries.iter().map(|one| &one.entry);
    assert!(entries.any(|one| matches!(one, OutingEntry::Forecast(one) if one.share == Ok(1.0))));

    let wanted = published(&off, 2);
    assert_eq!(wanted.objects.len(), 85);
    for stand in &stands[1..] {
        let found = published(stand, 2);
        let name = stand.dir.display();
        assert_eq!(found.manifest, wanted.manifest, "{name}");
        // Not compared as a whole, the bytes would fill the screen.
        assert!(found.objects == wanted.objects, "{name}: objects");
        assert!(
            found.received == wanted.received,
            "{name}: received objects"
        );
        assert_eq!(found.answers, wanted.answers, "{name}");
        assert_eq!(numbers(stand), [2, 0, 2]);
        assert_eq!(told_events(stand).1, [1, 2], "{name}");
    }
    // The hours do not wait for the thread that hangs.
    stopped.advance(1);
    stopped.wait_for("forecast of the hut for 2026-01-01T13:00:00Z");
    wait_for_active(&stopped, 3);
}

/// J23: first the calculation of the outings is switched off, then the ensemble that it
/// reads does not come any more. The stand has no real sources, that a source which is
/// switched off is not asked is checked in the schedule of the valley.
#[test]
fn outings_and_then_their_ensemble_are_switched_off_and_on_again() {
    let stand = Stand::with_models("collection");
    let example = fs::read_to_string(format!(
        "{REPOSITORY}/config/weather-forecast-window-eval.yaml"
    ))
    .unwrap();
    let calculate = |is_on: bool| {
        let shadow = example.replace("mode: \"off\"", "mode: shadow");
        let settings = if is_on { &shadow } else { &example };
        fs::write(
            stand.dir.join("config/weather-forecast-window-eval.yaml"),
            settings,
        )
        .unwrap();
    };
    // How often the release uses the ensemble and what the map says about the chances.
    let ensemble = |seq: u64| {
        let manifest = stand.issued(seq);
        let sources = manifest["sources"].as_array().unwrap().iter();
        let runs = sources.filter(|one| one["id"] == IFS_ENSEMBLE);
        let runs: Vec<_> = runs
            .map(|one| one["init"].as_str().unwrap().to_owned())
            .collect();
        let point = format!("/map/v1/releases/{seq}/point?col=59&row=51&first=0&count=72");
        let series = stand.fetch(&point)["series"].as_array().unwrap().clone();
        // Whatever is missing, the hours themselves are there.
        assert!(series.iter().all(|hour| hour["t2"].is_number()), "{seq}");
        // Without both ensembles every hour has to say so.
        let is_told = |hour: &serde_json::Value| hour["flags"].as_u64().unwrap() & 128 != 0;
        assert!(series.iter().all(is_told), "{seq}");
        let known = series.iter().filter(|hour| hour["p_wet"].is_number());
        (runs, known.count())
    };
    // Fields of both runs that the catalog has, and the entries of the first evening.
    let kept = || {
        let catalog = Catalog::open(&stand.state("valley"), Mode::Synthetic).unwrap();
        let source = IFS_ENSEMBLE.parse().unwrap();
        let fields = ["2026-01-01T00:00:00Z", "2026-01-02T00:00:00Z"]
            .map(|run| catalog.loaded(&source, run.parse().unwrap()).unwrap().len());
        let log = OutingLog::open(&stand.state("valley/outings")).unwrap();
        let entries = log.read("2026-01-01T12:00:00Z".parse().unwrap()).unwrap();
        (fields, entries)
    };

    calculate(true);
    stand.up();
    stand.wait_for(FIRST_RUN);
    stand.advance(11);
    wait_for_active(&stand, 1);
    stand.wait_for("ifs025 of 2026-01-01T06:00:00Z: ");
    stand.down();
    add_ensemble(&stand, "2026-01-01T00:00:00Z", "2026-01-01T11:30:00Z");
    stand.up();
    stand.advance(1);
    wait_for_active(&stand, 2);
    stand.wait_for("outings after 2026-01-01T12:00:00Z: 207 forecasts");
    let (runs, known) = ensemble(2);
    assert_eq!(runs, ["2026-01-01T00:00:00Z"]);
    assert!(known > 0);
    stand.down();
    let first = kept();
    assert!(first.0[0] > 0 && first.0[1] == 0 && !first.1.is_empty());

    // The first step changes nothing for the map.
    calculate(false);
    stand.up();
    stand.advance(1);
    wait_for_active(&stand, 3);
    let (runs, known) = ensemble(3);
    assert_eq!(runs, ["2026-01-01T00:00:00Z"]);
    assert!(known > 0);

    // After the second one the last run becomes too old, the releases go on without it.
    stand.advance(5);
    wait_for_active(&stand, 4);
    stand.wait_for("ifs025 of 2026-01-01T12:00:00Z: ");
    stand.advance(7);
    wait_for_active(&stand, 5);
    assert_eq!(stand.issued(5)["anchor"], "2026-01-02T01:00:00Z");
    assert_eq!(ensemble(5), (vec![], 0));
    stand.advance(10);
    wait_for_active(&stand, 6);
    assert_eq!(ensemble(6), (vec![], 0));
    stand.wait_for("ifs025 of 2026-01-02T06:00:00Z: ");
    stand.down();
    assert!(kept() == first, "the rows are not the same");

    // Both are on again, the next evening goes on.
    calculate(true);
    add_ensemble(&stand, "2026-01-02T00:00:00Z", "2026-01-02T11:30:00Z");
    stand.up();
    stand.advance(1);
    wait_for_active(&stand, 7);
    stand.wait_for("outings after 2026-01-02T12:00:00Z: 207 forecasts");
    let (runs, known) = ensemble(7);
    assert_eq!(runs, ["2026-01-02T00:00:00Z"]);
    assert!(known > 0);
    stand.down();
    let last = kept();
    assert_eq!(last.0, [first.0[0]; 2]);
    assert!(last.1 == first.1, "the first evening is not the same");
    assert_eq!(told_events(&stand).1, [1, 2, 3, 4, 5, 6, 7]);
}

/// Adds everything that the outings need of a run to the catalog of the stopped stand:
/// strong wind in all members and no cold. Returns the names of the values.
fn add_ensemble(stand: &Stand, run: &str, ready: &str) -> HashSet<Sha256Digest> {
    let ready: UtcInstant = ready.parse().unwrap();
    let run: UtcSecond = run.parse().unwrap();
    let root = stand.state("valley");
    let store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    let mut catalog = Catalog::open(&root, Mode::Synthetic).unwrap();
    // The outings read one node, the map needs those around it too. There are more of them
    // than the demo model has, or the same zeros would be the same object.
    let node = |index: u32| SurfaceNode {
        index,
        lat: 42.25 + 0.25 * f64::from(index / 4),
        lon: 74.25 + 0.25 * f64::from(index % 4),
        surface_m: Some(3618.0),
    };
    let geometry = Geometry::new((0..12).map(node).collect(), HeightCorrection::None).unwrap();
    catalog.put_geometry(&geometry).unwrap();
    let lead = |hours: i64| run.checked_add(hours * 3600).unwrap();
    let over =
        |from, to, statistic| Timing::Over(Interval::new(lead(from), lead(to)).unwrap(), statistic);
    let mut records = Vec::new();
    let mut own = HashSet::new();
    for (member, hours) in (0..51).flat_map(|member| (24..=84).map(move |hours| (member, hours))) {
        if hours % 3 != 0 {
            continue;
        }
        let ten = Level::AboveGroundM(10);
        let sum = over(0, hours, Statistic::Sum);
        for (variable, level, timing, unit, value) in [
            (
                "2t",
                Level::AboveGroundM(2),
                Timing::Instant(lead(hours)),
                SourceUnit::Kelvin,
                271.5,
            ),
            (
                "10fg",
                ten,
                over(hours - 3, hours, Statistic::Max),
                SourceUnit::MetrePerSecond,
                21.5,
            ),
            ("tp", Level::Surface, sum, SourceUnit::MetreOfWater, 0.0),
        ] {
            let contents = Excerpt::new(0.0, vec![Some(value); 12]).unwrap();
            let contents = contents.encode().unwrap();
            let sha256 = store.put_object(&contents).unwrap();
            own.insert(sha256);
            records.push(FieldRecord {
                key: FieldKey {
                    source: IFS_ENSEMBLE.parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: IFS_GRID.to_owned(),
                    place: geometry.place(),
                    run,
                    member: Some(member),
                    variable: variable.to_owned(),
                    level,
                    timing,
                },
                geometry: geometry.id(),
                unit,
                model_version: None,
                parser: "demo-1".to_owned(),
                uri: "demo:ensemble".to_owned(),
                published_at: None,
                first_seen: ready,
                received_at: ready,
                decoded_at: ready,
                sha256,
                bytes: contents.len() as u64,
                rejection: None,
            });
        }
    }
    let admitted = catalog.admit(Origin::Demo, &records, || Some(ready));
    assert_eq!(admitted.unwrap().len(), 51 * 21 * 3);
    own
}

/// Turns both experiments on.
fn write_shadows(stand: &Path) {
    for name in ["temp-eval", "window-eval"] {
        let example =
            fs::read_to_string(format!("{REPOSITORY}/config/weather-forecast-{name}.yaml"))
                .unwrap();
        let shadow = example.replace("mode: \"off\"", "mode: shadow");
        assert_ne!(shadow, example);
        fs::write(
            stand.join(format!("config/weather-forecast-{name}.yaml")),
            shadow,
        )
        .unwrap();
    }
}

fn shadow_settings() -> String {
    let example = fs::read_to_string(format!(
        "{REPOSITORY}/config/weather-forecast-temp-eval.yaml"
    ))
    .unwrap();
    assert!(example.contains("mode: \"off\""));
    example.replace("mode: \"off\"", "mode: shadow")
}

/// A new area needs a new stream. Its releases begin with one beside those of the stream
/// before it, and the journals of both nodes go on. The same with the programs and the grid
/// of the former area is in stand/area.rs.
#[test]
fn another_stream_begins_beside_the_first_one() {
    let stand = Stand::with_models("another-stream");
    stand.configure("edge", &[("poll_s: 120", "poll_s: 1")]);
    stand.up();
    stand.wait_for(FIRST_RUN);
    for seq in 1..=2 {
        stand.advance(1);
        wait_for_active(&stand, seq);
    }
    stand.down();
    let first = ["edge/state.db", "edge/releases", "valley/outbox"];
    let first = || first.map(|one| files(&stand.state(one)));
    let before = first();
    assert!(before.iter().all(|one| !one.is_empty()));
    let epochs = || {
        let path = stand.state("valley/observations/observations.db");
        let database = rusqlite::Connection::open(path).unwrap();
        let mut all = database
            .prepare("SELECT stream, epoch, through FROM epochs")
            .unwrap();
        let row = |row: &rusqlite::Row<'_>| Ok(((row.get(0)?, row.get(1)?), row.get(2)?));
        let all = all.query_map([], row).unwrap();
        all.map(Result::unwrap)
            .collect::<Vec<((String, String), i64)>>()
    };
    let measured = epochs();

    // A name that is absent, a wrong one and a directory that nobody has used.
    let config = stand.dir.join("config");
    let refuses = |node: &str, reason: &str| {
        // Nothing runs around it: it has to end before it opens anything.
        let output = Command::new("timeout")
            .arg("20")
            .arg(stand.program(node))
            .args(["run", "--lab"])
            .args(
                ["lab", "project", node]
                    .map(|name| config.join(format!("weather-forecast-{name}.yaml"))),
            )
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(text(&output).contains(reason), "{}", text(&output));
        assert!(first() == before);
        assert!(!stand.state(node).join("channels").exists());
    };
    let change = |old: &str, new: &str| stand.configure("lab", &[(old, new)]);
    let refuse_both = || {
        for node in ["valley", "edge"] {
            refuses(
                node,
                &format!("belongs to synthetic {node} stream demo-area7-v1"),
            );
        }
    };
    change("stream: demo-area7-v1\n", "stream: later-v2\n");
    refuse_both();
    change(
        "stream: later-v2\n",
        "stream: later-v2\nstate_stream: demo-area6-v1\n",
    );
    refuse_both();
    change("demo-area6-v1", "demo-area7-v1");
    for node in ["valley", "edge"] {
        let owner = stand.state(node).join("owner.json");
        let hidden = owner.with_extension("hidden");
        fs::rename(&owner, &hidden).unwrap();
        refuses(
            node,
            &format!("holds nothing of synthetic {node} stream demo-area7-v1"),
        );
        assert!(!owner.exists());
        fs::rename(&hidden, owner).unwrap();
    }

    stand.link("down");
    stand.up();
    assert_eq!(stand.status(), ("empty".to_owned(), None, 0, 0));
    stand.link("up");
    // The last closed hour has no release of this stream yet, so it gets one at once.
    wait_for_active(&stand, 1);
    for seq in 2..=4 {
        stand.advance(1);
        wait_for_active(&stand, seq);
    }
    stand.down();
    assert!(first() == before);
    let later = epochs();
    assert_eq!((measured.len(), later.len()), (1, 1));
    assert!(later[0].0 == measured[0].0 && later[0].1 > measured[0].1);
    let kept = |place: &str| fs::read_dir(stand.state(place)).unwrap().count();
    // The one in force and that before it, the older ones have been removed.
    assert_eq!(kept("edge/channels/later-v2/releases"), 2);
}

/// Files of a directory, or one file, with the digests of their contents.
fn files(path: &Path) -> BTreeMap<PathBuf, Sha256Digest> {
    let mut found = BTreeMap::new();
    let mut left = vec![path.to_owned()];
    while let Some(path) = left.pop() {
        if path.is_dir() {
            left.extend(fs::read_dir(&path).unwrap().map(|one| one.unwrap().path()));
        } else if let Ok(bytes) = fs::read(&path) {
            found.insert(path, Sha256Digest::of(&bytes));
        }
    }
    found
}

/// Small disk under the state of the valley server, it lives as long as this process.
struct SmallDisk(Child);

impl SmallDisk {
    fn under(stand: &Stand) -> Self {
        let valley = stand.state("valley");
        let script = r#"
            mkdir -p "$0" "$0.kept"
            mount --bind "$0" "$0.kept"
            mount -t tmpfs -o size=128m tmpfs "$0"
            cp -a "$0.kept/." "$0"
            echo ready
            read -r _"#;
        let mut process = Command::new("unshare")
            .args(["-rm", "sh", "-euc", script])
            .arg(valley)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut line = String::new();
        let output = process.stdout.take().unwrap();
        BufReader::new(output).read_line(&mut line).unwrap();
        assert_eq!(line, "ready\n");
        Self(process)
    }

    /// Runs a shell command that sees this disk.
    fn sh(&self, script: &str) -> Output {
        let pid = self.0.id();
        Command::new("nsenter")
            .arg("--preserve-credentials")
            .arg(format!("--user=/proc/{pid}/ns/user"))
            .arg(format!("--mount=/proc/{pid}/ns/mnt"))
            .args(["sh", "-c", script])
            .output()
            .unwrap()
    }
}

impl Drop for SmallDisk {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
fn full_disk_of_the_valley_only_delays_the_hours() {
    fill_the_disk(&Stand::with_models("valley-disk-full"));
}

#[test]
fn full_disk_of_the_valley_only_delays_the_hours_with_the_shadows() {
    let stand = Stand::with_models("valley-disk-full-shadows");
    write_shadows(&stand.dir);
    fill_the_disk(&stand);
}

/// T17 and the failure of a disk: a full one stops neither the server nor the delivery, and
/// the hours are closed later as they would have been in time.
fn fill_the_disk(stand: &Stand) {
    let disk = SmallDisk::under(stand);
    let (config, valley) = (stand.dir.join("config"), stand.state("valley"));
    let up = format!("'{LAB}' up '{}'", config.display());
    let fill = format!("cat /dev/zero > '{}/filler'", valley.display());
    let clean = format!("rm '{}/filler'", valley.display());
    assert!(disk.sh(&up).status.success());
    stand.wait_for(FIRST_RUN);
    stand.advance(1);
    wait_for_active(stand, 1);

    // The next release is ready, but only here.
    stand.link("down");
    stand.advance(1);
    stand.wait_for("release 2 from 2026-01-01T02:00:00Z");
    assert!(text(&disk.sh(&fill)).contains("No space left on device"));
    stand.advance(1);
    let waits = "waiting for room on the disk: ";
    stand.wait_for(waits);
    let good = fs::read_to_string(stand.state("inputs/h001.json")).unwrap();
    // Another content, the disk has the first one already.
    add_input(stand, "late", &format!("{good}\n"));
    stand.advance(1);
    stand.link("up");
    wait_for_active(stand, 2);
    // Longer than until the next attempt.
    thread::sleep(Duration::from_secs(12));
    assert!(stand.is_running());
    assert!(!stand.log("valley").contains("T03:00:00Z closed"));

    assert!(disk.sh(&clean).status.success());
    stand.wait_for("cutoff 2026-01-01T04:00:00Z closed");
    wait_until("the late input", || {
        stand.log("valley").contains("inputs: 1 new")
    });
    let log = stand.log("valley");
    for once in [waits, "there is room on the disk again"] {
        assert_eq!(log.matches(once).count(), 1, "{log}");
    }
    let place = |line: &str| log.find(line).unwrap();
    assert!(place("T03:00:00Z closed") < place("T04:00:00Z closed"));
    let inputs = |hour: &str| {
        let file = format!("cat '{}/snapshots/20260101T{hour}Z.json'", valley.display());
        let output = disk.sh(&file);
        assert!(output.status.success(), "{}", text(&output));
        let snapshot: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        let inputs = snapshot["inputs"].as_array().unwrap().iter();
        let test = inputs.filter(|one| one["source"] == "test");
        test.count()
    };
    // It has come after both hours.
    assert_eq!((inputs("03"), inputs("04")), (0, 0));
    wait_for_active(stand, 4);
    stand.advance(1);
    wait_for_active(stand, 5);
    assert_eq!(inputs("05"), 1);

    // A restart in the middle of it, as after an update.
    assert!(disk.sh(&fill).status.code() != Some(0));
    stand.down();
    assert!(disk.sh(&up).status.success());
    stand.advance(1);
    wait_until("it waits again", || {
        stand.log("valley").matches(waits).count() == 2
    });
    assert!(stand.is_running());
    stand.down();
}

/// Adds the same run of the model without a voice, only its temperatures are other ones.
fn add_aifs(stand: &Stand, run: &str) {
    let read = |name: &str| -> serde_json::Value {
        serde_json::from_slice(&fs::read(stand.state("models").join(name)).unwrap()).unwrap()
    };
    let write = |name: &str, contents: &serde_json::Value| {
        fs::write(stand.state("models").join(name), contents.to_string()).unwrap();
    };
    let mut index = read("index.json");
    let items = index["items"].as_array_mut().unwrap();
    items.retain(|item| item["key"] == run);
    let mut item = items[0].clone();
    let mut file = read(item["file"].as_str().unwrap());
    for message in file["messages"].as_array_mut().unwrap() {
        if message["variable"] == "2t" {
            for node in message["nodes"].as_array_mut().unwrap() {
                node["value"] = (node["value"].as_f64().unwrap() + 1.5).into();
            }
        }
    }
    write("aifs.json", &file);
    item["source"] = "aifs025".into();
    item["file"] = "aifs.json".into();
    items.push(item);
    write("index.json", &index);
}

/// Everything about a release that leaves the valley server.
struct Published {
    /// Without the time of the calculation.
    manifest: serde_json::Value,
    objects: Vec<(String, Vec<u8>)>,
    /// The same as the hut has kept them.
    received: Vec<(String, Vec<u8>)>,
    answers: Vec<serde_json::Value>,
}

fn published(stand: &Stand, seq: u64) -> Published {
    let objects = |place: &str| {
        let files = fs::read_dir(stand.state(place)).unwrap();
        let files = files.map(|file| file.unwrap());
        let mut files: Vec<_> = files
            .map(|file| {
                let name = file.file_name().into_string().unwrap();
                (name, fs::read(file.path()).unwrap())
            })
            .filter(|(name, _)| name != "manifest.json")
            .collect();
        files.sort();
        files
    };
    let mut manifest = stand.issued(seq);
    let generated = manifest.as_object_mut().unwrap().remove("generated");
    assert!(generated.is_some());
    let release = format!("/map/v1/releases/{seq}");
    let paths = [
        "/map/v1/status".to_owned(),
        format!("{release}/point?col=59&row=51&first=0&count=72"),
        format!("{release}/point?col=134&row=184&first=0&count=72"),
        release.clone(),
    ];
    let answers = paths.map(|path| {
        let mut answer = stand.fetch(&path);
        // They follow the time of the calculation and the clock.
        for field in ["now", "generated"] {
            answer.as_object_mut().unwrap().remove(field);
        }
        answer
    });
    Published {
        manifest,
        objects: objects(&format!("valley/outbox/releases/{seq}")),
        received: objects(&format!("edge/releases/{seq}")),
        answers: answers.into(),
    }
}

/// A calculation that never ends keeps back neither the hours nor the delivery.
#[test]
fn hours_and_delivery_do_not_wait_for_a_stuck_calculation() {
    let stand = Stand::with_models("stuck");
    stand.up();
    stand.wait_for(FIRST_RUN);
    stand.link("down");
    stand.advance(1);
    stand.wait_for("release 1 from 2026-01-01T01:00:00Z");
    stand.advance(1);
    let unfinished = stand.state("valley/calculation");
    wait_until("the calculation goes on", || {
        unfinished.join("h000.zst").exists()
    });
    // The manifest is written last. Writing to a pipe that nobody reads never ends.
    let pipe = unfinished.join("manifest.json");
    let output = sh(&format!("mkfifo '{}'", pipe.display()));
    assert!(output.status.success(), "{}", text(&output));

    stand.link("up");
    wait_for_active(&stand, 1);
    stand.advance(1);
    stand.wait_for("cutoff 2026-01-01T03:00:00Z closed");
    stand.wait_for("forecast of the hut for 2026-01-01T03:00:00Z: 84 hours");
    assert_eq!(stand.status(), ("fresh".to_owned(), Some(1), 2, 72));
    assert!(pipe.exists());
    assert!(!stand.log("valley").contains("release 2 from"));

    // The next start calculates the last hour instead.
    stand.valley("off");
    stand.valley("on");
    wait_for_active(&stand, 2);
    assert_eq!(stand.issued(2)["anchor"], "2026-01-01T03:00:00Z");
}

/// J19 for the client. Started by `make check-page`, which builds the tab of departures.
#[test]
#[ignore = "needs Node, Chrome and the tab of departures"]
fn phone_keeps_up_with_the_node_and_the_link() {
    let chrome = std::env::var("CHROME").expect("CHROME is the path of the browser");
    let stand = with_breaking_link("browser");
    stand.up();
    let out = stand.dir.join("browser");
    fs::create_dir(&out).unwrap();
    let mut browser = Command::new("node")
        .arg(format!("{REPOSITORY}/crates/edge/web/test/stand.js"))
        .args([outside(&stand), chrome])
        .arg(&out)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut answers = browser.stdin.take().unwrap();
    let on = || {
        // Certificates of the stand live for two days.
        stand.prepare();
        stand.up();
    };
    let (often, seldom) = ("fail_after_blocks: 2", "fail_after_blocks: 7");
    for line in BufReader::new(browser.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let Some(action) = line.strip_prefix("do: ") else {
            println!("{line}");
            continue;
        };
        match action {
            "publish 1" => {
                stand.down();
                stand.publish(1);
                stand.up();
                wait_for_active(&stand, 1);
            }
            "link down" => stand.link("down"),
            "advance 1" => stand.advance(1),
            "advance 25" => stand.advance(25),
            "advance 58" => stand.advance(58),
            "off" => stand.down(),
            "on" => on(),
            "part of 2" => {
                stand.down();
                stand.publish(2);
                stand.configure("lab", &[(seldom, often)]);
                let left = receive_a_part(&stand, 2, 84);
                assert!(left > 0 && left < 85, "{left}");
                assert_eq!(numbers(&stand), [1, 2, 2]);
            }
            "rest of 2" => {
                stand.link("up");
                wait_for_active(&stand, 2);
            }
            _ => panic!("{action}"),
        }
        answers.write_all(b"done\n").unwrap();
    }
    assert!(browser.wait().unwrap().success());
    println!("pictures are in {}", out.display());
}
