use ala::core::Window;
use ala::domain::{StationSample, StationSeries};
use ala::ingest::wis2::WIS2;
use ala::ingest::{FitSet, RainTrial};
use serde_json::Value;

use super::super::rain::{evening_of, make};
use super::*;

const FIRST: &str = "2026-10-01T12:00:00Z";
const STATION: &str = "0-417-0-38486";
const CLOUDS: &str = "CLOUD COVERING MORE THAN 1/2 OF THE SKY THROUGHOUT THE APPROPRIATE PERIOD";
/// Evenings after the first one. The last outing of the training starts on the 10th of
/// October, 36 hours later its mark is taken, and the test may begin after 72 more.
const TRAINING: std::ops::Range<i64> = 0..9;
const TEST: std::ops::Range<i64> = 14..17;
/// Everything about the last outing is known.
const END: i64 = 18;
/// This one has no forecast.
const LOST: i64 = 4;
/// The server has come to it only when the outing had begun.
const LATE: i64 = 5;
/// One of its reports is not there in time, the others are dry.
const UNKNOWN: i64 = 7;
/// Seconds after the end of that outing when the report has come after all, too late for the
/// usual delay of a day.
const COMES_S: i64 = 26 * HOUR_S;
/// The same of a day that has a mark, and the report never comes.
const PARTLY: i64 = 6;

/// Every second day is wet, both for the ensemble and for the observers.
fn is_wet(day: i64) -> bool {
    day % 2 == 0
}

impl Stand {
    /// Reports of the whole outing that comes after the evening.
    fn observe(&self, evening: UtcHour, is_wet: bool, hours: &[i64], after_s: i64) {
        let mut stations = Stations::open(&self.config.node.root, self.config.node.mode).unwrap();
        for &hours in hours {
            let time = evening.checked_add(hours).unwrap();
            let present = if is_wet && hours == 21 {
                "CONTINUOUS FALL OF SNOWFLAKES"
            } else {
                "STATE OF SKY ON THE WHOLE UNCHANGED"
            };
            let parts = [
                ("present_weather", present),
                ("past_weather1", CLOUDS),
                ("past_weather2", CLOUDS),
            ];
            let series = parts.map(|(field, text)| {
                let series = StationSeries {
                    source: WIS2.parse().unwrap(),
                    station: "Ala-Archa".to_owned(),
                    channel: STATION.to_owned(),
                    host: String::new(),
                    device: String::new(),
                    field: field.to_owned(),
                    unit: "CODE TABLE".to_owned(),
                };
                let sample = StationSample {
                    observed_at: at(time, 0),
                    since: None,
                    is_rounded: false,
                    value: None,
                    text: Some(text.to_owned()),
                    message: None,
                    qc: Quality::Ok,
                };
                (series, vec![sample])
            });
            let window = (time.start(), time.start().checked_add(600).unwrap());
            let answer = StationAnswer {
                source: WIS2.parse().unwrap(),
                channel: STATION.to_owned(),
                fields: parts.map(|(field, _)| field.to_owned()).into(),
                window,
                settled_until: window.1,
                series: series.into(),
                sha256: Sha256Digest::of(b"answer"),
                received_at: at(time, after_s),
            };
            let ready = || Some(at(time, after_s));
            let taken = stations.accept(Origin::Live, &answer, &Default::default(), ready);
            assert_eq!(taken.unwrap().new, 3);
        }
    }

    fn two_weeks(name: &str) -> Self {
        Self::with_days(name, TRAINING.chain(TEST).collect())
    }

