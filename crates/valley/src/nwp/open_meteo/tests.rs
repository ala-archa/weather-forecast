#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::MutexGuard;
use std::thread;

use serde_json::json;

use ala::domain::{FieldSeries, Mode};
use ala::store::{Available, Channel, Limits, Traffic};

use super::*;
use crate::download::{Downloader, Provider};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/nwp/fixtures/"
);
pub(super) const RUN: &str = "2026-12-29T00:00:00Z";
/// After all runs of the tests.
const NOW: i64 = 1_798_790_000;
/// Ten variables on 91 leads, three of them say nothing about the start.
pub(super) const FIELDS: usize = 91 * 10 - 3;
/// Latitude, longitude and height of the nodes that the provider has given on 31.12.2026
/// for the nine points, in their order.
const NODES: [(f64, f64, f64); 9] = [
    (42.425304, 74.40529, 3400.0),
    (42.425304, 74.537445, 3527.0),
    (42.425304, 74.6696, 3662.0),
    (42.495605, 74.382355, 3608.0),
    (42.495605, 74.51471, 3687.0),
    (42.495605, 74.647064, 3731.0),
    (42.7065, 74.44609, 1569.0),
    (42.636204, 74.469025, 2399.0),
    (42.636204, 74.60177, 2434.0),
];
/// A station with the same nodes around it.
pub(super) const NEIGHBOUR: LonLat = LonLat {
    lon: 74.53,
    lat: 42.54,
};
/// The hut, as the settings have it.
pub(super) const STATION: LonLat = LonLat {
    lon: 74.528937,
    lat: 42.53494,
};

fn run() -> UtcSecond {
    RUN.parse().unwrap()
}

fn now() -> Option<UtcInstant> {
    UtcInstant::from_unix(NOW, 0).ok()
}

fn fixture() -> Value {
    serde_json::from_slice(&fs::read(format!("{FIXTURES}ifs9.json")).unwrap()).unwrap()
}

/// The fixture as if it came for another node, warmer by its number.
fn answer(number: usize) -> Value {
    let mut answer = fixture();
    let (lat, lon, height) = NODES[number];
    answer["latitude"] = json!(lat);
    answer["longitude"] = json!(lon);
    answer["elevation"] = json!(height);
    for value in answer["hourly"]["temperature_2m"].as_array_mut().unwrap() {
        *value = json!(value.as_f64().unwrap().round() + number as f64);
    }
    answer
}

fn read_value(answer: &Value) -> Result<(Node, UtcSecond), AnswerError> {
    read(
        answer.to_string().as_bytes(),
        points(STATION)[CENTRAL],
        run(),
    )
}

pub(super) struct Site {
    /// Status and body for every point.
    answers: Vec<(u16, String)>,
    pub(super) asked: Vec<String>,
}

pub(super) struct Stand {
    dir: PathBuf,
    site: Arc<Mutex<Site>>,
    pub(super) url: Url,
    pub(super) station: LonLat,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Stand {
    pub(super) fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-runs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let answers = (0..9)
            .map(|number| (200, answer(number).to_string()))
            .collect();
        let site = Arc::new(Mutex::new(Site {
            answers,
            asked: Vec::new(),
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::clone(&site);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let (mut request, mut byte) = (Vec::new(), [0]);
                while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let Some(target) = request.split(' ').nth(1) else {
                    continue;
                };
                let mut site = lock(&shared);
                site.asked.push(target.to_owned());
                let number = |station| {
                    points(station).iter().position(|(lat, lon)| {
                        target.contains(&format!("latitude={lat}&longitude={lon}&"))
                    })
                };
                let point = number(STATION).or_else(|| number(NEIGHBOUR));
                let (status, body) = &site.answers[point.unwrap()];
                let length = body.len();
                let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {length}\r\n\r\n");
                let _ = socket.write_all(&[head.as_bytes(), body.as_bytes()].concat());
            }
        });
        let url = Url::parse(&format!("http://127.0.0.1:{port}/v1/forecast")).unwrap();
        Self {
            dir,
            site,
            url,
            station: STATION,
        }
    }

