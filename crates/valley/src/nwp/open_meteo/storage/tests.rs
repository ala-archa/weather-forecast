//! A server with parts of the real files of one run, and next to it the emulator of the API.
//! `api.json` has what the API has given for the same run.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use ala::domain::{FieldRecord, Statistic, Timing};
use ala::ingest::Excerpt;
use ala::store::Available;

use super::super::load;
use super::super::tests::{FIELDS, NEIGHBOUR, RUN as OTHER_RUN, Stand, block_on};
use super::*;
use crate::nwp::om::tests::{Remote, sample, times};

const RUN: &str = "2027-01-01T00:00:00Z";
const API: &str = include_str!("api.json");

#[derive(Debug, Clone, PartialEq)]
struct Question {
    path: String,
    range: Range<u64>,
    version: Option<String>,
}

#[derive(Default)]
struct Storage {
    /// Of the run, by the path. The others are not there.
    files: BTreeMap<String, Remote>,
    /// For all paths that contain the text.
    broken: Option<(&'static str, u16)>,
    /// Another version of this file comes after so many answers about it, as often as told.
    replaced: Option<(&'static str, usize, usize)>,
    versions: BTreeMap<String, usize>,
    asked: Vec<Question>,
}

impl Storage {
    fn respond(&mut self, question: Question) -> Vec<u8> {
        let Question {
            path,
            range,
            version,
        } = question.clone();
        self.asked.push(question);
        let error = |status: u16| format!("HTTP/1.1 {status} X\r\nContent-Length: 0\r\n\r\n");
        let broken = self.broken.filter(|(text, _)| path.contains(text));
        if let Some((_, status)) = broken.filter(|(_, status)| *status != 200) {
            return error(status).into();
        }
        let Some(file) = self.files.get(&path) else {
            return error(404).into();
        };
        let now = self.versions.entry(path.clone()).or_default();
        if let Some((text, after, times)) = &mut self.replaced
            && path.contains(*text)
            && *times > 0
            && self.asked.iter().filter(|one| one.path == path).count() > *after
        {
            (*now, *times, *after) = (*now + 1, *times - 1, *after * 2);
        }
        let tag = format!("\"{now}-1\"");
        if version.is_some_and(|version| version != tag) {
            return error(412).into();
        }
        let body = file.answer(&range);
        let status = if broken.is_some() { 200 } else { 206 };
        let head = format!(
            "HTTP/1.1 {status} X\r\nETag: {tag}\r\nContent-Length: {}\r\n\
             Content-Range: bytes {}-{}/{}\r\n\r\n",
            body.len(),
            range.start,
            range.end - 1,
            file.total
        );
        [head.as_bytes(), &body].concat()
    }
}

/// The storage and the API with one catalog.
struct Both {
    api: Stand,
    storage: Arc<Mutex<Storage>>,
    url: Url,
}

impl Both {
    fn new(name: &str) -> Self {
        let files = FILES.iter().map(|file| {
            let path = format!("/2027/01/01/0000Z/{}.om", file.name);
            (path, sample(&format!("2027010100/{}", file.name)))
        });
        let storage = Arc::new(Mutex::new(Storage {
            files: files.collect(),
            ..Storage::default()
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::clone(&storage);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let (mut request, mut byte) = (Vec::new(), [0]);
                while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let Some(path) = request.split(' ').nth(1) else {
                    continue;
                };
                let header = |name: &str| {
                    let mut lines = request.lines().filter_map(|line| line.split_once(": "));
                    let found = lines.find(|(own, _)| own.eq_ignore_ascii_case(name));
                    found.map(|(_, value)| value.to_owned())
                };
                let range = header("range").unwrap();
                let (first, last) = range["bytes=".len()..].split_once('-').unwrap();
                let question = Question {
                    path: path.to_owned(),
                    range: first.parse().unwrap()..last.parse::<u64>().unwrap() + 1,
                    version: header("if-match"),
                };
                let answer = lock(&shared).respond(question);
                let _ = socket.write_all(&answer);
            }
        });
        // A refusal is remembered by the name of the host.
        let url = Url::parse(&format!("http://localhost:{port}/")).unwrap();
        Self {
            api: Stand::new(&format!("storage-{name}")),
            storage,
            url,
        }
    }

    fn storage(&self) -> MutexGuard<'_, Storage> {
        lock(&self.storage)
    }

    fn asked(&self) -> Vec<Question> {
        std::mem::take(&mut self.storage().asked)
    }

    fn files(&self) -> Loader {
        let downloader = self.api.downloader();
        self.api.loader_at(downloader, self.url.clone()).by_files()
    }

    fn try_load(&self) -> Result<crate::nwp::Report, LoadError> {
        block_on(self.files().load(time(RUN)))
    }

    /// In both ways, with what it has said.
    fn load_any(&self, run: &str) -> (Result<crate::nwp::Report, LoadError>, Vec<String>) {
        let said = Mutex::new(Vec::new());
        let files = self.files();
        let downloader = Arc::clone(&files.route.downloader);
        let api = self.api.loader_at(downloader, self.api.url.clone());
        let ways = [files, api];
        let tell = |text| lock(&said).push(text);
        let report = block_on(load(&ways, time(run), tell));
        (report, said.into_inner().unwrap())
    }

    fn fields(&self, run: &str) -> Vec<FieldRecord> {
        let source = super::super::SOURCE.parse().unwrap();
        let fields = self.api.catalog().loaded(&source, time(run)).unwrap();
        fields
            .into_iter()
            .map(|Available { record, .. }| record)
            .collect()
    }

    fn excerpt(&self, record: &FieldRecord) -> Excerpt {
        Excerpt::decode(&self.api.store().object(record.sha256).unwrap()).unwrap()
    }

    /// The same files serve as the run before, only their starts are asked for.
    fn add_previous_run(&self) {
        let mut storage = self.storage();
        let files = storage.files.clone().into_iter();
        let files =
            files.map(|(path, file)| (path.replace("2027/01/01/00", "2026/12/31/18"), file));
        storage.files.extend(files);
    }

    /// The API has the run of the files instead of its own one.
    fn move_api(&self) {
        let hours = (0..120).map(|hour| time(RUN).checked_add(hour * HOUR_S).unwrap());
        let labels: Vec<String> = hours.map(super::super::label).collect();
        for number in 0..NODES.len() {
            self.api.change(number, |answer| {
                answer["hourly"]["time"] = serde_json::json!(labels);
            });
        }
    }

    fn assert_from_api(&self, reason: &str) {
        let (report, said) = self.load_any(RUN);
        let report = report.unwrap();
        assert!(report.is_complete() && report.new == FIELDS, "{report:?}");
        assert!(said.len() == 1 && said[0].contains(reason), "{said:?}");
        // The first revisions are of the API, so the files have left nothing behind them.
        let source = super::super::SOURCE.parse().unwrap();
        let fields = self.api.catalog().loaded(&source, time(RUN)).unwrap();
        assert_eq!(fields.len(), FIELDS);
        assert!(
            fields
                .iter()
                .all(|one| one.record.parser == "open-meteo-1" && one.revision == 1)
        );
    }

    fn change(&self, name: &str, change: impl FnOnce(&mut Remote)) {
        let path = format!("/2027/01/01/0000Z/{name}.om");
        change(self.storage().files.get_mut(&path).unwrap());
    }
}

fn time(text: &str) -> UtcSecond {
    text.parse().unwrap()
}

#[test]
fn storage_gives_the_same_run_as_the_api() {
    let both = Both::new("same");
    let report = both.try_load().unwrap();
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.new, report.known), (FIELDS, 0));
    let api: BTreeMap<String, BTreeMap<i64, Vec<f32>>> = serde_json::from_str(API).unwrap();
    let fields = both.fields(RUN);
    assert_eq!(fields.len(), FIELDS);
    assert_eq!(api.values().map(BTreeMap::len).sum::<usize>(), FIELDS);
    both.api.load();
    let other = &both.fields(OTHER_RUN)[0];
    for record in &fields {
        // The same series: only the code that has read it is another one.
        assert_eq!(record.series(), other.series());
        assert_eq!((&*record.parser, &*other.parser), (PARSER, "open-meteo-1"));
        let name = &*record.key.variable;
        let variable = VARIABLES.iter().find(|one| one.name == name).unwrap();
        assert_eq!(
            (record.key.level, record.unit),
            (variable.level, variable.unit)
        );
        let end = match record.key.timing {
            Timing::Instant(end) => end,
            Timing::Over(period, statistic) => {
                assert_eq!(period.duration_s(), HOUR_S);
                assert!(matches!(
                    statistic,
                    Statistic::Max | Statistic::Sum | Statistic::Mean
                ));
                period.end()
            }
        };
        let lead_h = (end.unix() - time(RUN).unix()) / HOUR_S;
        let excerpt = both.excerpt(record);
        let rounded = [
            "temperature_2m",
            "relative_humidity_2m",
            "surface_pressure",
            "wind_speed_10m",
            "wind_direction_10m",
        ]
        .contains(&name);
        for (own, right) in excerpt.values().iter().zip(&api[name][&lead_h]) {
            let apart = (own.unwrap() - right).abs();
            // No difference but the rounding of the API.
            let most = if rounded {
                variable.step as f32 / 2.0 + 2e-4
            } else {
                0.0
            };
            assert!(apart <= most, "{name} +{lead_h}: {own:?} {right}");
        }
    }
}

