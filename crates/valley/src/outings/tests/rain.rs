use ala::domain::{StationSample, StationSeries};
use ala::ingest::wis2::WIS2;
use ala::ingest::{FitSet, RainRow, RainTrial};
use serde_json::Value;

use super::super::rain::make;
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
/// One of its reports has never come, the others are dry.
const UNKNOWN: i64 = 7;
/// The same of a day that has a mark.
const PARTLY: i64 = 6;

/// Every second day is wet, both for the ensemble and for the observers.
fn is_wet(day: i64) -> bool {
    day % 2 == 0
}

impl Stand {
    /// Reports of the whole outing that comes after the evening.
    fn observe(&self, evening: UtcHour, is_wet: bool, hours: &[i64]) {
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
                received_at: at(time, 700),
            };
            let ready = || Some(at(time, 700));
            let taken = stations.accept(Origin::Live, &answer, &Default::default(), ready);
            assert_eq!(taken.unwrap().new, 3);
        }
    }

    fn two_weeks(name: &str) -> Self {
        let mut stand = Self::new(name);
        let days: Vec<_> = TRAINING.chain(TEST).collect();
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
            stand.observe(evening, is_wet(day), told);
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
    assert!(told.ends_with("Nothing is in force"));
    let read = |name: &str| fs::read(stand.path("result").join(name)).unwrap();
    let rows: Vec<RainRow> = serde_json::from_slice(&read("train.json")).unwrap();
    let found: Vec<_> = rows.iter().map(|one| (one.water, one.is_marked)).collect();
    let (wet, dry) = ((8.0, true), (0.0, false));
    for (found, wanted) in found.iter().zip([wet, dry, wet, dry, wet]) {
        assert!((found.0 - wanted.0).abs() < 1e-5 && found.1 == wanted.1);
    }
    let trial: RainTrial = serde_json::from_slice(&read("trial.json")).unwrap();
    let set = FitSet::parse("rain-1", &read("fits.json")).unwrap();
    let later = days_after(hour(FIRST), END);
    let fit = set.choose(&trial.key, later).unwrap().fit;
    assert!(fit.probability(8.0).unwrap() > 0.5 && fit.probability(0.0).unwrap() < 0.5);
    let result: Value = serde_json::from_slice(&read("result.json")).unwrap();
    assert_eq!(result["is_in_force"], false);
    assert_eq!(result["result"]["absent"], serde_json::json!([4, 0]));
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
    trial.train[0] = trial.train[0].checked_add(DAY_S).unwrap();
    fs::write(
        stand.path("other.json"),
        serde_json::to_vec(&trial).unwrap(),
    )
    .unwrap();
    let error = stand.run("other.json", "other").unwrap_err();
    assert!(error.contains("not those that were registered"), "{error}");
    assert!(!stand.path("other").exists());

    // Without the delay the last report of every outing is not here yet.
    let mut trial: RainTrial = serde_json::from_str(&text).unwrap();
    trial.truth_delay_h = 0;
    let trial = serde_json::to_vec(&trial).unwrap();
    fs::write(stand.path("hasty.json"), trial).unwrap();
    let error = stand.run("hasty.json", "hasty").unwrap_err();
    assert!(error.contains("not those that were registered"), "{error}");
}