    pub(super) fn site(&self) -> MutexGuard<'_, Site> {
        lock(&self.site)
    }

    pub(super) fn change(&self, number: usize, change: impl FnOnce(&mut Value)) {
        let mut answer = answer(number);
        change(&mut answer);
        self.site().answers[number] = (200, answer.to_string());
    }

    fn change_all(&self, change: impl Fn(&mut Value)) {
        for number in 0..9 {
            self.change(number, &change);
        }
    }

    fn try_load(&self, run: &str) -> Result<Report, LoadError> {
        block_on(self.loader().load(run.parse().unwrap()))
    }

    pub(super) fn loader(&self) -> Loader {
        self.loader_at(self.downloader(), self.url.clone())
    }

    /// Only one may exist at a time.
    pub(super) fn downloader(&self) -> Arc<Downloader> {
        let limits = Limits {
            all: 2_000_000_000,
            nwp: 1_900_000_000,
            service: 100_000_000,
        };
        let traffic = Traffic::open(&self.dir, limits, now().unwrap()).unwrap();
        Arc::new(Downloader::plain(traffic, 800_000_000, now))
    }

    pub(super) fn loader_at(&self, downloader: Arc<Downloader>, base: Url) -> Loader {
        let route = Route {
            downloader,
            provider: Arc::new(Provider::new(
                "open_meteo",
                Channel::Nwp,
                IN_FLIGHT,
                100_000,
            )),
            base,
        };
        Loader::new(
            route,
            SOURCE.parse().unwrap(),
            self.station,
            self.store(),
            self.catalog(),
            Arc::new(now),
        )
    }

    pub(super) fn load(&self) -> Report {
        self.try_load(RUN).unwrap()
    }

    pub(super) fn store(&self) -> SnapshotStore {
        SnapshotStore::open(&self.dir, Mode::Shadow).unwrap()
    }

    pub(super) fn catalog(&self) -> Catalog {
        Catalog::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn fields(&self) -> Vec<Available> {
        let source = SOURCE.parse().unwrap();
        self.catalog().loaded(&source, run()).unwrap()
    }

    fn find(&self, name: &str, timing: Timing) -> Option<Available> {
        let mut fields = self.fields().into_iter();
        fields.find(|one| one.record.key.variable == name && one.record.key.timing == timing)
    }

    fn values(&self, record: &FieldRecord) -> Vec<Option<f32>> {
        let bytes = self.store().object(record.sha256).unwrap();
        Excerpt::decode(&bytes).unwrap().values().to_vec()
    }
}

pub(super) fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build();
    runtime.unwrap().block_on(work)
}

fn hour(lead_h: i64) -> UtcSecond {
    run().checked_add(lead_h * HOUR_S).unwrap()
}

fn at(lead_h: i64) -> Timing {
    Timing::Instant(hour(lead_h))
}

fn before(lead_h: i64, statistic: Statistic) -> Timing {
    let interval = Interval::new(hour(lead_h - 1), hour(lead_h)).unwrap();
    Timing::Over(interval, statistic)
}

#[test]
fn request_is_the_one_of_the_specification() {
    let expected = fs::read_to_string(format!("{FIXTURES}ifs9.url")).unwrap();
    let url = Url::parse(URL).unwrap();
    assert_eq!(
        request(&url, points(STATION)[CENTRAL], run()).as_str(),
        expected.trim()
    );
    let evening = "2026-12-29T18:00:00Z".parse().unwrap();
    let request = request(&url, points(STATION)[0], evening);
    assert!(request.as_str().ends_with("&run=2026-12-29T18:00"));
    let (south, middle, north) = (42.40994, 42.53494, 42.65994);
    let (west, centre, east) = (74.403937, 74.528937, 74.653937);
    let row = |lat| [(lat, west), (lat, centre), (lat, east)];
    assert_eq!(
        points(STATION).to_vec(),
        [south, middle, north].map(row).concat()
    );
}

