//! Running process of the map and a small HTTP client for it.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU16, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use ala::clock::LabClock;
use ala::domain::Sha256Digest;
use flate2::read::GzDecoder;
use serde_json::{Value, json};

use super::Edge;

pub struct Map {
    pub edge: Edge,
    address: SocketAddr,
    process: Option<Child>,
}

/// Address below the range that the kernel gives out by itself, so it stays free
/// while the process of the map restarts.
fn free_address() -> SocketAddr {
    static NEXT: AtomicU16 = AtomicU16::new(0);
    // Tests of several copies of the tree may run at once.
    let start = 20_000 + u16::try_from(std::process::id() % 400).unwrap() * 25;
    loop {
        let port = start + NEXT.fetch_add(1, Ordering::Relaxed);
        let address = SocketAddr::from(([127, 0, 0, 1], port));
        if TcpListener::bind(address).is_ok() {
            return address;
        }
    }
}

/// What Chrome sends over plain HTTP.
const GZIP: &str = "Accept-Encoding: gzip, deflate\r\n";

pub struct Answer {
    pub code: u16,
    pub headers: BTreeMap<String, String>,
    pub body: String,
    /// The body as it came, for binary answers.
    pub bytes: Vec<u8>,
}

impl Map {
    pub fn start(test: &str) -> Self {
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

    pub fn edit(&self, file: &str, from: &str, to: &str) {
        let path = self
            .edge
            .dir
            .join(format!("config/weather-forecast-{file}.yaml"));
        let content = fs::read_to_string(&path).unwrap();
        assert!(content.contains(from));
        fs::write(path, content.replace(from, to)).unwrap();
    }

    fn log_file(&self) -> PathBuf {
        self.edge.dir.join("map.log")
    }

    pub fn log(&self) -> String {
        fs::read_to_string(self.log_file()).unwrap()
    }

    pub fn restart(&mut self) {
        let command = self.edge.on_stand("map");
        self.run(command);
    }

    /// Starts the map by another command instead of the running one.
    pub fn run(&mut self, mut command: Command) {
        self.stop();
        let log = fs::File::create(self.log_file()).unwrap();
        let mut child = command.stdout(Stdio::piped()).stderr(log).spawn().unwrap();
        let output = child.stdout.take().unwrap();
        self.process = Some(child);
        let mut line = String::new();
        BufReader::new(output).read_line(&mut line).unwrap();
        assert!(!line.is_empty(), "{}", self.log());
    }

    /// Threads of the process with this name.
    pub fn threads(&self, name: &str) -> usize {
        let process = self.process.as_ref().unwrap().id();
        let threads = fs::read_dir(format!("/proc/{process}/task")).unwrap();
        // A thread may end while the others are read.
        let names = threads.map(|one| fs::read_to_string(one.unwrap().path().join("comm")));
        names
            .filter(|one| matches!(one, Ok(one) if one.trim() == name))
            .count()
    }

    /// Sends a signal to the process, STOP holds it until CONT.
    pub fn signal(&self, name: &str) {
        let process = self.process.as_ref().unwrap().id().to_string();
        let mut kill = Command::new("kill");
        let status = kill.args(["-s", name, &process]).status().unwrap();
        assert!(status.success());
    }

    pub fn stop(&mut self) {
        if let Some(mut process) = self.process.take() {
            process.kill().unwrap();
            process.wait().unwrap();
        }
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    pub fn request(&self, method: &str, path: &str) -> Answer {
        self.request_with(method, path, "")
    }

    /// The additional headers are whole lines.
    pub fn request_with(&self, method: &str, path: &str, headers: &str) -> Answer {
        let mut stream = TcpStream::connect(self.address).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let request =
            format!("{method} {path} HTTP/1.1\r\nHost: hut\r\nConnection: close\r\n{headers}\r\n");
        stream.write_all(request.as_bytes()).unwrap();
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer).unwrap();
        let end = answer.windows(4).position(|part| part == b"\r\n\r\n");
        let bytes = answer.split_off(end.unwrap() + 4);
        let head = String::from_utf8(answer).unwrap();
        let mut lines = head.trim_end().lines();
        let code = lines.next().unwrap().split(' ').nth(1).unwrap();
        Answer {
            code: code.parse().unwrap(),
            headers: lines
                .map(|line| line.split_once(": ").unwrap())
                .map(|(name, value)| (name.to_lowercase(), value.to_owned()))
                .collect(),
            body: String::from_utf8_lossy(&bytes).into_owned(),
            bytes,
        }
    }

    /// The answer as a browser asks for it. When it is packed, it holds the same as the plain one.
    pub fn packed(&self, path: &str) -> Answer {
        let plain = self.request("GET", path);
        let answer = self.request_with("GET", path, GZIP);
        assert_eq!((plain.code, answer.code), (200, 200), "{path}");
        assert!(!plain.headers.contains_key("content-encoding"), "{path}");
        for name in ["content-type", "cache-control", "x-content-type-options"] {
            assert_eq!(answer.headers[name], plain.headers[name], "{path}");
        }
        let length = answer.bytes.len().to_string();
        assert_eq!(answer.headers["content-length"], length);
        if answer.headers.contains_key("content-encoding") {
            assert_eq!(answer.headers["content-encoding"], "gzip");
            let mut unpacked = Vec::new();
            GzDecoder::new(&answer.bytes[..])
                .read_to_end(&mut unpacked)
                .unwrap();
            assert!(unpacked == plain.bytes, "{path}");
            assert!(answer.bytes.len() < plain.bytes.len(), "{path}");
        } else {
            assert!(answer.bytes == plain.bytes, "{path}");
        }
        answer
    }

    /// Both forms of bytes that have a tag, and what is told to a client that has one of them.
    pub fn check_forms(&self, path: &str) {
        let packed = self.packed(path);
        assert_eq!(packed.headers["content-encoding"], "gzip", "{path}");
        let plain = self.request_with("GET", path, "Accept-Encoding: gzip;q=0, identity\r\n");
        assert!(!plain.headers.contains_key("content-encoding"), "{path}");
        let tags = [&packed, &plain].map(|answer| {
            assert_eq!(answer.headers["vary"], "accept-encoding", "{path}");
            answer.headers["etag"].clone()
        });
        assert_ne!(tags[0], tags[1], "{path}");
        for tag in &tags {
            let known = format!("{GZIP}If-None-Match: {tag}\r\n");
            let answer = self.request_with("GET", path, &known);
            assert_eq!((answer.code, answer.bytes.len()), (304, 0), "{path}");
            assert_eq!(&answer.headers["etag"], tag);
            assert_eq!(answer.headers["vary"], "accept-encoding", "{path}");
            let cache = &packed.headers["cache-control"];
            assert_eq!(&answer.headers["cache-control"], cache);
        }
        // Packed bytes are of no use to a client that does not take them now.
        for (tag, code) in tags.iter().zip([200, 304]) {
            let known = format!("If-None-Match: {tag}\r\n");
            let answer = self.request_with("GET", path, &known);
            assert_eq!(answer.code, code, "{path}");
            assert_eq!(answer.headers["etag"], tags[1]);
        }
    }

    /// Waits until the state tells about this release, it is prepared first.
    pub fn wait_for_shown(&self, seq: u64, limit: Duration) -> Duration {
        let start = Instant::now();
        loop {
            let status = self.request("GET", "/map/v1/status").body;
            let status: Value = serde_json::from_str(&status).unwrap();
            if status["seq"] == seq {
                return start.elapsed();
            }
            assert!(start.elapsed() < limit, "{seq}: {status} {}", self.log());
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Code of a refusal, its body follows the contract and tells nothing else.
    pub fn refusal(&self, method: &str, path: &str) -> (u16, String) {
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
    pub fn set_clock_back(&self, seconds: i64) {
        let file = self.edge.dir.join("state/clock.json");
        let mut time: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
        time["offset_s"] = (time["offset_s"].as_i64().unwrap() - seconds).into();
        fs::write(file.with_extension("new"), time.to_string()).unwrap();
        fs::rename(file.with_extension("new"), file).unwrap();
    }

    pub fn advance(&self, seconds: u32) {
        let clock = LabClock::open(self.edge.dir.join("state/clock.json"));
        clock.advance(seconds).unwrap();
    }
}

impl Drop for Map {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Schema of an answer from the contract.
pub fn schema(name: &str) -> Value {
    let contract = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../contracts/map.openapi.json"
    );
    let contract: Value = serde_json::from_slice(&fs::read(contract).unwrap()).unwrap();
    contract["components"]["schemas"][name].clone()
}

/// Lets everybody see the frames. The node itself does not work, so nobody asks the address.
pub fn show_frames(map: &mut Map) {
    map.edit("edge", "frames_enabled: false", "frames_enabled: true");
    map.edit("edge", "frames_public: false", "frames_public: true");
    let url = "camera_url: http://127.0.0.1:1/latest.json";
    map.edit("edge", "camera_url: null", url);
    map.restart();
}

pub fn frame(name: &str) -> Vec<u8> {
    let frames = concat!(env!("CARGO_MANIFEST_DIR"), "/src/observe/camera/frames");
    fs::read(format!("{frames}/{name}.jpg")).unwrap()
}

/// Leaves a frame on the stand as the node does.
pub fn keep_frame(map: &Map, captured_at: &str, name: &str) {
    keep_frame_in(&map.edge.root(), captured_at, name);
}

pub fn keep_frame_in(root: &Path, captured_at: &str, name: &str) {
    let bytes = frame(name);
    let sha256 = Sha256Digest::of(&bytes);
    let dir = root.join("camera");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join(format!("{sha256}.jpg")), bytes).unwrap();
    let kept = json!({
        "name": "2026-01-01__06-00-00.jpg", "captured_at": captured_at, "received_at": captured_at,
        "sha256": sha256.to_string(), "width": 64, "height": 48, "is_night": name == "night",
        "repeats": 0,
    });
    fs::write(dir.join("frame.json"), kept.to_string()).unwrap();
}

/// Other names, another zone and another cell of the same grid.
pub fn another_place(map: &Map) {
    for (from, to) in [
        ("id: area7", "id: valais"),
        ("name: Ала-Арча", "name: Валь & <b>Д’Эрен"),
        ("timezone: Asia/Bishkek", "timezone: Europe/Zurich"),
        ("id: hut", "id: dix"),
        ("name: Хижина Рацека", "name: Приют </script>"),
        ("lat: 42.53494", "lat: 42.50"),
        ("lon: 74.528937", "lon: 74.55"),
        ("elevation_m: 3370", "elevation_m: 2928.4"),
    ] {
        map.edit("project", from, to);
    }
}

pub fn set_background(map: &Map, dir: &Path) {
    let dir = format!("basemap_dir: {}", dir.display());
    map.edit("edge", "basemap_dir: null", &dir);
}

/// A copy of the built-in background with a change in its description.
pub fn copy_background(dir: &Path, change: impl FnOnce(&mut Value)) {
    let source = concat!(env!("CARGO_MANIFEST_DIR"), "/web/terrain");
    fs::create_dir_all(dir).unwrap();
    fs::copy(format!("{source}/relief.jpg"), dir.join("relief.jpg")).unwrap();
    let base = fs::read(format!("{source}/base.json")).unwrap();
    let mut base = serde_json::from_slice(&base).unwrap();
    change(&mut base);
    fs::write(dir.join("base.json"), base.to_string()).unwrap();
}
