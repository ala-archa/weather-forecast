use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::Instant;

use super::*;

// Drawn for the tests: a sky and a slope, the same by infrared light with a faint tint and
// a red lamp, without colours at all, and in several passes.
pub const DAY: &[u8] = include_bytes!("frames/day.jpg");
const LATER: &[u8] = include_bytes!("frames/later.jpg");
pub const NIGHT: &[u8] = include_bytes!("frames/night.jpg");
pub const GRAY: &[u8] = include_bytes!("frames/gray.jpg");
pub const PROGRESSIVE: &[u8] = include_bytes!("frames/progressive.jpg");

const FIRST: &str = "2026-12-31__22-10-01.jpg";
const SECOND: &str = "2026-12-31__22-15-01.jpg";
const FIRST_TIME: &str = "2026-12-31T22:10:01+06:00";
const SECOND_TIME: &str = "2026-12-31T22:15:01+06:00";

#[derive(Default)]
struct Shown {
    answers: BTreeMap<String, Vec<u8>>,
    asked: Vec<String>,
}

/// The server of the hut and a camera thread without its thread.
struct Stand {
    shown: Arc<Mutex<Shown>>,
    camera: Camera,
    now: UtcInstant,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.camera.dir);
    }
}

fn serve(shown: Arc<Mutex<Shown>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().unwrap().unwrap();
            while !lines.next().unwrap().unwrap().is_empty() {}
            let path = first.split(' ').nth(1).unwrap().to_owned();
            let mut shown = shown.lock().unwrap();
            let answer = shown.answers.get(&path);
            let mut bytes = match answer {
                Some(body) => format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len()),
                None => "HTTP/1.1 404 No\r\nContent-Length: 0\r\n\r\n".to_owned(),
            }
            .into_bytes();
            bytes.extend(answer.into_iter().flatten());
            // The client may stop reading.
            let _ = stream.write_all(&bytes);
            shown.asked.push(path);
        }
    });
    format!("http://{address}/webcam/latest.json")
}

fn camera(name: &str, url: &str) -> Camera {
    let dir = format!("edge-camera-{}-{name}", std::process::id());
    let dir = std::env::temp_dir().join(dir);
    let _ = fs::remove_dir_all(&dir);
    Camera {
        url: LocalUrl::parse(url).unwrap(),
        fetcher: Fetcher::new(Duration::from_millis(500)).unwrap(),
        dir,
        reserve: 0,
        term: Term {
            clock_error_s: 120,
            ttl_s: 6 * 3600,
        },
        last: None,
        problem: None,
        is_current: false,
    }
}

impl Stand {
    fn new(name: &str) -> Self {
        let shown = Arc::<Mutex<Shown>>::default();
        let url = serve(Arc::clone(&shown));
        Self {
            shown,
            camera: camera(name, &url),
            now: "2026-12-31T16:16:00Z".parse().unwrap(),
        }
    }

    fn describe(&self, text: &str) {
        let mut shown = self.shown.lock().unwrap();
        let path = "/webcam/latest.json".to_owned();
        shown.answers.insert(path, text.into());
    }

    fn show(&self, name: &str, captured_at: &str, bytes: &[u8]) {
        self.describe(&format!(
            r#"{{"contract_version":1,"captured_at":"{captured_at}","frame":"{name}"}}"#
        ));
        let mut shown = self.shown.lock().unwrap();
        let path = format!("/webcam/frame/{name}");
        shown.answers.insert(path, bytes.to_vec());
    }

    fn take(&mut self) -> Result<(), String> {
        let now = self.now;
        let taken = self.camera.take(|| Some(now));
        taken.map_err(|error| error.to_string())
    }

    /// What another start of the node would find.
    fn kept(&self) -> Kept {
        let kept = self.camera.kept().unwrap().unwrap();
        assert_eq!(self.camera.last.as_ref(), Some(&kept));
        kept
    }

    fn asked(&self) -> Vec<String> {
        std::mem::take(&mut self.shown.lock().unwrap().asked)
    }
}