#[test]
fn hours_after_90_are_not_used() {
    let body = fs::read(format!("{FIXTURES}ifs9.json")).unwrap();
    let (node, last_time) = read(&body, points(STATION)[CENTRAL], run()).unwrap();
    let temperature = &node.values[0];
    assert_eq!(fixture()["hourly"]["temperature_2m"][119], json!(-15.1));
    assert_eq!((node.leads, temperature.len()), (91, 91));
    assert!(temperature.iter().all(Option::is_some));
    assert_eq!(
        (temperature[0], temperature[90]),
        (Some(-18.1), Some(-19.5))
    );
    assert_eq!(last_time, hour(119));
    let SurfaceNode {
        lat,
        lon,
        surface_m,
        ..
    } = node.surface;
    assert_eq!((lat, lon, surface_m), (42.495605, 74.51471, Some(3687.0)));
}

#[test]
fn run_becomes_fields_of_nine_nodes() {
    let stand = Stand::new("run");
    let report = stand.load();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.new, report.known), (FIELDS, 0));
    let fields = stand.fields();
    assert_eq!(fields.len(), FIELDS);
    for Available { record, .. } in &fields {
        let key = &record.key;
        assert_eq!((key.access, key.run), (Access::SingleRunApi, run()));
        assert_eq!((key.grid.as_str(), key.member), ("o1280", None));
    }
    for (name, timing, level, unit, value) in [
        (
            "temperature_2m",
            at(90),
            Level::AboveGroundM(2),
            SourceUnit::Celsius,
            -20.0 + 4.0,
        ),
        (
            "surface_pressure",
            at(0),
            Level::Surface,
            SourceUnit::Hectopascal,
            638.3,
        ),
        (
            "wind_direction_10m",
            at(1),
            Level::AboveGroundM(10),
            SourceUnit::Degree,
            293.0,
        ),
        (
            "wind_gusts_10m",
            before(1, Statistic::Max),
            Level::AboveGroundM(10),
            SourceUnit::MetrePerSecond,
            3.2,
        ),
        (
            "precipitation",
            before(90, Statistic::Sum),
            Level::Surface,
            SourceUnit::Millimetre,
            0.0,
        ),
        (
            "shortwave_radiation",
            before(1, Statistic::Mean),
            Level::Surface,
            SourceUnit::WattPerSquareMetre,
            0.0,
        ),
    ] {
        let record = stand.find(name, timing).unwrap().record;
        assert_eq!((record.key.level, record.unit), (level, unit), "{name}");
        // The order of the grid is from the north, the centre is the fifth there.
        assert_eq!(stand.values(&record)[4], Some(value), "{name}");
    }
    // The tail that has come is not in the catalog.
    assert!(stand.find("temperature_2m", at(91)).is_none());
}

#[test]
fn values_stay_at_the_height_of_the_model() {
    let stand = Stand::new("height");
    stand.load();
    let record = stand.find("temperature_2m", at(0)).unwrap().record;
    let geometry = stand.catalog().geometry(record.geometry).unwrap();
    assert!(geometry.allows_correction());
    let nodes = geometry.nodes().iter();
    let nodes: Vec<_> = nodes
        .map(|node| (node.lat, node.lon, node.surface_m.unwrap()))
        .collect();
    let order = [6, 7, 8, 3, 4, 5, 0, 1, 2];
    assert_eq!(nodes, order.map(|number| NODES[number]));
    let expected = order.map(|number| Some(-18.0 + number as f32));
    assert_eq!(stand.values(&record), expected);
    assert!(
        stand
            .site()
            .asked
            .iter()
            .all(|one| one.contains("&elevation=nan&"))
    );
}