    fn with_days(name: &str, days: Vec<i64>) -> Self {
        let mut stand = Self::new(name);
        for &day in &days {
            let evening = days_after(hour(FIRST), day);
            let water_mm = if is_wet(day) { 2.0 } else { 0.0 };
            let weather = Weather {
                water_mm,
                ..CHANGING
            };
            if day != LOST {
                let ready = at(evening, -4 * HOUR_S);
                stand.put_part(evening, &weather, 0..MEMBERS, &|name| name == "tp", ready);
            }
            let hours = [15, 18, 21, 24];
            let told = if [UNKNOWN, PARTLY].contains(&day) {
                &hours[..3]
            } else {
                &hours
            };
            if day == TEST.start && days.contains(&UNKNOWN) {
                let evening = days_after(hour(FIRST), UNKNOWN);
                stand.observe(evening, false, &hours[3..], COMES_S);
            }
            stand.observe(evening, is_wet(day), told, 700);
        }
        for &day in &days {
            let seconds = if day == LATE { 13 * HOUR_S } else { 60 };
            stand.fix(days_after(hour(FIRST), day), seconds);
        }
        stand.close(days_after(hour(FIRST), END));
        stand
    }

    fn path(&self, name: &str) -> PathBuf {
        self.config.node.root.join(name)
    }

    fn register(&self, file: &str, now: UtcInstant) -> Result<String, String> {
        let evening = |day| days_after(hour(FIRST), day);
        let step = Step::Register {
            name: "rain-1".to_owned(),
            days: 1,
            hours: 12,
            evenings: [
                evening(TRAINING.start),
                evening(TRAINING.end - 1),
                evening(TEST.start),
                evening(TEST.end - 1),
            ],
            file: self.path(file),
        };
        make(&self.config, &self.settings, step, now).map_err(|error| error.to_string())
    }

    fn run(&self, file: &str, dir: &str) -> Result<String, String> {
        let step = Step::Run {
            file: self.path(file),
            dir: self.path(dir),
        };
        let now = at(days_after(hour(FIRST), END), 0);
        make(&self.config, &self.settings, step, now).map_err(|error| error.to_string())
    }
}

#[test]
fn j15_calibration_is_trained_on_the_kept_evenings_and_stays_out_of_force() {
    let stand = Stand::two_weeks("rain");
    let registered = at(days_after(hour(FIRST), 12), 0);
    assert_eq!(
        stand.register("trial.json", registered).unwrap(),
        "registered rain-1 with 5 outings"
    );
    // A trial is written once.
    assert!(stand.register("trial.json", registered).is_err());

    let before = stand.entries(days_after(hour(FIRST), TEST.start));
    let told = stand.run("trial.json", "result").unwrap();
    assert!(told.starts_with("rain-1: 5 outings, 4 absent; test 3 outings, 0 absent"));
    // Three days from the 16th on: wet, dry, wet. Neither spell has a dry day on both sides.
    let lacks = [
        "main: 3 independent days of 30",
        "main: 0 complete episodes of 30",
        "autumn: 3 independent days of 30",
        "autumn: 0 complete episodes of 30",
    ];
    let end = format!("Not enough data: {}. Nothing is in force", lacks.join(", "));
    assert!(told.ends_with(&end), "{told}");
    let read = |name: &str| fs::read(stand.path("result").join(name)).unwrap();
    let trial: RainTrial = serde_json::from_slice(&read("trial.json")).unwrap();
    let rows = trial.train_rows.iter();
    let found: Vec<_> = rows.map(|one| (one.water, one.is_marked)).collect();
    let (wet, dry) = ((8.0, true), (0.0, false));
    for (found, wanted) in found.iter().zip([wet, dry, wet, dry, wet]) {
        assert!((found.0 - wanted.0).abs() < 1e-5 && found.1 == wanted.1);
    }
    let set = FitSet::parse("rain-1", &read("fits.json")).unwrap();
    let later = days_after(hour(FIRST), END);
    let fit = set.choose(&trial.key, later).unwrap().fit;
    assert!(fit.probability(8.0).unwrap() > 0.5 && fit.probability(0.0).unwrap() < 0.5);
    let result: Value = serde_json::from_slice(&read("result.json")).unwrap();
    assert_eq!(result["is_in_force"], false);
    assert_eq!(result["result"]["absent"], serde_json::json!([4, 0]));
    assert_eq!(result["result"]["has_enough_data"], false);
    assert_eq!(result["result"]["shortages"], serde_json::json!(lacks));
    // Neither the evenings nor an earlier result are touched.
    assert_eq!(stand.entries(days_after(hour(FIRST), TEST.start)), before);
    assert!(stand.run("trial.json", "result").is_err());
}

