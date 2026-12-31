#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use serde_json::{Value, json};

use ala::domain::{Mode, Quality, UtcInstant, UtcSecond};
use ala::store::{Limits, Traffic};

use super::grafana::{AnswerError, Question, Rows, read};
use super::poll::PollError;
use super::*;

const FIXTURE: &str =
    include_str!("../../../../doc/ala-archa-rust-spec-v1.0/inputs/isoc.synthetic.json");
const HELIX: &str = "KG/adygene/brndsn/d/ws1/helix";
const T: &str = "data_Temperature";
/// 2026-12-29T00:00:00Z.
const DAY: i64 = 1_798_502_400;
const MINUTE: i64 = 60;
const HOUR: i64 = 3600;

fn second(unix: i64) -> UtcSecond {
    UtcSecond::from_unix(unix).unwrap()
}

fn question() -> Question {
    Question {
        channel: HELIX.to_owned(),
        fields: [T.to_owned()].into(),
        window: (second(DAY), second(DAY + HOUR)),
    }
}

/// One series of the emulated panel: its field and host, seconds and values.
type Series = (&'static str, &'static str, Vec<(i64, Option<f64>)>);

/// The two results of the real panel, made of whole seconds.
fn reply(topic: &str, series: &[Series]) -> Value {
    let labels = |host: &str| json!({"topic": topic, "host": host});
    let rows: Vec<_> = series
        .iter()
        .map(|(field, host, points)| {
            let times: Vec<_> = points.iter().map(|(time, _)| time * 1000).collect();
            let values: Vec<_> = points.iter().map(|(_, value)| value).collect();
            json!({
                "schema": {"fields": [
                    {"name": "Time", "type": "time"},
                    {"name": field, "type": "number", "labels": labels(host)}
                ]},
                "data": {"values": [times, values], "nanos": [vec![7; points.len()], null]}
            })
        })
        .collect();
    let counts: Vec<_> = series
        .iter()
        .filter(|(_, _, points)| !points.is_empty())
        .map(|(field, host, points)| {
            let mut labels = labels(host);
            labels["_field"] = json!(field);
            labels["_start"] = json!("whatever");
            labels["_stop"] = json!("whatever");
            json!({
                "schema": {"fields": [{"name": "_value", "type": "number", "labels": labels}]},
                "data": {"values": [[points.len()]]}
            })
        })
        .collect();
    json!({"results": {
        "A": {"status": 200, "frames": rows},
        "B": {"status": 200, "frames": counts}
    }})
}

/// The fixture with the counts that the real panel adds.
fn fixture() -> Value {
    let mut answer: Value = serde_json::from_str(FIXTURE).unwrap();
    let points = vec![(DAY, None); 4];
    answer["results"]["B"] = reply(HELIX, &[(T, "heidi", points)])["results"]["B"].clone();
    answer
}

fn parsed(answer: &Value) -> Result<Rows, AnswerError> {
    read(answer.to_string().as_bytes(), &question())
}

#[test]
fn fixture_keeps_its_times_to_the_nanosecond() {
    let rows = parsed(&fixture()).unwrap();
    let (tags, samples) = rows.iter().next().unwrap();
    assert_eq!((tags.host.as_str(), tags.device.as_str()), ("heidi", ""));
    let times: Vec<_> = samples
        .iter()
        .map(|one| one.observed_at.unix_nanos().unwrap())
        .collect();
    assert_eq!(
        times,
        [
            1_798_502_400_000_000_111,
            1_798_502_400_250_000_233,
            1_798_503_000_000_000_345,
            1_798_503_600_000_000_445
        ]
    );
    let values: Vec<_> = samples.iter().map(|one| one.value.unwrap()).collect();
    assert_eq!(values, [-10.5, -10.5, -10.5, -10.6]);
    assert!(samples.iter().all(|one| !one.is_rounded));

    let mut coarse = fixture();
    let data = &mut coarse["results"]["A"]["frames"][0]["data"];
    data.as_object_mut().unwrap().remove("nanos");
    let rows = parsed(&coarse).unwrap();
    let samples = rows.values().next().unwrap();
    assert!(samples.iter().all(|one| one.is_rounded));
}