#[test]
fn fields_tell_where_they_come_from() {
    let stand = Stand::new("origin");
    stand.load();
    let record = stand.find("cape", at(3)).unwrap().record;
    let (url, digest) = record.uri.split_once("#requests=").unwrap();
    assert_eq!(
        url,
        request(&stand.url, points(STATION)[CENTRAL], run()).as_str()
    );
    let description = stand.store().object(digest.parse().unwrap()).unwrap();
    let description: Value = serde_json::from_slice(&description).unwrap();
    assert_eq!(description["run"], json!(RUN));
    assert_eq!(description["last_used_time"], json!("2027-01-01T18:00:00Z"));
    let requests = description["requests"].as_array().unwrap();
    assert_eq!(requests.len(), 9);
    assert_eq!(requests[CENTRAL]["url"], json!(url));
    assert_eq!(requests[0]["last_time"], json!("2027-01-02T23:00:00Z"));
    let body = stand.site().answers[0].1.clone();
    let digest = Sha256Digest::of(body.as_bytes()).to_string();
    assert_eq!(requests[0]["sha256"], json!(digest));
}

#[test]
fn whole_run_is_not_asked_for_again() {
    let stand = Stand::new("again");
    stand.load();
    let report = stand.load();
    assert_eq!((report.new, report.known), (0, FIELDS));
    assert!(report.is_complete());
    assert_eq!(stand.site().asked.len(), 9);
}

#[test]
fn empty_answers_leave_nothing() {
    let stand = Stand::new("empty");
    let without_times = |answer: &mut Value| {
        for values in answer["hourly"].as_object_mut().unwrap().values_mut() {
            *values = json!([]);
        }
    };
    let without_values = |answer: &mut Value| {
        for (name, values) in answer["hourly"].as_object_mut().unwrap() {
            if name != "time" {
                *values = json!(vec![Value::Null; 120]);
            }
        }
    };
    let is_empty = |error: &LoadError| {
        matches!(
            error,
            LoadError::Answer {
                source: AnswerError::Empty,
                ..
            }
        )
    };
    stand.change_all(without_times);
    assert!(is_empty(&stand.try_load(RUN).unwrap_err()));
    stand.change_all(without_values);
    assert!(is_empty(&stand.try_load(RUN).unwrap_err()));
    let whole = answer(0).to_string();
    for body in ["", "{}", "[]", &whole[..whole.len() / 2]] {
        stand.site().answers[0] = (200, body.to_owned());
        let error = stand.try_load(RUN).unwrap_err();
        let is_unreadable = matches!(
            error,
            LoadError::Answer {
                source: AnswerError::Json(_),
                ..
            }
        );
        assert!(is_unreadable, "{body}: {error}");
    }
    assert!(stand.fields().is_empty());
}

#[test]
fn absent_run_is_not_replaced() {
    let stand = Stand::new("absent");
    let reason = r#"{"reason":"The requested model run is not available.","error":true}"#;
    stand.site().answers[0] = (400, reason.to_owned());
    let error = stand.try_load(RUN).unwrap_err();
    assert!(matches!(error, LoadError::Unavailable), "{error}");
    assert_eq!(stand.site().asked.len(), 1);
    assert!(stand.fields().is_empty());
    let error = stand.try_load("2026-12-29T03:00:00Z").unwrap_err();
    assert!(matches!(error, LoadError::Run), "{error}");
    assert_eq!(stand.site().asked.len(), 1);
}

#[test]
fn known_run_tells_whether_the_request_is_right() {
    let stand = Stand::new("probe");
    let has = || block_on(stand.loader().has(run()));
    assert!(has().unwrap());
    assert_eq!(stand.site().asked.len(), 1);
    stand.site().answers[CENTRAL] = (400, String::new());
    assert!(!has().unwrap());
    stand.site().answers[CENTRAL] = (403, String::new());
    assert!(has().is_err());
    assert!(stand.fields().is_empty());
}

#[test]
fn run_is_kept_only_with_all_nodes() {
    let stand = Stand::new("nodes");
    stand.site().answers[8] = (404, String::new());
    let error = stand.try_load(RUN).unwrap_err();
    assert!(matches!(error, LoadError::Download { .. }), "{error}");
    assert!(stand.fields().is_empty());
    stand.change(8, |_| {});
    assert_eq!(stand.load().new, FIELDS);
}

