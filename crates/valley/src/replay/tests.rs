use std::fs;
use std::path::PathBuf;

use ala::domain::Quality;
use ala::store::Admission;
use ala::wire::{Name, Page, Sample};

use super::*;
use crate::hut::tests::{Root, config, icon};

fn hour(number: i64) -> UtcHour {
    let first: UtcHour = "2026-12-29T00:00:00Z".parse().unwrap();
    first.checked_add(number).unwrap()
}

fn minute(number: i64, minutes: i64) -> UtcInstant {
    UtcInstant::from(hour(number).start())
        .shifted(minutes * 60)
        .unwrap()
}

/// State of a valley that has worked for some hours.
struct Valley {
    config: Loaded<ValleySettings>,
    store: SnapshotStore,
    catalog: Catalog,
    archive: Archive,
    log: ForecastLog,
    samples: u64,
    root: Root,
}

impl Valley {
    fn new(name: &str) -> Self {
        let root = Root::new(&format!("replay-{name}"));
        let config = config(&root);
        let mode = config.node.mode;
        Self {
            store: SnapshotStore::open(&root.0, mode).unwrap(),
            catalog: Catalog::open(&root.0, mode).unwrap(),
            archive: Archive::open(&root.0, config.node.stream.clone()).unwrap(),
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
    }

    fn freeze(&self, number: i64, frozen_at: UtcInstant) {
        let snapshot = Sha256Digest::of(b"snapshot");
        let models = (&self.store, &self.catalog);
        let cutoff = (hour(number), snapshot);
        let frozen = hut::freeze(&self.config, models, cutoff, || Some(frozen_at));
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
    let kept = first.rows("forecasts.csv", &[], &["cutoff", "reproduced"]);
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
        let one = hut::calculate(&valley.config, models, hour(number), Arrivals::Kept).unwrap();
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
    let of = |number| hut::calculate(&valley.config, models, hour(number), Arrivals::Kept).unwrap();
    let mut wrong = of(8);
    wrong.hours[1].temperature = Ok(0.0);
    let other = of(9)
        .details
        .replace("ready_at\":\"2026", "ready_at\":\"2025");
    let snapshot = Sha256Digest::of(b"snapshot");
    for (number, details, hours) in [(8, &wrong.details, &wrong.hours), (9, &other, &of(9).hours)] {
        let time = Some(minute(number, 3));
        let contents = (details.as_str(), hours.as_slice());
        valley
            .log
            .freeze(&key(number), snapshot, contents, || time)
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
    is(&codes("baseline-1", 8)[1], "no_forecast", "ok");
    // At 8:00 the hours 7 and 8 are over, and the hour 9 is still ahead.
    let late = codes("late", 6);
    is(&late[0], "ok", "no_sample");
    is(&late[1], "after_target", "ok");
    is(&late[2], "after_target", "ok");
    is(&late[3], "ok", "ok");

    let cells = [("lead_from", "1"), ("lead_to", "71"), ("period", "all")];
    let columns = [
        "method",
        "n_planned",
        "n_truth",
        "n_forecast",
        "n_paired",
        "n_targets",
    ];
    assert_eq!(
        report.rows("scores.csv", &cells, &columns),
        [
            ["baseline-1", "213", "6", "5", "5", "3"],
            ["gfs", "213", "6", "0", "0", "0"],
            ["icon", "213", "6", "5", "5", "3"],
            ["ifs", "213", "6", "0", "0", "0"],
            ["late", "213", "6", "1", "1", "1"],
        ]
    );
    // The same values of the only run by its own leads, and nothing for a blend.
    let cells = [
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
            ["forecast", "no_forecast", "12"],
            ["forecast", "no_model", "3"],
            ["forecast", "ok", "1"],
            ["truth", "ok", "6"],
            ["truth", "pending", "12"],
        ]
    );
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
    assert_eq!(real.rows("forecasts.csv", &[], &["cutoff"]).len(), 0);
    let assumed = valley.replay("simulated", [3, 4, 10], "assumed");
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
    let manifest = assumed.manifest();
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