/// Every one of them has a correct part, which must not pass for the whole.
#[test]
fn damaged_answers_are_refused() {
    let column = "/results/A/frames/0/schema/fields/1";
    let data = "/results/A/frames/0/data";
    let nanos = json!([[111, 233, 345], null]);
    let cases = [
        (format!("{data}/nanos"), nanos, "parts of milliseconds"),
        (format!("{data}/nanos/0/1"), json!(1_000_000), "longer than"),
        (format!("{data}/nanos/0/1"), json!(-1), "longer than"),
        (
            format!("{data}/values/1"),
            json!([-10.5]),
            "different lengths",
        ),
        (format!("{data}/values/1/0"), json!("-10.5"), "not a number"),
        (format!("{data}/values/0/0"), json!(1.5), "whole number"),
        (
            format!("{data}/values/0/0"),
            json!((DAY + HOUR) * 1000),
            "not asked",
        ),
        (
            format!("{data}/values/0/0"),
            json!(DAY * 1000 - 1),
            "not asked",
        ),
        (
            format!("{data}/values/0/0"),
            json!(i64::MAX),
            "outside of years",
        ),
        (
            format!("{data}/values"),
            json!([[DAY * 1000]]),
            "description",
        ),
        (format!("{column}/name"), json!("data_Rain"), "not asked"),
        (format!("{column}/type"), json!("string"), "not a number"),
        (
            format!("{column}/labels/topic"),
            json!("KG/other"),
            "not asked",
        ),
        (format!("{column}/labels/host"), json!(""), "not a name"),
        (format!("{column}/labels/host"), json!("a\nb"), "not a name"),
        ("/results/A/status".to_owned(), json!(500), "status 500"),
        ("/results/A/frames".to_owned(), Value::Null, "no tables"),
        ("/results/B".to_owned(), json!({"error": "limit"}), "limit"),
        (
            "/results/B/frames".to_owned(),
            json!([]),
            "the database has 0",
        ),
        ("/results/A/frames".to_owned(), json!([]), "0 rows"),
        (
            "/results/B/frames/0/data/values/0/0".to_owned(),
            json!(5),
            "4 rows",
        ),
        (
            "/results/B/frames/0/data/values/0".to_owned(),
            json!([4, 4]),
            "count",
        ),
    ];
    for (place, value, reason) in cases {
        let mut answer = fixture();
        *answer.pointer_mut(&place).unwrap() = value;
        let error = parsed(&answer).unwrap_err().to_string();
        assert!(error.contains(reason), "{place}: {error}");
    }
    let mut truncated = fixture();
    truncated["results"]["A"]["frames"][0]["schema"]["meta"] =
        json!({"notices": [{"severity": "warning", "text": "cut off"}]});
    assert!(matches!(parsed(&truncated), Err(AnswerError::Refused(_))));
    let mut twice = fixture();
    let times = &mut twice["results"]["A"]["frames"][0]["data"];
    times["values"][0][1] = times["values"][0][0].clone();
    times["nanos"][0][1] = times["nanos"][0][0].clone();
    assert!(parsed(&twice).unwrap_err().to_string().contains("twice"));
}