#[test]
fn hours_count_from_the_run_and_not_from_the_first_time() {
    let evening: UtcSecond = "2026-12-29T18:00:00Z".parse().unwrap();
    let body = fixture().to_string();
    let (node, _) = read(body.as_bytes(), points(STATION)[CENTRAL], evening).unwrap();
    let temperature = &fixture()["hourly"]["temperature_2m"];
    for lead_h in [0, 1, 90] {
        let value = node.values[0][lead_h].map(|value| json!(value.to_string()));
        let expected = temperature[18 + lead_h].as_f64().unwrap() as f32;
        assert_eq!(value, Some(json!(expected.to_string())), "+{lead_h}");
    }
    assert_eq!(node.leads, 91);
    // It begins later, so it is another run.
    let night = "2026-12-28T18:00:00Z".parse().unwrap();
    let error = read(body.as_bytes(), points(STATION)[CENTRAL], night).unwrap_err();
    assert!(matches!(error, AnswerError::Run), "{error}");
}

#[test]
fn told_run_has_to_be_the_asked_one() {
    let mut answer = fixture();
    for told in ["2026-12-29T00:00", "2026-12-29T00:00:00Z"] {
        answer["run"] = json!(told);
        assert!(read_value(&answer).is_ok(), "{told}");
    }
    for told in [json!("2026-12-28T18:00"), json!(1_798_502_400)] {
        answer["run"] = told;
        let error = read_value(&answer).unwrap_err();
        assert!(matches!(error, AnswerError::Run), "{error}");
    }
}

#[test]
fn unexpected_answers_are_refused() {
    type Change = fn(&mut Value);
    let cases: [(&str, Change); 15] = [
        ("not in UTC", |answer| {
            answer["utc_offset_seconds"] = json!(21_600);
        }),
        ("not in UTC", |answer| {
            answer["timezone"] = json!("Asia/Bishkek");
        }),
        ("wrong unit of temperature_2m", |answer| {
            answer["hourly_units"]["temperature_2m"] = json!("°F");
        }),
        ("wrong unit of wind_gusts_10m", |answer| {
            answer["hourly_units"]["wind_gusts_10m"] = json!("km/h");
        }),
        ("wrong unit of cape", |answer| {
            answer["hourly_units"]
                .as_object_mut()
                .unwrap()
                .remove("cape");
        }),
        ("cape is absent", |answer| {
            answer["hourly"].as_object_mut().unwrap().remove("cape");
        }),
        ("cape has another number", |answer| {
            answer["hourly"]["cape"].as_array_mut().unwrap().pop();
        }),
        ("not every hour", |answer| {
            answer["hourly"]["time"][5] = json!("2026-12-29T04:00");
        }),
        ("not every hour", |answer| {
            answer["hourly_units"]["time"] = json!("unixtime");
        }),
        ("wrong time", |answer| {
            answer["hourly"]["time"][5] = json!("2026-12-29");
        }),
        // A node of the grid with the step of a quarter of a degree.
        ("not a node", |answer| {
            answer["latitude"] = json!(42.5);
            answer["longitude"] = json!(74.5);
        }),
        // A real node next to the nearest ones.
        ("not the nearest", |answer| {
            answer["longitude"] = json!(74.382355);
        }),
        ("not the nearest", |answer| {
            answer["latitude"] = json!(42.425304);
            answer["longitude"] = json!(74.537445);
        }),
        ("cannot be read", |answer| {
            answer["elevation"] = Value::Null;
        }),
        ("cannot be read", |answer| {
            answer["hourly"]["cape"][7] = json!("12");
        }),
    ];
    for (reason, change) in cases {
        let mut answer = fixture();
        change(&mut answer);
        let error = read_value(&answer).unwrap_err().to_string();
        assert!(error.contains(reason), "{reason}: {error}");
    }
}