fn files(dir: &Path) -> Vec<String> {
    let entries = fs::read_dir(dir).unwrap();
    let mut names: Vec<_> = entries
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn only_the_last_frame_is_kept() {
    let mut stand = Stand::new("last");
    assert_eq!(stand.camera.kept().unwrap(), None);
    stand.show(FIRST, FIRST_TIME, DAY);
    stand.take().unwrap();
    let expected = Kept {
        name: FIRST.into(),
        captured_at: "2026-12-31T16:10:01Z".parse().unwrap(),
        received_at: stand.now,
        sha256: Sha256Digest::of(DAY),
        width: 64,
        height: 48,
        is_night: false,
        repeats: 0,
    };
    assert_eq!(stand.kept(), expected);
    let name = format!("/webcam/frame/{FIRST}");
    assert_eq!(stand.asked(), ["/webcam/latest.json", &name]);

    // What a power loss has left goes away with the next frame.
    fs::write(stand.camera.dir.join(".tmp-frame.json"), "half").unwrap();
    stand.show(SECOND, SECOND_TIME, NIGHT);
    stand.take().unwrap();
    let kept = stand.kept();
    assert_eq!((kept.name.as_str(), kept.is_night), (SECOND, true));
    assert_eq!(files(&stand.camera.dir), [kept.file().as_str(), KEPT]);
    assert_eq!(fs::read(stand.camera.dir.join(kept.file())).unwrap(), NIGHT);
}

#[test]
fn unchanged_picture_is_not_a_new_frame() {
    let mut stand = Stand::new("repeat");
    stand.show(FIRST, FIRST_TIME, DAY);
    stand.take().unwrap();
    let first = stand.kept();
    stand.asked();
    stand.take().unwrap();
    // The name is enough, the picture is not asked for again.
    assert_eq!(stand.asked(), ["/webcam/latest.json"]);
    assert_eq!(stand.kept().repeats, 1);
    // The camera hangs, but its server gives new names and times.
    stand.show(SECOND, SECOND_TIME, DAY);
    stand.take().unwrap();
    let again = Kept {
        name: SECOND.into(),
        repeats: 2,
        ..first
    };
    assert_eq!(stand.kept(), again);
    stand.show(
        "2026-12-31__22-15-31.jpg",
        "2026-12-31T22:15:31+06:00",
        LATER,
    );
    stand.take().unwrap();
    assert_eq!(stand.kept().repeats, 0);
}

#[test]
fn time_of_the_frames_never_goes_back() {
    let mut stand = Stand::new("time");
    stand.show(SECOND, SECOND_TIME, DAY);
    stand.take().unwrap();
    let kept = stand.kept();
    for time in [FIRST_TIME, SECOND_TIME] {
        stand.show(FIRST, time, LATER);
        assert!(stand.take().unwrap_err().contains("older"));
    }
    // Two minutes of the difference between clocks are allowed, not a second more.
    stand.show(FIRST, "2026-12-31T22:18:01+06:00", LATER);
    assert!(stand.take().unwrap_err().contains("future"));
    assert_eq!(stand.kept(), kept);
    stand.show(FIRST, "2026-12-31T22:18:00+06:00", LATER);
    stand.take().unwrap();
    assert_eq!(stand.kept().sha256, Sha256Digest::of(LATER));

    // That frame was taken by a clock which ran ahead and is right now.
    stand.now = "2026-12-31T16:15:30Z".parse().unwrap();
    stand.show(SECOND, SECOND_TIME, NIGHT);
    stand.take().unwrap();
    assert!(stand.kept().is_night);

    let unknown = stand.camera.take(|| None).unwrap_err();
    assert!(matches!(unknown, CameraError::Clock));
}

#[test]
fn frame_grows_out_of_date() {
    let mut stand = Stand::new("old");
    stand.show(FIRST, "2026-12-31T16:15:59+06:00", DAY);
    assert!(stand.take().unwrap_err().contains("out of date"));
    assert!(!stand.camera.dir.exists());
    stand.show(FIRST, "2026-12-31T16:16:00+06:00", DAY);
    let mut look = |now: &str| {
        let now = Some(now.parse().unwrap());
        stand.camera.look(|| now);
        assert_eq!(stand.camera.problem, None);
        stand.camera.is_current
    };
    assert!(look("2026-12-31T16:16:00Z"));
    assert!(!look("2026-12-31T16:16:01Z"));
    // It stays on the disk, only it does not count.
    assert_eq!(stand.kept().repeats, 1);
}

#[test]
fn bad_frames_leave_the_last_good_one() {
    let mut stand = Stand::new("bad");
    stand.show(FIRST, FIRST_TIME, DAY);
    stand.take().unwrap();
    let kept = stand.kept();
    let large = [LATER, &vec![0; FRAME_MAX_BYTES]].concat();
    for (bytes, reason) in [
        (&LATER[..LATER.len() / 2], "damaged"),
        (b"<html></html>", "not a JPEG"),
        (b"", "not a JPEG"),
        (&large, "larger than"),
    ] {
        stand.show(SECOND, SECOND_TIME, bytes);
        let error = stand.take().unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert_eq!(stand.kept(), kept);
    }
    stand.show(SECOND, SECOND_TIME, LATER);
    let frame = format!("/webcam/frame/{SECOND}");
    stand.shown.lock().unwrap().answers.remove(&frame);
    assert!(stand.take().unwrap_err().contains("404"));

    stand.show(SECOND, SECOND_TIME, LATER);
    stand.camera.reserve = u64::MAX;
    assert!(stand.take().unwrap_err().contains("space"));
    assert_eq!(stand.kept(), kept);
    assert_eq!(files(&stand.camera.dir), [kept.file().as_str(), KEPT]);
    stand.camera.reserve = 0;
    stand.take().unwrap();
    assert_eq!(stand.kept().sha256, Sha256Digest::of(LATER));
}

#[test]
fn names_that_lead_elsewhere_are_not_asked_for() {
    let mut stand = Stand::new("names");
    for name in [
        "",
        "../secret.jpg",
        "//10.0.0.9/a.jpg",
        "http://10.0.0.9/frame.jpg",
        "2026-12-31__22-10-01.png",
        "2026-12-31__22-10-01.jpg?a",
        "2026-12-31/22-10-01.jpg",
        "2026-12-31__22-10-0a.jpg",
        "../../-31__22-10-01.jpg",
    ] {
        stand.show(name, FIRST_TIME, DAY);
        assert!(stand.take().unwrap_err().contains("name"), "{name}");
        assert_eq!(stand.asked(), ["/webcam/latest.json"]);
    }
    // Right in everything but its size.
    let huge = format!(
        r#"{{"contract_version":1,"captured_at":"{FIRST_TIME}","frame":"{FIRST}","more":"{}"}}"#,
        "x".repeat(DESCRIPTION_MAX_BYTES)
    );
    for text in [
        "",
        "[]",
        r#"{"contract_version":1,"frame":"2026-12-31__22-10-01.jpg"}"#,
        r#"{"contract_version":1,"captured_at":null,"frame":"2026-12-31__22-10-01.jpg"}"#,
        r#"{"contract_version":1,"captured_at":"now","frame":"2026-12-31__22-10-01.jpg"}"#,
        r#"{"contract_version":2,"captured_at":"2026-12-31T22:10:01+06:00",
            "frame":"2026-12-31__22-10-01.jpg"}"#,
        &huge,
    ] {
        stand.describe(text);
        assert!(stand.take().is_err(), "{text}");
        assert_eq!(stand.asked(), ["/webcam/latest.json"]);
    }
    assert!(!stand.camera.dir.exists());
}