#[test]
fn gaps_and_instruments_stay_visible() {
    let mut answer = fixture();
    let frame = &mut answer["results"]["A"]["frames"][0];
    frame["data"]["values"][1] = json!([null, 0, null, -10.6]);
    frame["data"]["entities"] = json!([null, {"NaN": [2]}]);
    let rows = parsed(&answer).unwrap();
    let found: Vec<_> = rows
        .values()
        .flatten()
        .map(|one| (one.value, one.qc))
        .collect();
    assert_eq!(
        found,
        [
            (None, Quality::Missing),
            (Some(0.0), Quality::Ok),
            (None, Quality::Invalid),
            (Some(-10.6), Quality::Ok)
        ]
    );

    let points = |value| vec![(DAY, Some(value))];
    let mut answer = reply(
        HELIX,
        &[(T, "heidi", points(1.0)), (T, "heidi", points(2.0))],
    );
    for result in ["A", "B"] {
        let frame = &mut answer["results"][result]["frames"][1];
        let column = usize::from(result == "A");
        frame["schema"]["fields"][column]["labels"]["sensor"] = json!("2");
    }
    let rows = parsed(&answer).unwrap();
    let devices: Vec<_> = rows.keys().map(|tags| tags.device.as_str()).collect();
    assert_eq!(devices, ["", "sensor=2"]);
}