#[test]
fn gap_is_asked_for_again_and_good_values_stay() {
    let stand = Stand::new("gap");
    stand.change(2, |answer| {
        answer["hourly"]["temperature_2m"][40] = Value::Null;
        answer["hourly"]["cape"][41] = json!(-9999.0);
    });
    let report = stand.load();
    assert_eq!((report.new, report.rejected), (FIELDS, 2));
    assert!(!report.is_complete());
    let gap = stand.find("temperature_2m", at(40)).unwrap().record;
    assert_eq!(gap.rejection.as_deref(), Some("1 of 9 nodes have no value"));
    assert_eq!(stand.values(&gap)[8], None);
    assert!(
        stand
            .find("cape", at(41))
            .unwrap()
            .record
            .rejection
            .is_some()
    );

    // Now the gap is at another hour, where a good value is known.
    stand.change(2, |answer| {
        answer["hourly"]["temperature_2m"][50] = Value::Null;
    });
    let report = stand.load();
    assert_eq!((report.new, report.known), (2, FIELDS - 2));
    assert!(report.is_complete(), "{report:?}");
    let filled = stand.find("temperature_2m", at(40)).unwrap();
    assert_eq!((filled.revision, filled.record.rejection), (2, None));
    let good = stand.find("temperature_2m", at(50)).unwrap();
    assert_eq!((good.revision, good.record.rejection), (1, None));
}

#[test]
fn short_run_is_continued() {
    let stand = Stand::new("short");
    let cut = |answer: &mut Value| {
        for values in answer["hourly"].as_object_mut().unwrap().values_mut() {
            values.as_array_mut().unwrap().truncate(61);
        }
    };
    stand.change_all(cut);
    let report = stand.load();
    assert_eq!(
        (report.new, report.unpublished_from.clone()),
        (FIELDS - 300, [(None, 61)].into())
    );
    assert!(!report.is_complete());
    stand.change_all(|_| {});
    let report = stand.load();
    assert_eq!((report.new, report.known), (300, FIELDS - 300));
    assert!(report.is_complete());
    // Half of the nodes from one state of the run and half from another one.
    let stand = Stand::new("uneven");
    stand.change(8, cut);
    let error = stand.try_load(RUN).unwrap_err();
    assert!(matches!(error, LoadError::Conflict(_)), "{error}");
    assert!(stand.fields().is_empty());
}

#[test]
fn same_node_of_two_points_is_one() {
    let stand = Stand::new("same");
    let first = answer(0).to_string();
    // Its longitude is near enough to the second point too.
    stand.site().answers[1] = (200, first);
    let report = stand.load();
    assert!(report.is_complete(), "{report:?}");
    let record = stand.find("temperature_2m", at(0)).unwrap().record;
    let geometry = stand.catalog().geometry(record.geometry).unwrap();
    assert_eq!(geometry.nodes().len(), 8);
    assert_eq!(stand.values(&record).len(), 8);

    let stand = Stand::new("two");
    let mut other = answer(0);
    other["hourly"]["cape"][3] = json!(10.0);
    stand.site().answers[1] = (200, other.to_string());
    let error = stand.try_load(RUN).unwrap_err();
    assert!(matches!(error, LoadError::Conflict(_)), "{error}");
    assert!(stand.fields().is_empty());
}

#[test]
fn new_model_surface_starts_a_new_series() {
    let stand = Stand::new("surface");
    // An unfinished run, otherwise it is not asked for again.
    let with_gap = |answer: &mut Value| answer["hourly"]["cape"][90] = Value::Null;
    stand.change_all(with_gap);
    stand.load();
    let series = |one: &Available| -> FieldSeries { one.record.series() };
    let old = stand.find("temperature_2m", at(0)).unwrap();
    stand.change(CENTRAL, |answer| answer["elevation"] = json!(3700.0));
    let report = stand.load();
    // All values belong to the new surface, also those that have not changed.
    assert_eq!((report.new, report.known), (FIELDS, 0));
    let new = stand.find("temperature_2m", at(0)).unwrap();
    assert_eq!(new.record.key, old.record.key);
    assert_eq!(new.revision, 2);
    assert_ne!(series(&new), series(&old));
}

