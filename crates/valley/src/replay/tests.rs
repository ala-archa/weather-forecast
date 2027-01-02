use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Level, Origin, Quality, SourceUnit,
    StationSample, StationSeries, SurfaceNode, Timing,
};
use ala::ingest::{Excerpt, isoc};
use ala::store::{Admission, Ledger, StationAnswer, Stations};
use ala::wire::{Name, Page, Sample};

use super::*;
use crate::candidates::Worker;
use crate::hut::tests::{Root, config, icon};

pub fn hour(number: i64) -> UtcHour {
    let first: UtcHour = "2026-12-29T00:00:00Z".parse().unwrap();
    first.checked_add(number).unwrap()
}

fn minute(number: i64, minutes: i64) -> UtcInstant {
    UtcInstant::from(hour(number).start())
        .shifted(minutes * 60)
        .unwrap()
}

/// State of a valley that has worked for some hours.
pub struct Valley {
    pub config: Loaded<ValleySettings>,
    store: SnapshotStore,
    catalog: Catalog,
    archive: Archive,
    stations: Stations,
    log: ForecastLog,
    samples: u64,
    root: Root,
}

impl Valley {
    fn new(name: &str) -> Self {
        let root = Root::new(&format!("replay-{name}"));
        let mut config = config(&root);
        // What was measured stays with the stream that the directory was made for.
        config.node.stream = "a-later-one".parse().unwrap();
        let mode = config.node.mode;
        Self {
            store: SnapshotStore::open(&root.0, mode).unwrap(),
            catalog: Catalog::open(&root.0, mode).unwrap(),
            archive: Archive::open(&root.0, config.node.state_stream.clone()).unwrap(),
            stations: Stations::open(&root.0, mode).unwrap(),
            log: ForecastLog::open(&root.0).unwrap(),
            samples: 0,
            config,
            root,
        }
    }

    fn icon(&mut self, run: i64, celsius: f64, ready: UtcInstant) {
        icon(&self.store, &mut self.catalog, (run, celsius), ready);
    }

    fn measure(&mut self, observed_at: UtcInstant, celsius: f64, qc: Quality, ready: UtcInstant) {
        self.samples += 1;
        let name = |text: &str| -> Name { text.parse().unwrap() };
        let page = Page {
            epoch: name("a"),
            oldest: 1,
            next_after: self.samples,
            samples: vec![Sample {
                id: self.samples,
                source: name(ala::ingest::HUT),
                key: name(ala::ingest::HUT_TEMPERATURE),
                unit: name(ala::ingest::HUT_TEMPERATURE_UNIT),
                observed_at,
                received_at: observed_at,
                value: Some(celsius),
                qc,
            }],
            frames: Vec::new(),
        };
        self.archive.accept(&page, ready, || Some(ready)).unwrap();
    }

    fn close(&self, number: i64) {
        self.catalog.close(hour(number)).unwrap();
        self.archive.close(hour(number)).unwrap();
        self.stations.close(hour(number)).unwrap();
    }

    fn snapshot(&self, number: i64) -> Sha256Digest {
        self.store.put_object(&self.config.project_bytes).unwrap();
        let mut ledger = Ledger::new(self.config.node.mode);
        ledger.restore_cutoff(hour(number));
        let context = self.config.snapshot_context();
        let snapshot = ledger.snapshot(hour(number), context).unwrap();
        self.store.save(&snapshot).unwrap()
    }

    fn freeze(&self, number: i64, frozen_at: UtcInstant) {
        let models = (&self.store, &self.catalog);
        let cutoff = (hour(number), self.snapshot(number));
        let frozen = hut::freeze(&self.config, Composition::Usual, models, cutoff, || {
            Some(frozen_at)
        });
        assert!(frozen.unwrap().is_some());
    }

    /// Keeps the numbers of another forecast under another name.
    fn freeze_as(&mut self, number: i64, variant: &str, shift: f64, frozen_at: UtcInstant) {
        let key = hut::key(
            &self.config.project.station,
            hour(number),
            "baseline-1".to_owned(),
        );
        let kept = self.log.read(&key).unwrap().unwrap();
        let hours: Vec<_> = kept
            .hours
            .into_iter()
            .map(|hour| FrozenHour {
                temperature: hour.temperature.map(|celsius| celsius + shift),
                ..hour
            })
            .collect();
        let key = hut::key(
            &self.config.project.station,
            hour(number),
            variant.to_owned(),
        );
        let contents = (kept.details.as_str(), hours.as_slice());
        let kept = self
            .log
            .freeze(&key, kept.snapshot, contents, || Some(frozen_at));
        assert_eq!(kept.unwrap(), Admission::New(1));
    }

    fn replay(&self, kind: &str, times: [i64; 3], dir: &str) -> Report {
        let dir = self.root.0.join(dir);
        let [from, to, as_of] = times.map(hour);
        let span = Span { from, to, as_of };
        run(&self.config, OsStr::new(kind), span, &dir).unwrap();
        Report(dir)
    }
}

struct Report(PathBuf);

impl Report {
    fn text(&self, name: &str) -> String {
        fs::read_to_string(self.0.join(name)).unwrap()
    }