#[test]
fn errors_of_the_rounding_are_told() {
    let both = Both::new("errors");
    both.try_load().unwrap();
    let mut errors: BTreeMap<String, (f64, f64)> = BTreeMap::new();
    for record in both.fields(RUN) {
        let error = both.excerpt(&record).packing_error();
        let (low, high) = errors.entry(record.key.variable).or_insert((error, error));
        (*low, *high) = (low.min(error), high.max(error));
    }
    for (name, low, high) in [
        ("temperature_2m", 0.025, 0.025),
        // Dry air has the smallest one.
        ("relative_humidity_2m", 0.05, 0.5),
        // Ten pascals at the sea level and the temperature.
        ("surface_pressure", 0.05, 0.07),
        ("wind_speed_10m", 0.025, 0.0354),
        // A calm may have any direction.
        ("wind_direction_10m", 0.1, 180.0),
        ("wind_gusts_10m", 0.05, 0.05),
        ("precipitation", 0.05, 0.05),
        ("cloud_cover", 0.5, 0.5),
        ("shortwave_radiation", 0.5, 0.5),
        ("cape", 5.0, 5.0),
    ] {
        let (least, most) = errors[name];
        assert!(
            least >= low - 1e-3 && most <= high + 1e-3,
            "{name}: {least} {most}"
        );
    }
}