#[test]
fn nodes_have_their_numbers_in_the_grid() {
    // Rows from the pole to the first one and from it to the node.
    let place = |lat, lon| Place::of(lat, lon).map(|place| place.index);
    let number = |row: u32, column: u32| (1..row).map(|row| 4 * row + 16).sum::<u32>() + column;
    let expected = [
        (677, 563),
        (677, 564),
        (677, 565),
        (676, 562),
        (676, 563),
        (676, 564),
        (673, 560),
        (674, 561),
        (674, 562),
    ];
    for ((lat, lon, _), (row, column)) in NODES.into_iter().zip(expected) {
        assert_eq!(place(lat, lon), Some(number(row, column)), "{lat} {lon}");
    }
    let west = 360.0 - 74.51471;
    assert_eq!(place(42.495605, 0.0), Some(number(676, 0)));
    assert_eq!(place(42.495605, -west), place(42.495605, 74.51471));
    for (lat, lon) in [
        (42.4957, 74.51471),
        (42.495605, 74.5148),
        (-42.495605, 74.51471),
        (90.0, 0.0),
        (f64::NAN, 0.0),
    ] {
        assert_eq!(place(lat, lon), None, "{lat} {lon}");
    }
}

#[test]
fn every_unit_comes_back_from_its_text() {
    for variable in &VARIABLES {
        let unit = variable.unit;
        assert_eq!(unit.to_string().parse::<SourceUnit>().unwrap(), unit);
    }
}

#[test]
fn forecast_reads_what_is_loaded() {
    let model = ala::ingest::MODELS.iter().find(|one| one.source == SOURCE);
    let model = model.unwrap();
    let mut fields = model.moments();
    fields.extend([model.water(), model.gust()]);
    for field in fields {
        let is_it = |one: &&Variable| (one.name, one.level) == (field.variable, field.level);
        let own = VARIABLES.iter().find(is_it).unwrap();
        assert!(field.quantity.convert(1.0, own.unit).is_some(), "{field:?}");
        assert!(field.leads.all().eq(0..=LAST_LEAD_H));
    }
}

/// The nodes of a place do not serve another one, and a small correction changes nothing.
#[test]
fn nodes_belong_to_their_station() {
    let nodes = NODES.map(|(lat, lon, height)| SurfaceNode {
        index: 0,
        lat,
        lon,
        surface_m: Some(height),
    });
    let at = |lon, lat| points(LonLat { lon, lat });
    assert!(is_around(&points(STATION), &nodes));
    assert!(is_around(&points(NEIGHBOUR), &nodes));
    assert!(!is_around(&points(STATION), &nodes[..6]));
    assert!(!is_around(&at(74.9, 42.53494), &nodes));
    assert!(!is_around(&at(74.528937, 42.8), &nodes));
    assert!(!is_around(&at(7.66, 45.98), &nodes));

    // The same run is loaded anew for another station.
    let mut stand = Stand::new("station");
    stand.load();
    stand.station.lon = 7.66;
    let known = block_on(stand.loader().known(run())).unwrap();
    assert!(known.is_empty());
    stand.station = STATION;
    let known = block_on(stand.loader().known(run())).unwrap();
    assert_eq!(known.len(), FIELDS);
}

#[test]
fn request_follows_the_station() {
    let settings = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/weather-forecast-"
    );
    let file = |name: &str| format!("{settings}{name}.yaml");
    let config = ala::config::load_valley(file("project").as_ref(), file("valley").as_ref());
    let station = config.unwrap().project.station.location();
    assert_eq!(station, STATION);
    let other = points(LonLat {
        lon: -118.292_345_678,
        lat: 36.578_5,
    });
    assert_eq!(other[CENTRAL], (36.5785, -118.292_346));
    assert_eq!(other[0], (36.4535, -118.417_346));
}