#[test]
fn silent_server_is_left_in_time() {
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest.json", silent.local_addr().unwrap());
    let mut camera = camera("silent", &url);
    let started = Instant::now();
    let now = "2026-12-31T16:16:00Z".parse().unwrap();
    let error = camera.take(|| Some(now)).unwrap_err();
    assert!(matches!(error, CameraError::Fetch(FetchError::Timeout)));
    assert!(started.elapsed() < Duration::from_secs(5));
    drop(silent);
    let error = camera.take(|| Some(now)).unwrap_err().to_string();
    assert!(error.contains("no connection"), "{error}");
    assert!(!error.contains("127.0.0.1"), "{error}");
}

#[test]
fn damaged_files_are_only_replaced() {
    let mut stand = Stand::new("damaged");
    stand.show(FIRST, FIRST_TIME, DAY);
    stand.take().unwrap();
    let file = stand.camera.dir.join(stand.kept().file());
    fs::write(&file, LATER).unwrap();
    assert!(matches!(stand.camera.kept(), Err(CameraError::Damaged)));
    fs::remove_file(&file).unwrap();
    assert!(matches!(stand.camera.kept(), Err(CameraError::Io(_))));
    fs::write(stand.camera.dir.join(KEPT), "{}").unwrap();
    assert!(matches!(stand.camera.kept(), Err(CameraError::Damaged)));

    // As after another start of the node.
    stand.camera.last = None;
    stand.camera.open();
    assert_eq!(stand.camera.last, None);
    stand.take().unwrap();
    let kept = stand.kept();
    stand.camera.last = None;
    stand.camera.open();
    assert_eq!(stand.camera.last, Some(kept));
}