#[test]
fn only_needed_bytes_of_one_version_are_taken() {
    let both = Both::new("bytes");
    both.try_load().unwrap();
    let asked = both.asked();
    let bytes: u64 = asked
        .iter()
        .map(|one| one.range.end - one.range.start)
        .sum();
    // The start, the end, the table and four chunks of every file.
    assert_eq!(asked.len(), 70);
    assert!(bytes < 100_000, "{bytes}");
    for (number, one) in asked.iter().enumerate() {
        let is_first = number < FILES.len();
        assert_eq!(one.range == (0..3), is_first, "{one:?}");
        assert_eq!(one.version.is_none(), is_first, "{one:?}");
    }
    let spent = both.files().spent().unwrap();
    assert!(spent >= bytes, "{spent} {bytes}");
    // The fields tell which bytes they come from.
    let record = &both.fields(RUN)[0];
    let (folder, digest) = record.uri.split_once("#requests=").unwrap();
    assert_eq!(folder, format!("{}2027/01/01/0000Z/", both.url));
    let description = both.api.store().object(digest.parse().unwrap()).unwrap();
    let description: serde_json::Value = serde_json::from_slice(&description).unwrap();
    let files = description["files"].as_array().unwrap();
    assert_eq!(files.len(), FILES.len());
    assert_eq!(files[0]["etag"], "\"0-1\"");
    assert_eq!(files[0]["requests"].as_array().unwrap().len(), 7);
}