    fn files(&self) -> Vec<(String, String)> {
        let names = fs::read_dir(&self.0).unwrap();
        let mut names: Vec<_> = names
            .map(|one| one.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
            .into_iter()
            .map(|one| (one.clone(), self.text(&one)))
            .collect()
    }

    /// The asked columns of the rows that have the given cells.
    fn rows(&self, name: &str, cells: &[(&str, &str)], columns: &[&str]) -> Vec<Vec<String>> {
        let text = self.text(name);
        let mut lines = text.lines().map(|line| line.split(',').collect::<Vec<_>>());
        let head = lines.next().unwrap();
        let place = |column: &str| head.iter().position(|one| *one == column).unwrap();
        lines
            .filter(|line| {
                cells
                    .iter()
                    .all(|(column, cell)| line[place(column)] == *cell)
            })
            .map(|line| {
                assert_eq!(line.len(), head.len(), "{line:?}");
                columns
                    .iter()
                    .map(|column| line[place(column)].to_owned())
                    .collect()
            })
            .collect()
    }

    fn manifest(&self) -> Value {
        serde_json::from_str(&self.text("manifest.json")).unwrap()
    }
}

/// One run of ICON from midnight, forecasts at 6 and 7, measurements at 7, 8 and 9.
fn worked(name: &str) -> Valley {
    let mut valley = Valley::new(name);
    valley.icon(0, -8.0, minute(5, 0));
    valley.close(6);
    valley.freeze(6, minute(6, 3));
    for (number, celsius) in [(7, -7.0), (8, -6.0), (9, -9.0)] {
        valley.measure(minute(number, 1), celsius, Quality::Ok, minute(number, 2));
        if number == 7 {
            valley.close(7);
            valley.freeze(7, minute(7, 4));
        }
    }
    valley
}

/// A15 and T02: what comes after the time of the report changes nothing in it.
#[test]
fn later_inputs_do_not_change_an_earlier_report() {
    let mut valley = worked("later");
    valley.close(10);
    let first = valley.replay("operational", [6, 8, 10], "first");
    let program = fs::read(std::env::current_exe().unwrap()).unwrap();
    let program = Sha256Digest::of(&program).to_string();
    assert_eq!(first.manifest()["program_sha256"], program);
    let kept = first.rows(
        "forecasts.csv",
        &[("state", "in_time")],
        &["cutoff", "reproduced"],
    );
    assert_eq!(
        kept,
        [
            [hour(6).to_string(), "same".to_owned()],
            [hour(7).to_string(), "same".to_owned()]
        ]
    );

    // A correction of the used run, the next run, a forecast that nobody had at 10, and
    // a measurement that is closer to the hour of 8.
    valley.icon(0, -20.0, minute(10, 30));
    valley.icon(6, -30.0, minute(10, 40));
    valley.freeze(8, minute(10, 50));
    valley.measure(minute(8, 0), -1.0, Quality::Ok, minute(10, 55));
    valley.close(12);
    let again = valley.replay("operational", [6, 8, 10], "again");
    assert_eq!(first.files(), again.files());

    // A later report knows more about the truth, but the forecasts are what they were.
    let later = valley.replay("operational", [6, 7, 12], "later");
    let truth = |report: &Report| {
        let cells = [
            ("method", "baseline-1"),
            ("cutoff", &hour(6).to_string()),
            ("i", "2"),
        ];
        report
            .rows("pairs.csv", &cells, &["forecast_c", "truth_c"])
            .remove(0)
    };
    let (old, new) = (truth(&first), truth(&later));
    assert_eq!(old[0], new[0]);
    assert_eq!((old[1].as_str(), new[1].as_str()), ("-6", "-1"));
    assert_eq!(
        later.rows("forecasts.csv", &[], &["cutoff", "reproduced"]),
        kept
    );

    // The corrected run is used from now on, and the forecast tells which revision it was.
    let models = (&valley.store, &valley.catalog);
    let provenance = |number| {
        let one = hut::calculate(
            &valley.config,
            Composition::Usual,
            models,
            hour(number),
            Arrivals::Kept,
        )
        .unwrap();
        let details: Value = serde_json::from_str(&one.details).unwrap();
        let runs = details["runs"].as_array().unwrap().clone();
        let first = runs.iter().find(|run| run["run"] == hour(0).to_string());
        first.unwrap()["revisions_sha256"]
            .as_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(provenance(6), provenance(10));
    assert_ne!(provenance(6), provenance(11));
}

#[test]
fn changed_journal_or_inputs_are_noticed() {
    let mut valley = worked("changed");
    valley.close(10);
    // The journal never lets a forecast be replaced, so these are put there as the first.
    let key = |number| {
        hut::key(
            &valley.config.project.station,
            hour(number),
            "baseline-1".to_owned(),
        )
    };
    let models = (&valley.store, &valley.catalog);
    let of = |number| {
        hut::calculate(
            &valley.config,
            Composition::Usual,
            models,
            hour(number),
            Arrivals::Kept,
        )
        .unwrap()
    };
    let mut wrong = of(8);
    wrong.hours[1].temperature = Ok(0.0);
    let other = of(9)
        .details
        .replace("ready_at\":\"2026", "ready_at\":\"2025");
    for (number, details, hours) in [(8, &wrong.details, &wrong.hours), (9, &other, &of(9).hours)] {
        let time = Some(minute(number, 3));
        let contents = (details.as_str(), hours.as_slice());
        valley
            .log
            .freeze(&key(number), valley.snapshot(number), contents, || time)
            .unwrap();
    }
    let report = valley.replay("operational", [6, 9, 10], "report");
    assert_eq!(
        report.rows("forecasts.csv", &[], &["reproduced"]).concat(),
        ["same", "same", "other_result", "other_inputs"]
    );
}

/// Everything planned is in the report, with the reason when there is nothing to compare.
#[test]
fn gaps_are_counted_with_their_reasons() {
    let mut valley = worked("gaps");
    valley.freeze_as(6, "late", 1.0, minute(8, 0));
    let missed = Event::Missed { cutoff: hour(8) };
    let mut events = EventLog::open(&valley.root.0).unwrap();
    let time = minute(9, 0);
    events.register(&[(missed, time)], time).unwrap();
    valley.close(10);
    let report = valley.replay("operational", [6, 8, 10], "report");
    let codes = |method: &str, cutoff: i64| -> Vec<(String, String)> {
        let cells = [("method", method), ("cutoff", &hour(cutoff).to_string())];
        let rows = report.rows("pairs.csv", &cells, &["forecast_code", "truth_code"]);
        assert_eq!(rows.len(), 84);
        rows.into_iter()
            .map(|row| (row[0].clone(), row[1].clone()))
            .collect()
    };
    let is = |found: &(String, String), forecast: &str, truth: &str| {
        assert_eq!((found.0.as_str(), found.1.as_str()), (forecast, truth));
    };
    let icon = codes("baseline-1", 6);
    is(&icon[0], "ok", "no_sample");
    is(&icon[1], "ok", "ok");
    // The window of the hour 10 is still open, and the run ends at 9.
    is(&icon[4], "no_model", "pending");
    assert_eq!(codes("icon", 6), icon);
    is(&codes("gfs", 6)[1], "no_model", "ok");
    is(&codes("baseline-1", 8)[1], "server_stopped", "ok");
    is(&codes("late", 7)[1], "no_forecast", "ok");
    // At 8:00 the hours 7 and 8 are over, and the hour 9 is still ahead.
    let late = codes("late", 6);
    is(&late[0], "late", "no_sample");
    is(&late[1], "after_target", "ok");
    is(&late[2], "after_target", "ok");
    is(&late[3], "late", "ok");

    let table = |sample: &str| {
        let cells = [
            ("sample", sample),
            ("mask", "main"),
            ("lead_from", "1"),
            ("lead_to", "71"),
            ("period", "all"),
        ];
        let columns = [
            "method",
            "n_planned",
            "n_truth",
            "n_forecast",
            "n_control",
            "n_paired",
            "n_baseline_return",
            "n_targets",
        ];
        let rows = report.rows("scores.csv", &cells, &columns);
        rows.into_iter()
            .map(|row| row.join(" "))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        table("service"),
        [
            "baseline-1 213 6 5 5 5 0 3",
            "gfs 213 6 0 5 5 5 3",
            "icon 213 6 5 5 5 0 3",
            "ifs 213 6 0 5 5 5 3",
            "late 213 6 0 5 5 5 3",
        ]
    );
    assert_eq!(
        table("paired"),
        [
            "baseline-1 213 6 5 5 5 0 3",
            "gfs 213 6 0 5 0 0 0",
            "icon 213 6 5 5 5 0 3",
            "ifs 213 6 0 5 0 0 0",
            "late 213 6 0 5 0 0 0",
        ]
    );
    // The same values of the only run by its own leads, and nothing for a blend.
    let cells = [
        ("sample", "paired"),
        ("mask", "main"),
        ("lead_axis", "model"),
        ("lead_from", "7"),
        ("period", "all"),
    ];
    assert_eq!(
        report.rows("scores.csv", &cells, &["method", "lead_to", "n_paired"]),
        [["icon", "24", "5"]]
    );
    let cells = [("method", "late"), ("lead_from", "1"), ("lead_to", "6")];
    assert_eq!(
        report.rows("coverage.csv", &cells, &["side", "code", "n"]),
        [
            ["forecast", "after_target", "2"],
            ["forecast", "late", "1"],
            ["forecast", "no_forecast", "6"],
            ["forecast", "no_model", "3"],
            ["forecast", "server_stopped", "6"],
            ["truth", "ok", "6"],
            ["truth", "pending", "12"],
        ]
    );
    let states = report.rows(
        "forecasts.csv",
        &[],
        &["variant", "server", "state", "delay_s"],
    );
    let states: Vec<_> = states.into_iter().map(|row| row.join(" ")).collect();
    assert_eq!(
        states,
        [
            "baseline-1  in_time 180",
            "baseline-1  in_time 240",
            "baseline-1 missed absent ",
            "late  late 7200",
            "late  absent ",
            "late missed absent ",
        ]
    );
}

/// T02: the limit of 8 minutes belongs to every result by itself, and a withdrawn
/// measurement takes its pair away from the next cutoff on.
#[test]
fn t02_late_candidate_and_withdrawn_measurement_are_not_compared() {
    let mut valley = worked("t02");
    let moment = |time: UtcInstant, nanos| time.checked_add(Duration::from_nanos(nanos)).unwrap();
    valley.freeze_as(6, "at-limit", 1.0, minute(6, 8));
    valley.freeze_as(6, "beyond-limit", 1.0, moment(minute(6, 8), 1));
    valley.close(10);
    let withdrawn_at = moment(minute(10, 0), 1_000_000);
    valley.measure(minute(8, 1), -6.0, Quality::Suspect, withdrawn_at);
    valley.close(11);
    let of = |as_of: i64| {
        let report = valley.replay("operational", [6, 6, as_of], &format!("as-of-{as_of}"));
        let cells = [("target", hour(8).to_string())];
        let cells = cells
            .each_ref()
            .map(|(column, cell)| (*column, cell.as_str()));
        let columns = ["method", "forecast_code", "truth_code"];
        let rows = report.rows("pairs.csv", &cells, &columns);
        let codes = rows
            .into_iter()
            .map(|row| row.join(" "))
            .collect::<Vec<_>>();
        (codes, report.text("forecasts.csv"))
    };
    let (codes, forecasts) = of(10);
    assert_eq!(
        codes,
        [
            "baseline-1 ok ok",
            "gfs no_model ok",
            "icon ok ok",
            "ifs no_model ok",
            "at-limit ok ok",
            "beyond-limit late ok",
        ]
    );
    let (codes, later) = of(11);
    assert_eq!(codes[0], "baseline-1 ok suspect");
    assert_eq!(codes[4], "at-limit ok suspect");
    assert_eq!(forecasts, later);
}

#[test]
fn forecast_belongs_to_the_snapshot_of_its_cutoff() {
    let mut valley = Valley::new("snapshots");
    valley.icon(0, -8.0, minute(5, 0));
    valley.measure(minute(8, 0), -7.0, Quality::Ok, minute(8, 0));
    valley.close(9);
    valley.snapshot(6);
    let models = (&valley.store, &valley.catalog);
    for number in [6, 7] {
        let key = hut::key(
            &valley.config.project.station,
            hour(number),
            "baseline-1".to_owned(),
        );
        let one = hut::calculate(
            &valley.config,
            Composition::Usual,
            models,
            hour(number),
            Arrivals::Kept,
        )
        .unwrap();
        let contents = (one.details.as_str(), one.hours.as_slice());
        let time = Some(minute(number, 1));
        let other = Sha256Digest::of(b"other");
        valley.log.freeze(&key, other, contents, || time).unwrap();
    }
    let report = valley.replay("operational", [6, 7, 9], "report");
    let states = report.rows("forecasts.csv", &[], &["state"]).concat();
    assert_eq!(states, ["other_snapshot", "no_snapshot"]);
    let cells = [("method", "icon"), ("target", &hour(8).to_string())];
    let codes = report.rows("pairs.csv", &cells, &["forecast_code", "truth_code"]);
    assert_eq!(codes, [["other_snapshot", "ok"], ["no_snapshot", "ok"]]);
}

#[test]
fn answers_of_the_hut_are_told_as_they_were_known() {
    let valley = Valley::new("answers");
    valley.close(9);
    let mut events = EventLog::open(&valley.root.0).unwrap();
    let stream = &valley.config.node.stream;
    let seq = |number: u64| number.try_into().unwrap();
    let released = |number| Event::Released {
        stream: stream.clone(),
        seq: seq(number),
        manifest: Sha256Digest::of(b"manifest"),
        // The last one was written by a former version.
        cutoff: (number < 4).then(|| hour(i64::try_from(number).unwrap() + 4)),
    };
    let confirmed = |number| Event::Confirmed {
        stream: stream.clone(),
        seq: seq(number),
        recipient: "hut".to_owned(),
    };
    let refused = Event::Refused {
        stream: stream.clone(),
        seq: seq(3),
        recipient: "hut".to_owned(),
        reason: "full".to_owned(),
    };
    for (event, time) in [
        // Before the first cutoff.
        (released(1), minute(5, 7)),
        (
            Event::Closed {
                cutoff: hour(6),
                snapshot: Sha256Digest::of(b"6"),
            },
            minute(6, 0),
        ),
        (released(2), minute(6, 7)),
        (confirmed(2), minute(6, 20)),
        (released(3), minute(7, 7)),
        (refused, minute(7, 9)),
        (released(4), minute(8, 7)),
        // Not known yet.
        (confirmed(4), minute(9, 1)),
    ] {
        events.register(&[(event, time)], time).unwrap();
    }
    let report = valley.replay("operational", [6, 8, 9], "report");
    let rows = report.rows("deliveries.csv", &[], &["seq", "cutoff", "state"]);
    let (six, seven) = (hour(6).to_string(), hour(7).to_string());
    assert_eq!(
        rows,
        [
            ["2", six.as_str(), "confirmed"],
            ["3", seven.as_str(), "refused"],
            ["4", "", "unconfirmed"]
        ]
    );
    let servers = report.rows("forecasts.csv", &[], &["server"]).concat();
    assert_eq!(servers, ["closed", "", ""]);
}

/// The narrow mask is another table over the same forecasts.
#[test]
fn narrow_mask_is_reported_beside_the_main_one() {
    let mut valley = Valley::new("strict");
    valley.icon(0, -8.0, minute(5, 0));
    valley.close(6);
    valley.freeze(6, minute(6, 3));
    // Every 10 minutes, with a gap from 7:20 to 7:55.
    for minutes in (0..=20).chain(55..=150).step_by(5) {
        let time = minute(7, minutes);
        valley.measure(time, -7.0 - 0.01 * minutes as f64, Quality::Ok, time);
    }
    valley.close(10);
    let report = valley.replay("operational", [6, 6, 10], "report");
    let cells = [("method", "baseline-1"), ("truth_code", "ok")];
    assert_eq!(
        report.rows("pairs.csv", &cells, &["i", "strict"]),
        // Nothing is before 7:00, and 8:00 is 5 minutes after the gap.
        [["1", "false"], ["2", "false"], ["3", "true"]]
    );
    let cells = [("method", "baseline-1"), ("sample", "service")];
    let cells = [
        cells[0],
        cells[1],
        ("lead_to", "71"),
        ("lead_from", "1"),
        ("period", "all"),
    ];
    assert_eq!(
        report.rows("scores.csv", &cells, &["mask", "n_truth", "n_paired"]),
        [["main", "3", "3"], ["strict", "1", "1"]]
    );
}

/// 03:00 UTC is nine in the morning at the hut, but not yet in Nepal.
#[test]
fn parts_of_the_day_follow_the_zone_of_the_settings() {
    let mut valley = Valley::new("zone");
    valley.icon(0, -8.0, minute(1, 0));
    valley.close(2);
    valley.freeze(2, minute(2, 3));
    let time = minute(3, 0);
    valley.measure(time, -7.0, Quality::Ok, time);
    valley.close(4);
    let periods = |report: &Report| {
        let cells = [
            ("method", "baseline-1"),
            ("sample", "paired"),
            ("mask", "main"),
            ("lead_from", "1"),
            ("lead_to", "6"),
            ("n_paired", "1"),
        ];
        report.rows("scores.csv", &cells, &["period"]).concat()
    };
    let usual = valley.replay("operational", [2, 2, 4], "usual");
    assert_eq!(usual.manifest()["timezone"], "Asia/Bishkek");
    assert_eq!(periods(&usual), ["all", "day", "winter"]);
    valley.config.project.timezone = "Asia/Kathmandu".to_owned();
    let other = valley.replay("operational", [2, 2, 4], "other");
    assert_eq!(other.manifest()["timezone"], "Asia/Kathmandu");
    assert_eq!(periods(&other), ["all", "other_hours", "winter"]);
    assert_ne!(usual.manifest()["run_id"], other.manifest()["run_id"]);
}

/// The run has come late, so the journal has nothing. The archive with assumed arrivals
/// is another report and leaves no trace in the journal.
#[test]
fn simulated_archive_stays_apart() {
    let mut valley = Valley::new("simulated");
    valley.icon(0, -8.0, minute(9, 0));
    valley.measure(minute(5, 1), -7.0, Quality::Ok, minute(9, 2));
    valley.close(10);
    let real = valley.replay("operational", [3, 4, 10], "real");
    let states = real.rows("forecasts.csv", &[], &["state"]).concat();
    assert_eq!(states, ["absent", "absent"]);
    assert!(real.0.join("deliveries.csv").exists());
    valley.replay("simulated", [3, 4, 10], "assumed");
    let of = |name: &str| Report(valley.root.0.join("assumed").join(name));
    let (assumed, later) = (of("as-assumed"), of("2h-later"));
    assert!(!assumed.0.join("deliveries.csv").exists());
    let cells = [("method", "icon"), ("target", &hour(5).to_string())];
    let columns = ["cutoff", "forecast_code", "truth_c"];
    assert_eq!(
        assumed.rows("pairs.csv", &cells, &columns),
        [
            // The delay is 3 hours and 35 minutes.
            [&hour(3).to_string(), "no_model", "-7"],
            [&hour(4).to_string(), "ok", "-7"],
        ]
    );
    // T12: two hours more take the forecast away, but its row stays.
    let rows = later.rows("pairs.csv", &cells, &columns);
    assert_eq!(rows[1], [&hour(4).to_string(), "no_model", "-7"]);
    let later = later.manifest();
    assert_eq!(later["assumed_delays_s"]["icon13"], 12_900 + 7200);
    assert_eq!(later["all_later_by_s"], 7200);
    let manifest = assumed.manifest();
    assert_eq!(manifest["all_later_by_s"], 0);
    assert_ne!(manifest["run_id"], later["run_id"]);
    assert_eq!(manifest["availability_mode"], "simulated_available");
    assert_eq!(manifest["assumed_delays_s"]["icon13"], 12_900);
    assert_eq!(real.manifest()["availability_mode"], "operational");
    assert_eq!(real.manifest()["assumed_delays_s"], Value::Null);
    assert_ne!(real.manifest()["run_id"], manifest["run_id"]);
    let place = hut::key(&valley.config.project.station, hour(3), "".to_owned());
    let kept = valley
        .log
        .variants(&place.site, place.site_version)
        .unwrap();
    assert!(kept.is_empty());
}

#[test]
fn wrong_questions_are_refused() {
    let valley = worked("refused");
    valley.close(9);
    let ask = |kind: &str, times: [i64; 3], dir: &str| {
        let [from, to, as_of] = times.map(|number| hour(number).to_string());
        let [from, to, as_of] = [&from, &to, &as_of].map(OsStr::new);
        Span::new(from, to, as_of)
            .and_then(|span| {
                run(
                    &valley.config,
                    OsStr::new(kind),
                    span,
                    &valley.root.0.join(dir),
                )
            })
            .map_err(|error| error.to_string())
    };
    assert!(
        ask("operational", [7, 6, 9], "a")
            .unwrap_err()
            .contains("follow")
    );
    assert!(
        ask("operational", [6, 9, 8], "a")
            .unwrap_err()
            .contains("follow")
    );
    // Something may still come before the end of the hour.
    assert!(
        ask("operational", [6, 7, 10], "a")
            .unwrap_err()
            .contains("not closed")
    );
    assert!(
        ask("archive", [6, 7, 9], "a")
            .unwrap_err()
            .contains("operational or")
    );
    assert!(!valley.root.0.join("a").exists());
    ask("operational", [6, 7, 9], "a").unwrap();
    assert!(
        ask("operational", [6, 7, 9], "a")
            .unwrap_err()
            .contains("exists")
    );
}

/// All families have a value here, each from its own run.
#[test]
fn every_family_is_judged_by_its_own_voice() {
    let mut valley = Valley::new("voices");
    valley.close(9);
    let voices = r#"[{"run": 2, "values": [1.0]}, {"run": 0, "values": [2.0]},
        {"run": 1, "values": [3.0]}]"#;
    let hours = [FrozenHour {
        start: hour(7).start(),
        temperature: Ok(2.0),
        details: format!(r#"{{"temperature": {{"voices": {voices}}}}}"#),
    }];
    let [icon, ifs, gfs] = [0, 1, 2].map(|number| hour(number).to_string());
    let details =
        format!(r#"{{"runs": [{{"run": "{icon}"}}, {{"run": "{ifs}"}}, {{"run": "{gfs}"}}]}}"#);
    let key = hut::key(
        &valley.config.project.station,
        hour(6),
        "baseline-1".to_owned(),
    );
    let time = Some(minute(6, 1));
    let snapshot = valley.snapshot(6);
    let contents = (details.as_str(), hours.as_slice());
    valley
        .log
        .freeze(&key, snapshot, contents, || time)
        .unwrap();
    let report = valley.replay("operational", [6, 6, 9], "report");
    assert_eq!(
        report.rows("pairs.csv", &[("i", "1")], &["method", "forecast_c", "run"]),
        [
            ["baseline-1", "2", ""],
            ["gfs", "1", &gfs],
            ["icon", "2", &icon],
            ["ifs", "3", &ifs],
        ]
    );
}

/// The candidates of the same place come into the report by themselves, each with its own
/// time and beside the forecast that they are compared with.
#[test]
fn candidates_are_compared_with_the_forecast() {
    let valley = worked("candidates");
    let worker = Worker::new(&valley.config, "temperature-t1".to_owned()).unwrap();
    for (number, minutes) in [(6, 8), (7, 9)] {
        let closed = (hour(number), valley.snapshot(number));
        worker
            .freeze(closed, || Some(minute(number, minutes)))
            .unwrap();
    }
    valley.close(10);
    let report = valley.replay("operational", [6, 7, 10], "report");
    // The control, three families and 71 candidates.
    assert_eq!(report.manifest()["methods"].as_array().unwrap().len(), 75);
    let codes = |method: &str| {
        let target = hour(8).to_string();
        let cells = [("method", method), ("target", &target)];
        report
            .rows("pairs.csv", &cells, &["forecast_code"])
            .concat()
    };
    assert_eq!(codes("icon13/nearest/k65"), ["ok", "late"]);
    assert_eq!(codes("icon13/native/raw"), ["ok", "late"]);
    assert_eq!(codes("trio/native/k65"), ["no_model", "no_model"]);
    let score = |sample: &str| {
        let cells = [
            ("method", "icon13/native/k65"),
            ("sample", sample),
            ("mask", "main"),
            ("lead_from", "1"),
            ("lead_to", "71"),
            ("period", "all"),
        ];
        let columns = [
            "control",
            "n_forecast",
            "n_paired",
            "n_baseline_return",
            "delta_mae",
        ];
        report.rows("scores.csv", &cells, &columns).concat()
    };
    // ICON is alone here, so the blend is the same as its native candidate.
    assert_eq!(score("service"), ["baseline-1", "3", "5", "2", "0.000000"]);
    assert_eq!(score("paired"), ["baseline-1", "3", "3", "0", "0.000000"]);
}

/// Ground of the nearest node of the test GFS and of the three others.
const NEAR_M: f64 = 3000.0;
const FAR_M: f64 = 3618.0;

/// The first 15 hours of a run of GFS at -5 °C. The levels are there every third hour: with
/// an inversion until 9, usual at 12 and a single one at 15.
fn put_gfs(valley: &mut Valley, ready: UtcInstant) {
    put_levels(valley, "gfs025", ["TMP", "PRES", "HGT", "TMP"], ready);
}

/// The same in the names of the source: the temperature, the pressure at the ground, the
/// height and the temperature of the levels.
fn put_levels(valley: &mut Valley, source: &str, names: [&str; 4], ready: UtcInstant) {
    let [near, ground, height_of, temperature_of] = names;
    let places = [(42.5, 74.5), (42.5, 74.75), (42.75, 74.5), (42.75, 74.75)];
    let node = |(index, (lat, lon)): (u32, (f64, f64))| SurfaceNode {
        index,
        lat,
        lon,
        surface_m: Some(if index == 0 { NEAR_M } else { FAR_M }),
    };
    let nodes = (0..).zip(places).map(node).collect();
    let geometry = Geometry::new(nodes, HeightCorrection::None).unwrap();
    valley.catalog.put_geometry(&geometry).unwrap();
    let mut records = Vec::new();
    for number in 0..=15 {
        let mut put = |variable: &str, level, unit, value: f64| {
            let excerpt = Excerpt::new(0.0, vec![Some(value as f32); 4]).unwrap();
            let contents = excerpt.encode().unwrap();
            records.push(FieldRecord {
                key: FieldKey {
                    source: source.parse().unwrap(),
                    access: Access::NativeGrib,
                    grid: "test".to_owned(),
                    place: geometry.place(),
                    run: hour(0).start(),
                    member: None,
                    variable: variable.to_owned(),
                    level,
                    timing: Timing::Instant(hour(number).start()),
                },
                geometry: geometry.id(),
                unit,
                model_version: None,
                parser: "test-1".to_owned(),
                uri: "https://example.org/t".to_owned(),
                published_at: None,
                first_seen: ready,
                received_at: ready,
                decoded_at: ready,
                sha256: valley.store.put_object(&contents).unwrap(),
                bytes: contents.len() as u64,
                rejection: None,
            });
        };
        put(near, Level::AboveGroundM(2), SourceUnit::Kelvin, 268.15);
        put(ground, Level::Surface, SourceUnit::Pascal, 67_000.0);
        // 1.8 °C per 600 m up or down.
        let above = if number < 12 { 270.95 } else { 267.35 };
        for (hpa, height, kelvin) in [(650, 3700.0, 269.15), (600, 4300.0, above)] {
            if hpa == 600 && number == 15 {
                continue;
            }
            let level = Level::PressureHpa(hpa);
            put(height_of, level, SourceUnit::Metre, height);
            put(temperature_of, level, SourceUnit::Kelvin, kelvin);
        }
    }
    valley
        .catalog
        .admit(Origin::Live, &records, || Some(ready))
        .unwrap();
}

/// The hut is 370 m above the nearest node and between the others, and it has -7 °C.
#[test]
fn ways_are_compared_only_where_both_are_there() {
    let mut valley = Valley::new("vertical");
    put_gfs(&mut valley, minute(5, 0));
    valley.close(8);
    let closed = (hour(8), valley.snapshot(8));
    let worker = Worker::new(&valley.config, "temperature-t1".to_owned()).unwrap();
    worker.freeze(closed, || Some(minute(8, 1))).unwrap();
    for number in [9, 12, 13] {
        valley.measure(minute(number, 1), -7.0, Quality::Ok, minute(number, 2));
    }
    valley.close(14);
    let report = valley.replay("operational", [8, 8, 14], "report");
    let row = |sample, geometry, way, kind: [&str; 2], columns: &[&str]| {
        let cells = [
            ("source", "gfs025"),
            ("sample", sample),
            ("source_geometry", geometry),
            ("way", way),
            ("direction", kind[0]),
            ("regime", kind[1]),
            ("period", "all"),
            ("lead_axis", "frame"),
            ("lead_from", "1"),
            ("lead_to", "6"),
        ];
        let mut found = report.rows("vertical.csv", &cells, columns);
        assert!(found.len() < 2, "{found:?}");
        found.pop().map(|cells| {
            let number = |cell: String| cell.parse::<f64>().ok();
            cells.into_iter().map(number).collect::<Vec<_>>()
        })
    };
    let counts = ["n_planned", "n_truth", "n_forecast", "n_control", "n_pairs"];
    let errors = ["mae", "bias", "mae_control", "delta_mae"];
    let near = |sample, way, kind, expected: [f64; 4]| {
        let found = row(sample, "nearest", way, kind, &errors).unwrap();
        for (found, expected) in found.iter().zip(expected) {
            let is_near = found.map_or(expected.is_nan(), |one| (one - expected).abs() < 1e-3);
            assert!(is_near, "{way} {kind:?} {found:?} is not {expected}");
        }
    };
    let all = ["any", "any"];
    // -5, -3.89 and -6.11 degrees against -7.405 of the common way.
    near("paired", "raw", all, [2.0, 2.0, 0.405, 1.595]);
    near("paired", "k45", all, [0.335, 0.335, 0.405, -0.07]);
    near("paired", "free", ["up", "any"], [2.0, 2.0, 0.405, 1.595]);
    near(
        "paired",
        "free",
        ["up", "inversion"],
        [3.11, 3.11, 0.405, 2.705],
    );
    near(
        "paired",
        "free",
        ["up", "normal"],
        [0.89, 0.89, 0.405, 0.485],
    );
    let found = row("paired", "nearest", "free", all, &counts).unwrap();
    assert_eq!(found, [6.0, 3.0, 4.0, 6.0, 2.0].map(Some));
    // The last hour is not hidden, with the error that the common way has there.
    near("lost", "free", all, [f64::NAN, f64::NAN, 0.405, f64::NAN]);
    let lost = |way, kind| row("lost", "nearest", way, kind, &["n_pairs"]);
    assert_eq!(lost("free", ["any", "unknown"]), Some(vec![Some(1.0)]));
    assert_eq!(lost("free", ["any", "inversion"]), Some(vec![Some(0.0)]));
    assert_eq!(lost("raw", all), Some(vec![Some(0.0)]));
    // The regime is that of the air, also for the ways that do not need it.
    for regime in ["inversion", "normal", "unknown"] {
        let raw = row("paired", "nearest", "raw", ["up", regime], &["n_pairs"]);
        assert_eq!(raw, Some(vec![Some(1.0)]), "{regime}");
    }

    let heights = ["rise_min_m", "rise_max_m"];
    let near = row("paired", "nearest", "raw", all, &heights).unwrap();
    assert_eq!(near, [Some(370.0); 2]);
    let native = row("paired", "native", "raw", ["mixed", "any"], &heights).unwrap();
    assert_eq!(native, [Some(-248.0), Some(370.0)]);
    let columns = &["source", "source_geometry", "way"];
    let names = report.rows("vertical.csv", &[("control", "k65")], columns);
    let names: BTreeSet<_> = names.into_iter().collect();
    // Of 56 candidates the common ones of five sources and the mixes are left out.
    assert_eq!(names.len(), 2 * (28 - 5 - 2));
    // The leads are those of the run too.
    let cells = [
        ("method", "gfs025/nearest/raw"),
        ("target", &hour(12).to_string()),
    ];
    let run = report.rows("pairs.csv", &cells, &["run", "forecast_code"]);
    assert_eq!(run, [[hour(0).to_string(), "ok".to_owned()]]);
    let score = |lead| {
        let cells = [
            ("method", "gfs025/nearest/raw"),
            ("sample", "service"),
            ("mask", "main"),
            ("lead_axis", "model"),
            ("lead_from", lead),
            ("period", "all"),
        ];
        report.rows("scores.csv", &cells, &["n_planned"]).concat()
    };
    assert_eq!(score("7"), ["7"]);
}

/// The cold hours 8 and 9 are told at the lead of 2 by the forecasts of 6 and 7, at the
/// lead of 1 the forecast of 8 has not come.
#[test]
fn spells_are_measured_once_and_told_by_every_lead() {
    let mut valley = Valley::new("cold");
    valley.icon(0, -10.0, minute(5, 0));
    for number in [6, 7] {
        valley.close(number);
        valley.freeze(number, minute(number, 3));
        valley.freeze_as(number, "warm", 40.0, minute(number, 3));
        valley.freeze_as(number, "cold", -40.0, minute(number, 3));
    }
    valley.freeze_as(7, "half", 40.0, minute(7, 3));
    for (number, celsius) in [(7, -5.0), (8, -10.0), (9, -11.0), (10, -5.0)] {
        valley.measure(minute(number, 1), celsius, Quality::Ok, minute(number, 2));
    }
    valley.close(11);
    let report = valley.replay("operational", [6, 7, 11], "report");
    let columns = ["first", "last", "n_hours", "state"];
    let spells = |limit| report.rows("spells.csv", &[("threshold_c", limit)], &columns);
    let (first, last) = (hour(8).to_string(), hour(9).to_string());
    assert_eq!(spells("-10"), [[&*first, &last, "2", "complete"]]);
    // The measurements begin and end below zero.
    let (first, last) = (hour(7).to_string(), hour(10).to_string());
    assert_eq!(spells("0"), [[&*first, &last, "4", "incomplete"]]);
    assert!(spells("-15").is_empty());

    let row = |method: &str, sample: &str, lead: &str, columns: &[&str]| {
        let cells = [
            ("method", method),
            ("sample", sample),
            ("lead", lead),
            ("threshold_c", "-10"),
        ];
        let rows = report.rows("cold.csv", &cells, columns);
        assert_eq!(rows.len(), 1);
        rows.concat()
    };
    let hours = ["n_pairs", "n_cold", "n_missed", "missed_share", "n_false"];
    let whole = [
        "n_spells",
        "spells_unknown",
        "spells_missed",
        "starts_missed",
    ];
    let delays = ["start_delay_mean_h", "start_delay_max_h"];
    assert_eq!(
        row("warm", "service", "2", &hours),
        ["2", "2", "2", "1.000000", "0"]
    );
    assert_eq!(row("warm", "service", "2", &whole), ["1", "0", "1", "1"]);
    assert_eq!(row("warm", "service", "2", &delays), ["", ""]);
    assert_eq!(
        row("cold", "service", "2", &hours),
        ["2", "2", "0", "0.000000", "0"]
    );
    assert_eq!(row("cold", "service", "2", &whole), ["1", "0", "0", "0"]);
    assert_eq!(row("cold", "service", "2", &delays), ["0.000", "0"]);
    // The hour 7 is warm, and the hour 9 has no forecast of this lead.
    assert_eq!(
        row("cold", "service", "1", &hours),
        ["2", "1", "0", "0.000000", "1"]
    );
    assert_eq!(row("cold", "service", "1", &whole), ["0", "1", "0", "0"]);
    let share = ["false_share", "n_told_cold", "event_lead"];
    assert_eq!(
        row("cold", "service", "1", &share),
        ["0.500000", "2", "false"]
    );
    assert_eq!(row("warm", "service", "3", &share), ["", "0", "true"]);

    // Without its forecast of 6 a method loses the spell, the service takes the control.
    assert_eq!(row("half", "paired", "2", &whole), ["0", "1", "0", "0"]);
    assert_eq!(row("half", "paired", "2", &["n_cold_unknown"]), ["1"]);
    let control = ["n_missed", "n_missed_control"];
    assert_eq!(row("half", "service", "2", &control), ["1", "0"]);
    assert_eq!(row("half", "service", "2", &whole), ["1", "0", "0", "0"]);
    let limits = report.manifest()["cold_c"].clone();
    assert_eq!(limits, serde_json::json!([0.0, -10.0, -15.0]));
}

/// The forecast of 6 was fixed at the given minute, the hut has measured 2 degrees more in
/// the given minutes after 7, and the forecast of 8 is to be corrected.
fn two_degrees_more(name: &str, frozen: UtcInstant, minutes: &[i64]) -> Valley {
    let mut valley = Valley::new(name);
    valley.icon(0, -8.0, minute(5, 0));
    valley.close(6);
    valley.freeze(6, frozen);
    // It is the same for all hours of the test run.
    let warmer = temperatures_of(&valley, 6, "baseline-1")[1] + 2.0;
    for one in minutes {
        let time = minute(7, *one);
        // The last one comes only after the cutoff.
        let ready = if *one == 59 { minute(8, 1) } else { time };
        valley.measure(time, warmer, Quality::Ok, ready);
        if *one == 59 {
            valley.close(8);
        }
    }
    valley.close(8);
    valley.freeze(8, minute(8, 3));
    let worker = Worker::new(&valley.config, "temperature-t1".to_owned()).unwrap();
    let closed = (hour(8), valley.snapshot(8));
    worker.freeze(closed, || Some(minute(8, 4))).unwrap();
    valley
}

fn frozen(valley: &Valley, number: i64, variant: &str) -> ala::store::Frozen {
    let station = &valley.config.project.station;
    let key = hut::key(station, hour(number), variant.to_owned());
    valley.log.read(&key).unwrap().unwrap()
}

fn temperatures_of(valley: &Valley, number: i64, variant: &str) -> Vec<f64> {
    let hours = frozen(valley, number, variant).hours;
    hours
        .into_iter()
        .map_while(|hour| hour.temperature.ok())
        .collect()
}

fn outcome(valley: &Valley, variant: &str, lead: usize) -> String {
    let hour = &frozen(valley, 8, variant).hours[lead];
    let details: Value = serde_json::from_str(&hour.details).unwrap();
    details["correction"]["outcome"]
        .as_str()
        .unwrap()
        .to_owned()
}

const EVERY_SLICE: [i64; 6] = [5, 15, 25, 35, 45, 55];

#[test]
fn short_correction_brings_the_last_error_forward() {
    let mut valley = two_degrees_more("short", minute(6, 3), &EVERY_SLICE);
    let base = temperatures_of(&valley, 8, "baseline-1");
    let short = temperatures_of(&valley, 8, "baseline-1/short");
    assert_eq!((base.len(), short.len()), (2, 2));
    for (lead, (short, base)) in (0..).zip(short.iter().zip(&base)) {
        let expected = 2.0 * (-f64::from(lead) / 3.0).exp();
        assert!(
            (short - base - expected).abs() < 1e-6,
            "{lead}: {short} {base}"
        );
    }
    assert_eq!(outcome(&valley, "baseline-1/short", 1), "applied");
    assert_eq!(outcome(&valley, "baseline-1/short", 2), "no_forecast");
    assert_eq!(
        frozen(&valley, 8, "baseline-1/short").frozen_at,
        minute(8, 4)
    );

    valley.measure(minute(9, 1), base[1] + 1.0, Quality::Ok, minute(9, 2));
    valley.close(10);
    let report = valley.replay("operational", [6, 8, 10], "report");
    let cells = [
        ("series", "baseline-1"),
        ("method", "short"),
        ("control", "static"),
        ("period", "all"),
        ("lead_from", "1"),
        ("lead_to", "6"),
    ];
    let columns = [
        "sample",
        "n_pairs",
        "n_applied",
        "n_raw_return",
        "bias",
        "bias_control",
    ];
    let found = report.rows("corrections.csv", &cells, &columns);
    let row = |sample| [sample, "1", "1", "0", "0.433063", "-1.000000"];
    assert_eq!(found, [row("all"), row("applied")]);
    let cells = [
        ("method", "baseline-1/short"),
        ("sample", "service"),
        ("mask", "main"),
        ("period", "all"),
        ("lead_from", "1"),
        ("lead_to", "6"),
    ];
    let columns = ["n_applied", "n_raw_return", "n_baseline_return", "bias"];
    // The forecast of 6 has no corrected one beside it for its three measured hours.
    let found = report.rows("scores.csv", &cells, &columns);
    assert_eq!(found.concat()[..3], ["1", "0", "3"]);
    // The methods without a correction have nothing to count.
    let cells = [
        ("method", "baseline-1"),
        ("lead_from", "0"),
        ("period", "all"),
    ];
    let found = report.rows("scores.csv", &cells, &["n_applied"]).concat();
    assert!(found.iter().all(String::is_empty));
}

#[test]
fn without_a_sound_last_hour_the_forecast_stays_as_it_is() {
    let in_time = minute(6, 3);
    for (name, frozen, minutes, expected) in [
        ("few", in_time, &[5, 15, 55][..], "too_few_slices"),
        // The fourth one was not known at the cutoff yet.
        ("unseen", in_time, &[5, 15, 45, 59], "too_few_slices"),
        ("old", in_time, &[5, 15, 25, 35, 44], "no_fresh_measurement"),
        ("edge", in_time, &[5, 15, 25, 35, 45], "applied"),
        ("late", minute(7, 5), &EVERY_SLICE, "late_earlier_forecast"),
    ] {
        let valley = two_degrees_more(name, frozen, minutes);
        assert_eq!(outcome(&valley, "baseline-1/short", 1), expected, "{name}");
        let is_same = temperatures_of(&valley, 8, "baseline-1/short")
            == temperatures_of(&valley, 8, "baseline-1");
        assert_eq!(is_same, expected != "applied", "{name}");
    }
}

/// What is wrong with one of the 240 pairs of the first lead.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Flaw {
    None,
    /// The forecast was fixed too late.
    Late,
    /// It comes from another grid.
    Grid,
    /// It has no temperature.
    Missing,
    /// The measurement was withdrawn before or after the cutoff.
    Withdrawn,
    WithdrawnLater,
}

/// The forecast of 6 with its 240 forerunners that were 2.5 degrees too cold.
fn with_past(name: &str, flaw: Flaw) -> Valley {
    let mut valley = Valley::new(name);
    valley.icon(0, -8.0, minute(5, 0));
    valley.catalog.close(hour(6)).unwrap();
    valley.freeze(6, minute(6, 3));
    let present = frozen(&valley, 6, "baseline-1");
    // 96 hours before the first lead and further.
    let first = 6 - 96 - 239;
    for number in first..=6 - 96 {
        let is_flawed = number == first + 100;
        let mut past = present.clone();
        past.hours.truncate(2);
        for (lead, one) in (0..).zip(&mut past.hours) {
            one.start = hour(number + lead).start();
            one.temperature = Ok(-10.5);
            if is_flawed && flaw == Flaw::Missing {
                one.temperature = Err("no run".to_owned());
            }
        }
        if is_flawed && flaw == Flaw::Grid {
            past.details = past.details.replace("r3b07", "r3b08");
            assert_ne!(past.details, present.details);
        }
        let station = &valley.config.project.station;
        let key = hut::key(station, hour(number), "baseline-1".to_owned());
        let late = i64::from(is_flawed && flaw == Flaw::Late);
        let contents = (past.details.as_str(), past.hours.as_slice());
        let frozen_at = minute(number, 8).shifted(late).unwrap();
        let kept = valley
            .log
            .freeze(&key, past.snapshot, contents, || Some(frozen_at));
        kept.unwrap();
        let time = minute(number + 1, 1);
        valley.measure(time, -8.0, Quality::Ok, time);
    }
    let withdraw = |valley: &mut Valley, ready| {
        let time = minute(first + 101, 1);
        valley.measure(time, -8.0, Quality::Suspect, ready);
    };
    if flaw == Flaw::Withdrawn {
        withdraw(&mut valley, minute(5, 0));
    }
    valley.archive.close(hour(6)).unwrap();
    if flaw == Flaw::WithdrawnLater {
        withdraw(&mut valley, minute(6, 1));
    }
    let worker = Worker::new(&valley.config, "temperature-t1".to_owned()).unwrap();
    let closed = (hour(6), valley.snapshot(6));
    worker.freeze(closed, || Some(minute(6, 4))).unwrap();
    valley
}

#[test]
fn learned_correction_needs_the_past_of_its_own_series() {
    for (name, flaw) in [
        ("past", Flaw::None),
        ("past-late", Flaw::Late),
        ("past-grid", Flaw::Grid),
        ("past-missing", Flaw::Missing),
        ("past-withdrawn", Flaw::Withdrawn),
        ("past-withdrawn-later", Flaw::WithdrawnLater),
    ] {
        let valley = with_past(name, flaw);
        let base = temperatures_of(&valley, 6, "baseline-1");
        let month = frozen(&valley, 6, "baseline-1/month");
        let of = |lead: usize| {
            let details: Value = serde_json::from_str(&month.hours[lead].details).unwrap();
            let count = details["correction"]["errors"]["count"].as_u64();
            let outcome = details["correction"]["outcome"]
                .as_str()
                .unwrap()
                .to_owned();
            let change = month.hours[lead].temperature.clone().unwrap() - base[lead];
            (outcome, count, change)
        };
        let is_whole = matches!(flaw, Flaw::None | Flaw::WithdrawnLater);
        let (outcome, count, change) = of(1);
        if is_whole {
            assert_eq!((outcome.as_str(), count), ("applied", Some(240)), "{name}");
            assert!((change - 2.5).abs() < 1e-9, "{name}: {change}");
        } else {
            assert_eq!(
                (outcome.as_str(), count),
                ("insufficient", Some(239)),
                "{name}"
            );
            assert_eq!(change, 0.0);
        }
        // The past of 240 hours has 10 dates, the flawed hour is another one.
        let daily = frozen(&valley, 6, "baseline-1/hour30d");
        let details: Value = serde_json::from_str(&daily.hours[1].details).unwrap();
        assert_eq!(details["correction"]["errors"]["count"], 10, "{name}");
        // It starts from the uncorrected temperature too.
        let change = daily.hours[1].temperature.clone().unwrap() - base[1];
        assert!((change - 2.5).abs() < 1e-9, "{name}: {change}");
        // The hour of the cutoff is never ahead, and the second lead has no past at all.
        for lead in [0, 2] {
            assert_eq!(of(lead), ("insufficient".to_owned(), Some(0), 0.0));
        }
    }
}

/// Every correction stands beside the uncorrected series and beside those before it.
#[test]
fn corrections_of_a_series_are_compared_with_each_other() {
    let mut valley = with_past("compared", Flaw::None);
    let base = temperatures_of(&valley, 6, "baseline-1");
    valley.measure(minute(7, 1), base[1] + 1.0, Quality::Ok, minute(7, 2));
    valley.close(8);
    let report = valley.replay("operational", [6, 6, 8], "report");
    let cells = [
        ("series", "baseline-1"),
        ("sample", "all"),
        ("period", "all"),
        ("lead_from", "1"),
        ("lead_to", "6"),
    ];
    let columns = [
        "method",
        "control",
        "bias",
        "bias_control",
        "n_applied",
        "n_raw_return",
    ];
    let found = report.rows("corrections.csv", &cells, &columns);
    let row = |method, control, bias, common| {
        let applied = if method == "short" {
            ["0", "1"]
        } else {
            ["1", "0"]
        };
        [method, control, bias, common, applied[0], applied[1]]
    };
    let (raw, warmer) = ("-1.000000", "1.500000");
    assert_eq!(
        found,
        [
            row("month", "static", warmer, raw),
            row("hour30d", "static", warmer, raw),
            row("hour30d", "month", warmer, warmer),
            row("short", "static", raw, raw),
            row("short", "month", raw, warmer),
            row("short", "hour30d", raw, warmer),
        ]
    );
    // Without a corrected hour nothing is left of the short one.
    let cells = [("sample", "applied"), ("method", "short")];
    assert!(report.rows("corrections.csv", &cells, &columns).is_empty());
}

pub const MIX: &str = "trio/nearest/k65";
/// Hours of the hut that nobody has ever measured, and those that came only later.
const SILENT: std::ops::RangeInclusive<i64> = -50..=-45;
const LATE: std::ops::RangeInclusive<i64> = -40..=-31;

/// Numbers without any order from -1 to 1.
fn noise(number: i64, salt: i64) -> f64 {
    let mixed = (number * 7919 + salt * 104_729).rem_euclid(1009);
    mixed as f64 / 504.0 - 1.0
}

/// Forecasts of 0 degrees for all stations. What Adygene has now the hut has 4 hours later.
fn with_stations(name: &str) -> Valley {
    with_forecasts(name, |_| 0.0)
}

/// The same with other forecasts, by the number of the hour that they are for.
pub fn with_forecasts(name: &str, told: fn(i64) -> f64) -> Valley {
    let mut valley = Valley::new(name);
    let hut = ControlPoint::hut(valley.config.project.station.location(), 3370.0);
    let points = ala::ingest::control_points(hut);
    let snapshot = Sha256Digest::of(b"snapshot");
    for number in -600..=0 {
        for (place, point) in (0..).zip(&points[..4]) {
            // The hut and Big Ala-Archa share one node of two, only in the first source.
            let run = |source: u32| {
                let of_both = if source == 0 && place % 2 == 0 {
                    9
                } else {
                    place
                };
                let nodes = [10 * source + of_both, 10 * source + 4 + place];
                let nodes = nodes.map(|index| serde_json::json!({ "index": index }));
                serde_json::json!({"runs": [{
                    "source": "one", "access": "native_grib", "grid": "test",
                    "geometry": format!("geometry {source}"), "fit": "nearest",
                    "nodes": nodes,
                }]})
            };
            let details = serde_json::json!({"sources": [run(0), run(1), run(2)]}).to_string();
            let frozen = |lead: i64| FrozenHour {
                start: hour(number + lead).start(),
                temperature: Ok(told(number + lead)),
                details: r#"{"parts":[{"run":0},{"run":0},{"run":0}]}"#.to_owned(),
            };
            let hours = [1, 3, 6, 12, 24].map(frozen);
            let key = ala::store::ForecastKey {
                cutoff: hour(number),
                site: point.id.clone(),
                site_version: point.version(),
                variant: MIX.to_owned(),
            };
            let at = minute(number, 3);
            let kept = valley
                .log
                .freeze(&key, snapshot, (&details, &hours), || Some(at));
            assert_eq!(kept.unwrap(), Admission::New(1));
        }
        for site in [isoc::ADYGENE, isoc::BIG_ALA_ARCHA] {
            let salt = i64::from(site == isoc::ADYGENE);
            let times: &[i64] = if salt == 1 { &[0] } else { &[-16, 14] };
            let samples = times
                .iter()
                .map(|minutes| (*minutes, 5.0 * noise(number, salt)));
            measure_at(&mut valley, site, number, samples.collect());
        }
        if !SILENT.contains(&number) && !LATE.contains(&number) {
            let celsius = 5.0 * noise(number - 4, 1);
            valley.measure(minute(number, 0), celsius, Quality::Ok, minute(number, 20));
        }
        if number + 1 == *LATE.end() + 1 {
            for late in LATE {
                let celsius = 5.0 * noise(late - 4, 1);
                valley.measure(minute(late, 0), celsius, Quality::Ok, minute(number + 1, 0));
            }
        }
    }
    valley.close(1);
    valley
}

fn measure_at(valley: &mut Valley, site: isoc::Site, number: i64, samples: Vec<(i64, f64)>) {
    let stream = isoc::STREAMS
        .iter()
        .find(|one| one.site == site && one.quantity == isoc::Quantity::Temperature);
    let stream = stream.unwrap();
    let series = StationSeries {
        source: isoc::ISOC.parse().unwrap(),
        station: site.name.to_owned(),
        channel: stream.channel.to_owned(),
        host: stream.host.to_owned(),
        device: String::new(),
        field: stream.field.to_owned(),
        unit: stream.quantity.sent_unit().to_owned(),
    };
    let sample = |(minutes, celsius): (i64, f64)| StationSample {
        observed_at: minute(number, minutes),
        since: None,
        is_rounded: false,
        value: Some(celsius),
        text: None,
        message: None,
        qc: Quality::Ok,
    };
    let window = (minute(number, -20).second(), minute(number, 18).second());
    let ready = minute(number, 19);
    let answer = StationAnswer {
        source: series.source.clone(),
        channel: series.channel.clone(),
        fields: [series.field.clone()].into(),
        window,
        settled_until: window.1,
        series: [(series, samples.into_iter().map(sample).collect())].into(),
        sha256: Sha256Digest::of(b"answer"),
        received_at: ready,
    };
    let taken = valley
        .stations
        .accept(Origin::Live, &answer, &Default::default(), || Some(ready));
    taken.unwrap();
}

#[test]
fn t15_stations_are_compared_out_of_the_journal() {
    let valley = with_stations("stations");
    let report = valley.replay("operational", [-576, 0, 1], "report");

    let cells = [
        ("composition", MIX),
        ("lead", "3"),
        ("station_a", "hut"),
        ("values", "plain"),
    ];
    let columns = ["station_b", "label_b", "sources", "shared_nodes", "n"];
    let found = report.rows("stations.csv", &cells, &columns);
    // Neither the silent hours nor the station that was never heard are filled in.
    let hours = (598 - 6).to_string();
    let row = |station, label, shared| [station, label, "3", shared, hours.as_str()];
    assert_eq!(
        found,
        [
            row("isoc/Big Ala-Archa", "nearest", "1"),
            row("isoc/Big Ala-Archa", "nearest_common", "1"),
            row("isoc/Big Ala-Archa", "between_common", "1"),
            row("isoc/Adygene", "nearest", "0"),
        ]
    );

    let trial = |station: &str, lead: &str, work: &str, method: &str, columns: &[&str]| {
        let cells = [
            ("composition", MIX),
            ("station", station),
            ("lead", lead),
            ("work", work),
            ("method", method),
        ];
        report.rows("neighbours.csv", &cells, columns)
    };
    let columns = [
        "sample",
        "n_planned",
        "n_paired",
        "decision",
        "taught_until",
        "judged_from",
    ];
    let found = trial("isoc/Adygene", "3", "usual", "both", &columns);
    let (until, from) = (hour(-230).to_string(), hour(-134).to_string());
    let row = |sample, planned, paired| [sample, planned, paired, "insufficient", &until, &from];
    assert_eq!(found[0][0], "both_known");
    assert_eq!(found[1][0], "common");
    assert_eq!(found[1][3..], row("", "", "")[3..]);
    let factor = |name: &str| {
        let found = trial("isoc/Adygene", "3", "usual", "both", &[name]);
        found[0][0].parse::<f64>().unwrap()
    };
    assert!((factor("factor_both_station") - 1.0).abs() < 0.1);
    assert!(factor("factor_both_hut").abs() < 0.1);
    assert!(factor("mae") < 0.5 && factor("mae_control") > 1.0);
    // A station without measurements gives nothing at all.
    let found = trial(
        "isoc/Golubin",
        "3",
        "usual",
        "both",
        &["n_taught", "factor_remote", "n_paired"],
    );
    assert_eq!(found[0], ["0", "", "0"]);

    // The outage hides 48 hours, and in its first one the hour before is still fresh.
    let of = |work: &str| {
        let found = trial(
            "isoc/Adygene",
            "1",
            work,
            "remote",
            &["sample", "n_planned"],
        );
        found[0].clone()
    };
    assert_eq!(of("hidden_48h"), ["hut_unknown", "48"]);
    let columns = [
        "work",
        "first_outage",
        "n_outages",
        "n_cutoffs",
        "n_known",
        "n_late",
        "n_never",
    ];
    let found = report.rows("station_outages.csv", &[("station", "hut")], &columns);
    let start = hour(-110).to_string();
    let expected = [
        vec!["usual", "", "0", "135", "120", "9", "6"],
        vec!["hidden_6h", &start, "2", "12", "0", "12", "0"],
        vec!["hidden_48h", &start, "1", "49", "0", "49", "0"],
        vec!["hidden_168h", "", "0", "0", "0", "0", "0"],
    ];
    assert_eq!(found, expected);
}

#[test]
fn t15_places_without_a_sensor_are_tried_in_turn() {
    let valley = with_stations("transfer");
    let report = valley.replay("operational", [-576, 0, 1], "report");
    let of = |withheld: &str, method: &str, columns: &[&str]| {
        let cells = [
            ("composition", MIX),
            ("lead", "3"),
            ("withheld", withheld),
            ("method", method),
        ];
        report.rows("transfer.csv", &cells, columns)
    };
    let columns = ["station", "n_taught", "n_planned", "decision"];
    let found = of("station", "regional", &columns);
    let names = [
        "hut",
        "isoc/Golubin",
        "isoc/Big Ala-Archa",
        "isoc/Adygene",
        "all",
    ];
    let of_row = |cell: usize| {
        found
            .iter()
            .map(|row| row[cell].as_str())
            .collect::<Vec<_>>()
    };
    assert_eq!(of_row(0), names);
    assert!(found.iter().all(|row| row[3] == "insufficient"));
    assert_eq!(of_row(2), ["135", "135", "135", "135", ""]);
    assert!(
        found[..4]
            .iter()
            .all(|row| row[1].parse::<usize>().unwrap() > 300)
    );

    // Nobody is left to learn from.
    let found = of(
        "valley",
        "regional",
        &["n_taught", "factor", "n_paired", "decision"],
    );
    let nothing = ["0", "", "0", "insufficient"];
    assert_eq!(found[..4], [nothing; 4]);
    assert_eq!(found[4], ["", "", "", "insufficient"]);

    // The hut is never the place, and both parts are judged in the same hours.
    let columns = ["station", "factor", "n_paired", "mae_control"];
    let (half, whole) = (
        of("station", "hut_0.5", &columns),
        of("station", "hut_1", &columns),
    );
    assert_eq!((half.len(), whole.len()), (4, 4));
    assert_eq!(
        (&half[1][0], &half[1][1]),
        (&names[2].to_owned(), &"0.500000".to_owned())
    );
    for (half, whole) in half.iter().zip(&whole) {
        assert_eq!((&half[0], &half[2..]), (&whole[0], &whole[2..]));
    }
    // The last three hours are not over yet, and a station without measurements has none.
    assert_eq!(half[0][2], "0");
    assert_eq!(half[2][2], "132");
}

/// The forecast with AIFS is reported beside the usual one, both are calculated again.
#[test]
fn forecast_with_aifs_is_replayed_by_its_own_composition() {
    let mut valley = Valley::new("with-aifs");
    valley.icon(0, -8.0, minute(5, 0));
    put_levels(
        &mut valley,
        "aifs025",
        ["2t", "sp", "gh", "t"],
        minute(5, 0),
    );
    valley.close(6);
    valley.freeze(6, minute(6, 3));
    let freeze = |composition, number| {
        let models = (&valley.store, &valley.catalog);
        let closed = (hour(number), valley.snapshot(number));
        let time = Some(minute(number, 4));
        hut::freeze(&valley.config, composition, models, closed, || time).unwrap()
    };
    assert!(freeze(Composition::WithAifs, 6).is_some());
    valley.close(10);
    let columns = ["variant", "cutoff", "reproduced"];
    let report = valley.replay("operational", [6, 6, 10], "kept");
    let cutoff = hour(6).to_string();
    let kept = report.rows("forecasts.csv", &[], &columns);
    let expected = ["baseline-1", "baseline-1/aifs"].map(|one| [one, &*cutoff, "same"]);
    assert_eq!(kept, expected);
    let forecast = |report: &Report, method: &str| {
        let target = hour(7).to_string();
        let cells = [("method", method), ("target", &*target)];
        report.rows("pairs.csv", &cells, &["forecast_c"]).concat()
    };
    let usual = forecast(&report, "baseline-1");
    assert_ne!(forecast(&report, "baseline-1/aifs"), usual);

    // The archive has it only where AIFS is loaded.
    valley.replay("simulated", [7, 7, 10], "without");
    valley.config.node.sources.aifs025 = true;
    valley.replay("simulated", [7, 7, 10], "with");
    for (name, count) in [("without", 1), ("with", 2)] {
        let report = Report(valley.root.0.join(name).join("as-assumed"));
        assert_eq!(report.rows("forecasts.csv", &[], &["cutoff"]).len(), count);
        let delays = &report.manifest()["assumed_delays_s"];
        assert_eq!(delays["aifs025"] == 21_300, count == 2, "{delays}");
    }
}