#[test]
fn j21_trial_registered_late_or_changed_is_refused() {
    let stand = Stand::two_weeks("rain-late");
    // The first outing of the test starts on the 16th, two days are left before it.
    let error = stand.register("late.json", at(days_after(hour(FIRST), 13), 1));
    assert!(error.unwrap_err().contains("after its test had begun"));
    assert!(!stand.path("late.json").exists());

    let registered = at(days_after(hour(FIRST), 12), 0);
    stand.register("trial.json", registered).unwrap();
    let text = fs::read_to_string(stand.path("trial.json")).unwrap();
    let mut trial: RainTrial = serde_json::from_str(&text).unwrap();
    trial.train_rows[0].water += 1.0;
    fs::write(
        stand.path("other.json"),
        serde_json::to_vec(&trial).unwrap(),
    )
    .unwrap();
    let error = stand.run("other.json", "other").unwrap_err();
    assert!(error.contains("do not have their digest"), "{error}");
    assert!(!stand.path("other").exists());

    // Without the delay the last report of every outing is not here yet.
    let mut trial: RainTrial = serde_json::from_str(&text).unwrap();
    trial.truth_delay_h = 0;
    let trial = serde_json::to_vec(&trial).unwrap();
    fs::write(stand.path("hasty.json"), trial).unwrap();
    let error = stand.run("hasty.json", "hasty").unwrap_err();
    assert!(error.contains("was late"), "{error}");
}

#[test]
fn j21_trial_goes_on_without_the_log_of_its_training() {
    let stand = Stand::two_weeks("rain-log");
    let registered = at(days_after(hour(FIRST), 12), 0);
    stand.register("trial.json", registered).unwrap();
    let whole = stand.run("trial.json", "whole").unwrap();
    assert!(whole.contains("5 outings of the training are the same, 0 are gone, 0 have changed"));

    // The same evenings of the test, and nothing is left of those before it.
    let cleaned = Stand::with_days("rain-cleaned", TEST.collect());
    fs::copy(stand.path("trial.json"), cleaned.path("trial.json")).unwrap();
    let told = cleaned.run("trial.json", "result").unwrap();
    assert!(told.contains("0 outings of the training are the same, 5 are gone, 0 have changed"));
    let result = |stand: &Stand, dir: &str| -> Value {
        let text = fs::read(stand.path(dir).join("result.json")).unwrap();
        serde_json::from_slice(&text).unwrap()
    };
    let (whole, cleaned) = (result(&stand, "whole"), result(&cleaned, "result"));
    assert_eq!(cleaned["result"], whole["result"]);
    assert_eq!(
        cleaned["training_in_log"]["gone"].as_array().unwrap().len(),
        5
    );

    // The trial has a longer delay of its own, and with it the last report of one more
    // outing is there. The registered rows do not have this outing.
    let text = fs::read_to_string(stand.path("trial.json")).unwrap();
    let mut trial: RainTrial = serde_json::from_str(&text).unwrap();
    trial.truth_delay_h = 30;
    // So long after the last outing the reports are not complete yet.
    trial.test[1] = trial.test[1].checked_add(-DAY_S).unwrap();
    fs::write(stand.path("slow.json"), serde_json::to_vec(&trial).unwrap()).unwrap();
    let told = stand.run("slow.json", "slow").unwrap();
    assert!(told.contains("5 outings of the training are the same, 0 are gone, 1 have changed"));
}

#[test]
fn evening_of_an_outing_is_found_by_the_local_date() {
    let evening = hour(FIRST);
    for minutes in [360, 540] {
        let local = UtcOffset::from_minutes(minutes);
        for days in 1..=3 {
            let window = Window::after(evening, local, days, 6, 12).unwrap();
            let start = window.interval().start();
            assert_eq!(evening_of(start, days, 12, local).unwrap(), evening);
        }
    }
}