#[test]
fn whole_run_is_taken_once_in_any_way() {
    let both = Both::new("once");
    both.try_load().unwrap();
    both.asked();
    assert_eq!(both.try_load().unwrap().known, FIELDS);
    let (report, said) = both.load_any(RUN);
    assert_eq!((report.unwrap().known, said.len()), (FIELDS, 0));
    both.api.load();
    let (report, _) = both.load_any(OTHER_RUN);
    assert_eq!(report.unwrap().known, FIELDS);
    assert!(both.asked().is_empty());
}

/// A part of a run from the API does not make the files give only the rest.
#[test]
fn ways_are_not_mixed_in_a_run() {
    let both = Both::new("mixed");
    let source = super::super::SOURCE.parse().unwrap();
    both.api.change(2, |answer| {
        answer["hourly"]["cape"][41] = serde_json::Value::Null;
    });
    both.api.load();
    // Only the time in the files tells their run, so the same ones serve as the other run.
    let loader = both.files();
    let known = block_on(loader.known(time(OTHER_RUN))).unwrap();
    assert_eq!(known.len(), FIELDS - 1);
    let surfaces = loader.surfaces().unwrap();
    let received = block_on(loader.receive_files(time(RUN))).unwrap();
    assert_eq!(received.nodes.len(), surfaces.len());
    let known = known
        .into_iter()
        .map(|mut record| {
            record.key.run = time(RUN);
            record
        })
        .collect();
    // Nothing of the API counts as known, whatever times it has.
    let report = block_on(loader.keep(time(RUN), received, known)).unwrap();
    assert_eq!(report.known, 0);
    let fields = both.api.catalog().loaded(&source, time(RUN)).unwrap();
    assert!(fields.iter().all(|one| one.record.parser == PARSER));
}

#[test]
fn heights_are_the_last_ones_of_the_api() {
    let both = Both::new("heights");
    both.api.change(4, |answer| {
        answer["elevation"] = serde_json::json!(3700.0);
    });
    both.api.load();
    both.try_load().unwrap();
    let (own, api) = (&both.fields(RUN)[0], &both.fields(OTHER_RUN)[0]);
    assert_eq!(own.series(), api.series());
    let geometry = both.api.catalog().geometry(own.geometry).unwrap();
    let heights = geometry.nodes().iter().map(|one| one.surface_m);
    assert!(
        heights.eq([1569, 2399, 2434, 3608, 3700, 3731, 3400, 3527, 3662]
            .map(|height| Some(f64::from(height))))
    );
}

#[test]
fn unpublished_run_is_awaited() {
    let both = Both::new("await");
    both.add_previous_run();
    // One file is enough to wait, nothing but the starts has been taken.
    both.storage().broken = Some(("01/01/0000Z/cape", 404));
    let (report, said) = both.load_any(RUN);
    assert!(matches!(report, Err(LoadError::Unavailable)), "{report:?}");
    assert!(said.is_empty());
    assert!(both.asked().iter().all(|one| one.range == (0..3)));
    assert!(both.fields(RUN).is_empty());
    assert!(both.api.site().asked.is_empty());
}

#[test]
fn file_that_is_gone_for_good_is_not_awaited() {
    let both = Both::new("gone");
    both.add_previous_run();
    both.move_api();
    both.storage().broken = Some(("/cape.om", 404));
    both.assert_from_api("for any run");
}

/// The gap is good for the reader of the files, only the check of the whole run sees it.
#[test]
fn run_with_a_gap_is_taken_from_the_api() {
    for name in ["precipitation", "wind_u_component_10m"] {
        let both = Both::new(&format!("gap-{name}"));
        both.move_api();
        both.change(name, |file| {
            // All entries of the group with the last needed chunk become equal: the first
            // number stays, and then come steps of zero.
            let group = &mut file.parts[1].1[24 * 85..];
            let first = group[0].leading_ones() as usize + 1;
            group[first] = 0;
        });
        both.assert_from_api("3 of 9 nodes have no value");
    }
}