#[test]
fn question_names_only_what_is_asked() {
    let mut question = question();
    question.fields.insert("a\"b\\".to_owned());
    let body: Value = serde_json::from_slice(&question.json().unwrap()).unwrap();
    assert_eq!(body["from"], "1798502400000");
    assert_eq!(body["to"], "1798506000000");
    let rows = body["queries"][0]["query"].as_str().unwrap();
    assert!(rows.contains(r#"r.topic == "KG/adygene/brndsn/d/ws1/helix" and (r._field == "a\"b\\" or r._field == "data_Temperature")"#));
    assert!(!rows.contains("aggregateWindow") && !rows.contains("count"));
    let counts = body["queries"][1]["query"].as_str().unwrap();
    assert_eq!(counts, format!("{rows}\n |> count()"));
}

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-isoc-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// A question as the panel sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Asked {
    topic: String,
    fields: Vec<String>,
    from: i64,
    to: i64,
}

type Respond = Box<dyn FnMut(&Asked) -> (u16, String) + Send>;

/// Answers every question by a function and remembers it.
struct Panel {
    url: String,
    asked: Arc<Mutex<Vec<Asked>>>,
}

impl Panel {
    fn new(mut respond: Respond) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        thread::spawn(move || {
            while let Ok((mut socket, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let head = String::from_utf8(request).unwrap().to_lowercase();
                assert!(
                    head.starts_with("post /api/ds/query http/1.1\r\n"),
                    "{head}"
                );
                assert!(head.contains("x-grafana-org-id: 3\r\n"));
                assert!(head.contains("content-type: application/json\r\n"));
                let length = head.split("content-length: ").nth(1).unwrap();
                let length: usize = length.lines().next().unwrap().parse().unwrap();
                let mut body = vec![0; length];
                socket.read_exact(&mut body).unwrap();
                let one = Self::understand(&serde_json::from_slice(&body).unwrap());
                let (status, answer) = respond(&one);
                seen.lock().unwrap().push(one);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n",
                    answer.len()
                );
                let _ = socket.write_all(&[head.as_bytes(), answer.as_bytes()].concat());
            }
        });
        Self { url, asked }
    }

    fn understand(body: &Value) -> Asked {
        let query = body["queries"][0]["query"].as_str().unwrap();
        let quoted = |after: &str| -> Vec<String> {
            let found = query.split(after).skip(1);
            found
                .map(|rest| rest.split('"').next().unwrap().to_owned())
                .collect()
        };
        let time = |name: &str| body[name].as_str().unwrap().parse::<i64>().unwrap() / 1000;
        Asked {
            topic: quoted("r.topic == \"").remove(0),
            fields: quoted("r._field == \""),
            from: time("from"),
            to: time("to"),
        }
    }

    fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

struct Valley {
    dir: Dir,
    poller: Poller,
    clock: Arc<AtomicI64>,
}

impl Valley {
    fn new(name: &str, panel: &Panel) -> Self {
        let dir = Dir::new(name);
        let clock = Arc::new(AtomicI64::new(0));
        let shared = Arc::clone(&clock);
        let now: crate::nwp::Now = Arc::new(move || {
            let seconds = shared.load(Ordering::SeqCst);
            UtcInstant::from_unix(seconds, 0).ok()
        });
        let limits = Limits {
            all: 5_000_000_000,
            nwp: 2_000_000,
            service: 1_000_000,
        };
        let traffic = Traffic::open(&dir.0, limits, second(0).into()).unwrap();
        let for_downloads = Arc::clone(&now);
        let downloader =
            crate::download::Downloader::plain(traffic, 80_000_000, move || for_downloads());
        let store = SnapshotStore::open(&dir.0, Mode::Shadow).unwrap();
        let stations = Stations::open(&dir.0, Mode::Shadow).unwrap();
        let mut poller = Poller::new(downloader, &panel.url, store, stations, now).unwrap();
        poller.hurry();
        Self { dir, poller, clock }
    }

    fn at(&mut self, time: i64) -> &mut Self {
        self.clock.store(time, Ordering::SeqCst);
        self
    }

    fn poll(&mut self) -> Report {
        block_on(self.poller.poll())
    }

    fn load(&mut self, from: i64, to: i64) -> Report {
        block_on(self.poller.load((second(from), second(to))))
    }

    fn known(&self) -> KnownSeries {
        let window = (second(DAY - 400 * 24 * HOUR), second(DAY + 24 * HOUR));
        self.poller.loaded(window).unwrap()
    }

    fn objects(&self) -> usize {
        fs::read_dir(self.dir.0.join("objects")).unwrap().count()
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = runtime::Builder::new_current_thread().enable_all().build();
    runtime.unwrap().block_on(work)
}

/// A measurement of every asked field every ten minutes.
fn regular(asked: &Asked) -> Value {
    let times = (asked.from..asked.to).filter(|time| time % (10 * MINUTE) == 0);
    let points: Vec<_> = times.map(|time| (time, Some(1.0))).collect();
    let field = |name: &String| STREAMS.iter().find(|one| one.field == name).unwrap().field;
    let series: Vec<_> = asked
        .fields
        .iter()
        .map(|name| (field(name), "heidi", points.clone()))
        .collect();
    reply(&asked.topic, &series)
}

fn ok(answer: &Value) -> (u16, String) {
    (200, answer.to_string())
}

/// The whole way of the fixture, twice.
#[test]
fn repeated_import_changes_nothing() {
    // The bytes of the real panel differ every time as well.
    let mut number = 0;
    let panel = Panel::new(Box::new(move |asked| {
        let mut answer = if asked.topic == HELIX {
            fixture()
        } else {
            regular(asked)
        };
        number += 1;
        answer["number"] = json!(number);
        ok(&answer)
    }));
    let mut valley = Valley::new("repeat", &panel);
    valley.at(DAY + 2 * HOUR);
    let first = valley.load(DAY, DAY + HOUR);
    assert!(first.is_complete(), "{first:?}");
    let (known, objects) = (valley.known(), valley.objects());
    let second = valley.at(DAY + 3 * HOUR).load(DAY, DAY + HOUR);
    assert_eq!((second.taken.new, second.taken.revised), (0, 0));
    assert_eq!(second.taken.known, first.taken.new);
    assert_eq!((valley.known(), valley.objects()), (known.clone(), objects));

    let (series, samples) = known
        .iter()
        .find(|(series, _)| series.channel == HELIX)
        .unwrap();
    assert_eq!(
        (series.unit.as_str(), series.station.as_str()),
        ("degC", "Adygene")
    );
    let found = density(samples);
    assert_eq!((found.samples, found.without_repeats), (4, 3));
}

/// The panel gets short questions about the topics in use, and nobody asks for the
/// useless ones.
#[test]
fn every_topic_in_use_is_asked_once() {
    let panel = Panel::new(Box::new(|asked| ok(&regular(asked))));
    let mut valley = Valley::new("topics", &panel);
    let report = valley.at(DAY + 12 * HOUR).poll();
    assert!(report.is_complete(), "{report:?}");
    let asked = panel.asked();
    let topics: Vec<_> = asked.iter().map(|one| one.topic.as_str()).collect();
    assert_eq!(
        topics,
        [
            "KG/adygene/brndsn/d/ws1/helix",
            "KG/adygene/brndsn/d/ws1/wind",
            "KG/baitik/brndsn/d/ws1/helix",
            "KG/baitik/brndsn/d/ws1/wind",
            "KG/bigalaarcha/sdstd/d/ws/s1000",
            "KG/golubina/brndsn/d/ws1/helix",
            "KG/golubina/brndsn/d/ws1/wind",
            "KG/tatyr/brndsn/d/ws1/helix",
        ]
    );
    let end = DAY + 12 * HOUR - MINUTE;
    assert!(
        asked
            .iter()
            .all(|one| (one.from, one.to) == (end - 2 * HOUR, end))
    );
    assert!(
        asked
            .iter()
            .all(|one| one.fields.iter().all(|field| field != "data_Rain"))
    );
}

/// After a break the last hours come first, the missed ones after them.
#[test]
fn missed_time_is_loaded_after_the_last_hours() {
    let panel = Panel::new(Box::new(|asked| ok(&regular(asked))));
    let mut valley = Valley::new("holes", &panel);
    valley.at(DAY).poll();
    panel.asked();
    let report = valley.at(DAY + 10 * HOUR).poll();
    assert!(report.is_complete());
    let asked = panel.asked();
    let end = DAY + 10 * HOUR - MINUTE;
    assert_eq!(asked.len(), 16);
    assert!(asked[..8].iter().all(|one| one.to == end));
    let missed = (DAY - MINUTE, end - 2 * HOUR);
    assert!(asked[8..].iter().all(|one| (one.from, one.to) == missed));
    // Nothing is left for the next one.
    valley.at(DAY + 10 * HOUR + 10 * MINUTE).poll();
    assert_eq!(panel.asked().len(), 8);

    // A long break is asked for in parts, and not all of them at once.
    let report = valley.at(DAY + 60 * 24 * HOUR).poll();
    assert!(!report.is_complete());
    let asked = panel.asked();
    assert_eq!(asked.len(), 28);
    assert!(asked.iter().all(|one| one.to - one.from <= 7 * 24 * HOUR));
    assert!(asked[8..].is_sorted_by_key(|one| std::cmp::Reverse(one.to)));
    assert_eq!(report.waiting, 8 * 9 - 20);
}

/// A wrong answer for one topic keeps its hole and does not touch the others.
#[test]
fn incomplete_answer_leaves_a_hole() {
    let is_broken = Arc::new(Mutex::new(true));
    let shared = Arc::clone(&is_broken);
    let panel = Panel::new(Box::new(move |asked| {
        let mut answer = regular(asked);
        if asked.topic == HELIX && *shared.lock().unwrap() {
            let values = &mut answer["results"]["A"]["frames"][0]["data"];
            values["nanos"][0].as_array_mut().unwrap().pop();
        }
        ok(&answer)
    }));
    let mut valley = Valley::new("incomplete", &panel);
    let report = valley.at(DAY).load(DAY - 3 * HOUR, DAY - 2 * HOUR);
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.failures[0].channel, HELIX);
    assert!(report.failures[0].reason.contains("parts of milliseconds"));
    assert!(report.stopped.is_none());
    let known = valley.known();
    assert!(known.keys().all(|series| series.channel != HELIX));
    assert!(known.keys().any(|series| series.channel != HELIX));

    // Only the broken one is asked for again.
    *is_broken.lock().unwrap() = false;
    let window = (second(DAY - 3 * HOUR), second(DAY - 2 * HOUR));
    let holes = valley.poller.holes(window);
    assert_eq!(holes, [(HELIX.to_owned(), window)]);
    assert!(valley.load(DAY - 3 * HOUR, DAY - 2 * HOUR).is_complete());
    assert!(valley.poller.holes(window).is_empty());
}

/// Rows that the database has and the answer lacks.
#[test]
fn doubtful_answers_are_asked_again() {
    // How the first answers of the topic differ from the regular ones.
    #[derive(Clone, Copy, PartialEq)]
    enum Fault {
        Short,
        Empty,
    }
    for (fault, times, is_fine, new) in [
        (Fault::Short, 1, true, 18),
        (Fault::Short, 2, false, 0),
        (Fault::Empty, 1, true, 18),
        // The station was silent, that is an answer too.
        (Fault::Empty, 2, true, 0),
    ] {
        let mut left = times;
        let panel = Panel::new(Box::new(move |asked| {
            let mut answer = regular(asked);
            if asked.topic == HELIX && left > 0 {
                left -= 1;
                if fault == Fault::Empty {
                    answer = reply(HELIX, &[]);
                } else {
                    answer["results"]["A"]["frames"]
                        .as_array_mut()
                        .unwrap()
                        .pop();
                }
            }
            ok(&answer)
        }));
        let mut valley = Valley::new("doubt", &panel);
        let report = valley.at(DAY).load(DAY - 2 * HOUR, DAY - HOUR);
        assert_eq!(report.is_complete(), is_fine);
        let known = valley.known();
        let of_helix = known.iter().filter(|(series, _)| series.channel == HELIX);
        assert_eq!(
            of_helix.map(|(_, samples)| samples.len()).sum::<usize>(),
            new
        );
        let asked = panel
            .asked()
            .iter()
            .filter(|one| one.topic == HELIX)
            .count();
        assert_eq!(asked, 2);
        let window = (second(DAY - 2 * HOUR), second(DAY - HOUR));
        assert_eq!(valley.poller.holes(window).is_empty(), is_fine);
    }
}

#[test]
fn vanished_measurements_are_checked_twice() {
    // Minutes that the next answers lack.
    let missing = Arc::new(Mutex::new(Vec::new()));
    let shared = Arc::clone(&missing);
    let panel = Panel::new(Box::new(move |asked| {
        let mut shorter = asked.clone();
        if asked.topic == HELIX {
            shorter.from += shared.lock().unwrap().pop().unwrap_or(0) * MINUTE;
        }
        ok(&regular(&shorter))
    }));
    let mut valley = Valley::new("vanished", &panel);
    let window = (DAY - 2 * HOUR, DAY - HOUR);
    valley.at(DAY).load(window.0, window.1);
    for (lacked, is_fine, withdrawn) in [
        // From the last answer to the first.
        (vec![30], true, 0),
        // The panel has a fault, each time another one.
        (vec![60, 30], false, 0),
        (vec![30, 30], true, 9),
        (vec![60, 60], true, 9),
    ] {
        *missing.lock().unwrap() = lacked;
        let report = valley.at(DAY + HOUR).load(window.0, window.1);
        assert_eq!(report.is_complete(), is_fine);
        assert_eq!(report.taken.withdrawn, withdrawn);
    }
}

/// The panel answers a question with too many rows with an error.
#[test]
fn too_many_rows_divide_the_window() {
    let panel = Panel::new(Box::new(|asked| {
        if asked.topic == HELIX && asked.to - asked.from > 2 * HOUR {
            (400, "{}".to_owned())
        } else {
            ok(&regular(asked))
        }
    }));
    let mut valley = Valley::new("divide", &panel);
    let report = valley.at(DAY).load(DAY - 9 * HOUR, DAY - HOUR);
    assert!(report.is_complete(), "{report:?}");
    let asked = panel.asked();
    let helix: Vec<_> = asked
        .iter()
        .filter(|one| one.topic == HELIX)
        .map(|one| ((one.from - DAY) / HOUR, (one.to - DAY) / HOUR))
        .collect();
    assert_eq!(
        helix,
        [
            (-9, -1),
            (-5, -1),
            (-3, -1),
            (-5, -3),
            (-9, -5),
            (-7, -5),
            (-9, -7)
        ]
    );
    let known = valley.known();
    let one = known
        .iter()
        .find(|(series, _)| series.channel == HELIX)
        .unwrap();
    assert_eq!(one.1.len(), 48);

    // One that refuses everything is not asked for every single hour.
    let panel = Panel::new(Box::new(|_| (400, "{}".to_owned())));
    let mut valley = Valley::new("refuse", &panel);
    let report = valley.at(DAY).load(DAY - 25 * HOUR, DAY - HOUR);
    assert_eq!(report.failures.len(), 8);
    assert_eq!(panel.asked().len(), 8 * 6);
    let window = (second(DAY - 25 * HOUR), second(DAY - HOUR));
    assert!(report.failures.iter().all(|one| one.window == window));
}

/// Another question to a panel that refuses access would only annoy its owners.
#[test]
fn refused_access_ends_the_poll() {
    let panel = Panel::new(Box::new(|_| (403, String::new())));
    let mut valley = Valley::new("access", &panel);
    let report = valley.at(DAY).poll();
    assert!(matches!(report.stopped, Some(PollError::Download(_))));
    assert_eq!(panel.asked().len(), 1);
    // Also the next time.
    valley.at(DAY + HOUR).poll();
    assert!(panel.asked().is_empty());
}

#[test]
fn windows_must_be_over() {
    let panel = Panel::new(Box::new(|asked| ok(&regular(asked))));
    let mut valley = Valley::new("windows", &panel);
    valley.at(DAY);
    for (from, to) in [
        (DAY - HOUR, DAY),
        (DAY - HOUR, DAY - HOUR),
        (DAY - HOUR, DAY - 2 * HOUR),
    ] {
        let report = valley.load(from, to);
        assert!(matches!(report.stopped, Some(PollError::Window)));
    }
    assert!(panel.asked().is_empty());
}

/// A new host does not continue the approved series, and nobody can overlook it.
#[test]
fn other_hosts_are_kept_apart_and_shown() {
    let panel = Panel::new(Box::new(|asked| {
        if asked.topic != HELIX {
            return ok(&reply(&asked.topic, &[]));
        }
        let points = |value| vec![(asked.from, Some(value)), (asked.from + 600, Some(value))];
        ok(&reply(
            HELIX,
            &[(T, "heidi", points(-5.0)), (T, "klara", points(99.0))],
        ))
    }));
    let mut valley = Valley::new("hosts", &panel);
    let window = (DAY - 2 * HOUR, DAY - HOUR);
    assert!(valley.at(DAY).load(window.0, window.1).is_complete());
    let known = valley.known();
    let hosts: Vec<_> = known.keys().map(|series| series.host.as_str()).collect();
    assert_eq!(hosts, ["heidi", "klara"]);
    let lines = summary(&known, (second(window.0), second(window.1)));
    let find = |text: &str| lines.iter().filter(|line| line.contains(text)).count();
    assert_eq!(
        find("heidi data_Temperature: 2 samples, 2 without repeats, 0 impossible, 1 of 1"),
        1
    );
    assert_eq!(find("klara  data_Temperature: not approved, 2 samples"), 1);
    // Every other approved series of the time is told to be silent.
    let approved = STREAMS
        .iter()
        .filter(|one| one.period.touches((second(window.0), second(window.1))));
    assert_eq!(find(": silent"), approved.count() - 1);
    // Numbers of samples, but no measurements.
    assert_eq!(find("-5") + find("99"), 0);
}