#[test]
fn api_replaces_the_files_that_do_not_work() {
    // The last one answers with the whole file.
    for (status, reason) in [
        (404, "for any run"),
        (403, "refused with 403"),
        (400, "unexpected answer 400"),
        (429, "too many requests"),
        (500, "answers with 500"),
        (200, "whole object"),
    ] {
        let both = Both::new(&status.to_string());
        both.storage().broken = Some(("", status));
        if status == 200 {
            let path = "/2026/12/29/0000Z/temperature_2m.om".to_owned();
            let file = sample("2027010100/temperature_2m");
            both.storage().files.insert(path, file);
        }
        let (report, said) = both.load_any(OTHER_RUN);
        let report = report.unwrap();
        assert!(report.is_complete() && report.new == FIELDS, "{status}");
        assert_eq!(said.len(), 1, "{status}");
        assert!(said[0].contains(reason), "{status}: {said:?}");
        let fields = both.fields(OTHER_RUN);
        assert!(fields.iter().all(|one| one.parser == "open-meteo-1"));
        if status == 403 {
            // The host is not asked again until the operator allows it.
            both.asked();
            assert!(both.try_load().is_err());
            assert!(both.asked().is_empty());
        }
    }
}

#[test]
fn damaged_files_leave_nothing() {
    type Change = fn(&mut Remote);
    let scale: Change = |file| {
        // The scale of the temperature, 20 becomes 0.2.
        let tail = &mut file.parts[0].1;
        let at = tail.windows(4).rposition(|one| one == 20_f32.to_le_bytes());
        tail[at.unwrap()..][..4].copy_from_slice(&0.2_f32.to_le_bytes());
    };
    let cases: [(&str, &str, Change); 5] = [
        ("temperature_2m", "is not possible", scale),
        ("cape", "a chunk is damaged", |file| {
            file.parts[2].1.pop();
            file.parts[2].1.push(0xFF);
            file.parts[2].1[1] = 0x7F;
        }),
        ("precipitation", "not an OM file", |file| {
            let end = file.parts[0].1.len();
            file.parts[0].1[end - 24] = 0;
        }),
        ("wind_gusts_10m", "another unit", |file| {
            *file = sample("2027010100/precipitation");
        }),
        ("dew_point_2m", "another run", |file| {
            *file = sample("2026123106/temperature_2m");
        }),
    ];
    for (number, (name, reason, change)) in cases.into_iter().enumerate() {
        let both = Both::new(&format!("damaged-{number}"));
        both.change(name, change);
        let error = both.try_load().unwrap_err();
        assert!(error.is_of_way(), "{name}: {error}");
        let text = error.to_string();
        assert!(
            text.contains(reason) && text.contains(name),
            "{name}: {text}"
        );
        assert!(both.fields(RUN).is_empty());
    }
}

#[test]
fn replaced_file_is_read_from_its_start_once() {
    let both = Both::new("replaced");
    both.storage().replaced = Some(("precipitation", 3, 1));
    assert_eq!(both.try_load().unwrap().new, FIELDS);
    let asked = both.asked();
    let of_it = |one: &&Question| one.path.contains("precipitation");
    let versions: Vec<_> = asked.iter().filter(of_it).map(|one| &one.version).collect();
    // Three answers, the refusal, and then the whole reading of the new version.
    assert_eq!(versions.len(), 4 + 7);
    assert_eq!(versions[4], &None);
    assert!(
        versions[5..]
            .iter()
            .all(|one| one.as_deref() == Some("\"1-1\""))
    );

    let both = Both::new("replaced-twice");
    both.storage().replaced = Some(("precipitation", 3, 2));
    let error = both.try_load().unwrap_err();
    assert!(is_replaced::<()>(&Err(error)));
    assert!(both.fields(RUN).is_empty());
}

#[test]
fn steps_have_to_be_an_hour_long() {
    let run = time(RUN);
    let at = |leads: Vec<i64>| {
        let hours = leads
            .into_iter()
            .map(|lead_h| run.checked_add(lead_h * HOUR_S));
        times(hours.map(Result::unwrap).collect())
    };
    let (instant, sum) = (&FILES[0], &FILES[6]);
    let hours = |first: i64, last: i64| (first..=last).collect::<Vec<_>>();
    assert_eq!(first_step(&at(hours(0, 90)), run, instant), Some(0));
    assert_eq!(first_step(&at(hours(-2, 95)), run, instant), Some(2));
    assert_eq!(first_step(&at(hours(1, 90)), run, sum), Some(0));
    assert_eq!(first_step(&at(hours(0, 90)), run, sum), Some(1));
    // No start, no end, a step of two hours inside and before the first sum.
    assert_eq!(first_step(&at(hours(1, 90)), run, instant), None);
    assert_eq!(first_step(&at(hours(0, 89)), run, instant), None);
    let mut without = hours(1, 91);
    without.remove(40);
    assert_eq!(first_step(&at(without), run, sum), None);
    let mut early = hours(1, 90);
    early.insert(0, -1);
    assert_eq!(first_step(&at(early), run, sum), None);
}

#[test]
fn gaps_go_through_the_formulas() {
    let values = |value: f32, error: f64| Values {
        values: vec![vec![Some(value); LEADS]; NODES.len()],
        errors: vec![error; LEADS],
    };
    let heights = NODES.map(|(_, _, height)| height);
    let mut files = [
        (-10.0, 0.025),
        (-12.0, 0.025),
        (101_325.0, 5.0),
        (3.0, 0.025),
        (-4.0, 0.025),
        (9.0, 0.05),
        (0.0, 0.05),
        (50.0, 0.5),
        (0.0, 0.5),
        (0.0, 5.0),
    ]
    .map(|(value, error)| values(value, error));
    files[1].values[2][40] = None;
    let all = as_the_api(files, &heights);
    for (number, one) in all.iter().enumerate() {
        let is_humidity = VARIABLES[number].name == "relative_humidity_2m";
        assert_eq!(one.values[2][40].is_none(), is_humidity, "{number}");
    }
    assert!((f64::from(all[4].values[0][0].unwrap()) - 323.13).abs() < 0.01);
    assert_eq!(all[3].values[0][0], Some(5.0));
    let error = check(time(RUN), &all).unwrap_err().to_string();
    assert_eq!(
        error,
        "relative_humidity_2m at +40 h: 1 of 9 nodes have no value"
    );
    for (u, v, from) in [
        (0.0, 0.0, 270.0),
        (0.0, -1.0, 360.0),
        (-1.0, 0.0, 90.0),
        (0.0, 1.0, 180.0),
        (1.0, 0.0, 270.0),
    ] {
        assert_eq!(wind_direction(u, v), from, "{u} {v}");
    }
}

/// Another way would only spend what is short for both.
#[test]
fn common_troubles_are_not_those_of_the_storage() {
    let of_way = |error| {
        LoadError::Download {
            url: String::new(),
            source: Box::new(crate::download::Failed {
                error,
                attempts: 1,
                poll_after: None,
            }),
        }
        .is_of_way()
    };
    assert!(!of_way(DownloadError::Clock));
    assert!(of_way(DownloadError::Timeout));
    for error in [LoadError::Clock, LoadError::Run, LoadError::Unavailable] {
        assert!(!error.is_of_way(), "{error}");
    }
}

/// The built-in nodes are those of one station only.
#[test]
fn nodes_of_another_station_come_from_the_api() {
    let mut both = Both::new("station");
    both.api.station = NEIGHBOUR;
    let error = both.try_load().unwrap_err();
    assert!(
        matches!(error, LoadError::NoNodes) && error.is_of_way(),
        "{error}"
    );
    assert!(both.asked().is_empty());
    both.move_api();
    both.assert_from_api("not known before the API");
    // From now on the files are enough, here for the run that the API has not given.
    let loader = both.files();
    assert_eq!(loader.surfaces().unwrap().len(), NODES.len());
    let received = block_on(loader.receive_files(time(RUN))).unwrap();
    assert_eq!(received.nodes.len(), NODES.len());
    drop(loader);
    // What the API has given there says nothing about a third place.
    both.api.station.lon = 7.66;
    let refused = both.files().surfaces();
    assert!(matches!(refused, Err(LoadError::NoNodes)));
}
