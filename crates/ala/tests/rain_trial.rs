//! Training of the calibration for the mark of rain and its trial on later days: J15 and
//! J21 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use ala::core::{RainTrainingError, Window};
use ala::domain::{Sha256Digest, UtcHour, UtcInstant, UtcOffset, UtcSecond};
use ala::ingest::wis2::MARK_VERSION;
use ala::ingest::{
    ALGORITHM, CONTROL, EnsembleId, FitEntry, FitKey, FitSet, FitSetError, NoFit, RainRow,
    RainTrial, RainTrialError, RainTrialResult, RunChoice, rows_digest,
};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

const DAY_S: i64 = 86_400;

fn at(text: &str) -> UtcSecond {
    text.parse::<UtcHour>().unwrap().start()
}

fn key(days: u32, hours: u32) -> FitKey {
    let cutoff = "2026-04-04T12:00:00Z".parse().unwrap();
    let id = EnsembleId {
        run: at("2026-04-04T00:00:00Z"),
        geometry: Sha256Digest::of(b"grid"),
        node: 7,
    };
    let window = Window::after(cutoff, BISHKEK, days, 6, hours).unwrap();
    FitKey::new(&id, RunChoice::Fixed, days, window, MARK_VERSION)
}

/// Every third day is wet, and a wet day has the mark but for every ninth.
fn rows(first: &str, count: i64) -> Vec<RainRow> {
    let row = |number: i64| {
        let start = at(first).checked_add(number * DAY_S).unwrap();
        RainRow {
            key: key(1, 12),
            start,
            water: if number % 3 == 0 { 4.0 } else { 0.1 },
            is_marked: number % 3 == 0 && number % 9 != 0,
            forecast_ready_at: start.checked_add(-12 * 3600).unwrap().into(),
            mark_ready_at: start.checked_add(13 * 3600).unwrap().into(),
        }
    };
    (0..count).map(row).collect()
}

struct Case {
    trial: RainTrial,
    test: Vec<RainRow>,
    now: UtcInstant,
}

impl Case {
    fn new() -> Self {
        let train = rows("2026-04-05T00:00:00Z", 60);
        let test = rows("2026-06-20T00:00:00Z", 30);
        Self {
            trial: RainTrial {
                id: "rain-1".to_owned(),
                algorithm: ALGORITHM.to_owned(),
                control: CONTROL.to_owned(),
                key: key(1, 12),
                train: [train[0].start, train[59].start],
                test: [test[0].start, test[29].start],
                truth_delay_h: 6,
                registered_at: at("2026-06-10T00:00:00Z").into(),
                train_sha256: rows_digest(&train).unwrap(),
                train_rows: train,
            },
            test,
            now: at("2026-07-25T00:00:00Z").into(),
        }
    }

    fn run(&self) -> Result<RainTrialResult, RainTrialError> {
        self.trial.run(&self.test, self.now, BISHKEK)
    }

    /// With the rows of the training registered as they are now.
    fn run_registered(&mut self) -> Result<RainTrialResult, RainTrialError> {
        self.trial.train_sha256 = rows_digest(&self.trial.train_rows).unwrap();
        self.run()
    }
}

#[test]
fn j15_trained_calibration_serves_only_its_own_outing() {
    let case = Case::new();
    let found = case.run().unwrap();
    assert_eq!((found.days, found.marked), (60, 13));
    assert_eq!((found.test_days, found.test_marked), (30, 6));
    assert_eq!(found.absent, [0, 0]);
    assert!(found.brier < found.control_brier);

    let text = FitSet::write("set-1", vec![found.entry.clone()]).unwrap();
    let set = FitSet::parse("set-1", &text).unwrap();
    let after = "2026-07-25T00:00:00Z".parse().unwrap();
    let chosen = set.choose(&key(1, 12), after).unwrap();
    assert_eq!(chosen.fit.bias, found.entry.bias);
    assert_eq!(chosen.fit.slope, found.entry.slope);
    let before = "2026-07-24T23:00:00Z".parse().unwrap();
    assert_eq!(set.choose(&key(1, 12), before), Err(NoFit::NotReady));

    let mut other_node = key(1, 12);
    other_node.node += 1;
    let mut other_grid = key(1, 12);
    other_grid.geometry = Sha256Digest::of(b"another grid");
    let mut other_mark = key(1, 12);
    other_mark.mark = "ala-archa-mark-2".to_owned();
    for other in [key(2, 12), key(1, 18), other_node, other_grid, other_mark] {
        assert_eq!(set.choose(&other, after), Err(NoFit::Absent));
    }
}

#[test]
fn j15_set_with_an_entry_out_of_its_period_is_not_written() {
    let entry = Case::new().run().unwrap().entry;
    let early = FitEntry {
        ready_at: entry.trained_to,
        ..entry
    };
    let refused = FitSet::write("set-1", vec![early]);
    assert!(matches!(refused, Err(FitSetError::ReadyTooEarly)));
}

#[test]
fn j21_periods_of_the_trial_do_not_touch() {
    let mut case = Case::new();
    // The last outing of the training ends on 3 June at 12, its mark is taken at 18, and
    // 72 hours later the test may begin.
    let nearest = rows("2026-06-07T00:00:00Z", 30);
    case.trial.test = [nearest[0].start, nearest[29].start];
    case.trial.registered_at = at("2026-06-05T00:00:00Z").into();
    case.test = nearest;
    assert!(case.run().is_ok());
    let closer = rows("2026-06-06T00:00:00Z", 30);
    case.trial.test = [closer[0].start, closer[29].start];
    case.trial.registered_at = at("2026-06-04T00:00:00Z").into();
    case.test = closer;
    assert_eq!(case.run(), Err(RainTrialError::Periods));
}

#[test]
fn j21_trial_is_registered_before_its_test_and_ends_after_it() {
    let mut case = Case::new();
    case.trial.registered_at = at("2026-06-18T00:00:00Z").into();
    assert!(case.run().is_ok());
    case.trial.registered_at = at("2026-06-18T01:00:00Z").into();
    assert_eq!(case.run(), Err(RainTrialError::RegisteredLate));

    // The mark of the last outing of the training is taken on the 3rd at 18.
    case.trial.registered_at = at("2026-06-03T18:00:00Z").into();
    assert!(case.run().is_ok());
    case.trial.registered_at = at("2026-06-03T17:00:00Z").into();
    assert_eq!(case.run(), Err(RainTrialError::RegisteredEarly));

    let mut case = Case::new();
    case.now = at("2026-07-19T18:00:00Z").into();
    assert!(case.run().is_ok());
    case.now = at("2026-07-19T17:00:00Z").into();
    assert_eq!(case.run(), Err(RainTrialError::NotOver));
}

#[test]
fn j21_trial_that_cannot_end_well_is_not_registered() {
    let mut case = Case::new();
    assert!(case.trial.check().is_ok());
    for name in ["", "rain 1", "дождь", &"x".repeat(65)] {
        case.trial.id = name.to_owned();
        assert_eq!(case.trial.check(), Err(RainTrialError::Name));
    }
    let mut case = Case::new();
    for row in &mut case.trial.train_rows {
        row.is_marked = true;
    }
    case.trial.train_sha256 = rows_digest(&case.trial.train_rows).unwrap();
    let one = RainTrialError::Training(RainTrainingError::OneOutcome);
    assert_eq!(case.trial.check(), Err(one));
}

#[test]
fn j21_rows_that_do_not_belong_to_the_trial_are_refused() {
    let start = at("2026-04-15T00:00:00Z");
    let spoil = |change: fn(&mut RainRow)| {
        let mut case = Case::new();
        change(&mut case.trial.train_rows[10]);
        case.run_registered().unwrap_err()
    };
    let other = RainTrialError::OtherOuting(start);
    assert_eq!(spoil(|row| row.key = key(2, 12)), other);
    assert_eq!(spoil(|row| row.key.node = 8), other);
    let late = spoil(|row| row.forecast_ready_at = row.start.into());
    assert_eq!(late, RainTrialError::LateForecast(start));
    let late =
        spoil(|row| row.mark_ready_at = row.start.checked_add(18 * 3600 + 1).unwrap().into());
    assert_eq!(late, RainTrialError::LateMark(start));
    let wrong = spoil(|row| row.water = f64::NAN);
    assert_eq!(
        wrong,
        RainTrialError::Training(RainTrainingError::NotAnAmount)
    );

    let mut case = Case::new();
    case.trial.train_rows.swap(3, 4);
    assert_eq!(case.run_registered(), Err(RainTrialError::Order));
    let mut case = Case::new();
    case.trial.train_rows.push(case.test[0].clone());
    let outside = RainTrialError::OutsidePeriod(case.test[0].start);
    assert_eq!(case.run_registered(), Err(outside));
    // Rows that have changed since the registration, even to better ones.
    let mut case = Case::new();
    case.trial.train_rows[0].is_marked = true;
    assert_eq!(case.run(), Err(RainTrialError::OtherRows));
    let mut case = Case::new();
    case.trial.algorithm = "logistic-l2-2".to_owned();
    assert_eq!(case.run(), Err(RainTrialError::OtherRules));
}

#[test]
fn j21_absent_dates_are_counted_and_an_empty_test_is_no_result() {
    let mut case = Case::new();
    case.trial.train_rows.remove(20);
    case.test.truncate(25);
    let found = case.run_registered().unwrap();
    assert_eq!(found.absent, [1, 5]);
    case.test.clear();
    assert_eq!(case.run(), Err(RainTrialError::NoTest));
    for row in &mut case.trial.train_rows {
        row.is_marked = false;
    }
    case.test = Case::new().test;
    let one = RainTrialError::Training(RainTrainingError::OneOutcome);
    assert_eq!(case.run_registered(), Err(one));
}

#[test]
fn j21_trial_with_little_data_says_so() {
    // Every second day has the mark, beginning and ending with a dry one.
    let shortages = |first: &str, days: i64, change: fn(&mut Vec<RainRow>)| {
        let mut case = Case::new();
        let mut test = rows(first, days);
        for (number, row) in test.iter_mut().enumerate() {
            row.is_marked = number % 2 == 1;
        }
        case.trial.test = [test[0].start, test[test.len() - 1].start];
        change(&mut test);
        case.test = test;
        case.now = at("2027-01-01T00:00:00Z").into();
        let found = case.run().unwrap();
        assert_eq!(found.has_enough_data, found.shortages.is_empty());
        found.shortages
    };
    assert!(shortages("2026-06-20T00:00:00Z", 61, |_| ()).is_empty());
    let few = ["main", "summer"].map(|part| format!("{part}: 29 complete episodes of 30"));
    assert_eq!(shortages("2026-06-20T00:00:00Z", 59, |_| ()), few);
    // A dry day that has no row is not known to be dry, so two spells have no end.
    let gap = shortages("2026-06-20T00:00:00Z", 61, |rows| drop(rows.remove(30)));
    let few = ["main", "summer"].map(|part| format!("{part}: 28 complete episodes of 30"));
    assert_eq!(gap, few);
    // Days in a row are one weather: 60 of them with the mark are one day and one episode.
    let long = shortages("2026-06-20T00:00:00Z", 62, |rows| {
        for row in &mut rows[1..61] {
            row.is_marked = true;
        }
        rows[61].is_marked = false;
    });
    let few = ["main", "summer"].map(|part| {
        ["3 independent days", "1 complete episodes"].map(|one| format!("{part}: {one} of 30"))
    });
    assert_eq!(long, few.concat());
    // Enough as a whole, but not in the autumn. 1 September has the mark, and the dry day
    // before it belongs to the summer.
    let autumn = shortages("2026-06-20T00:00:00Z", 81, |_| ());
    assert_eq!(
        autumn,
        [
            "autumn: 8 independent days of 30",
            "autumn: 3 complete episodes of 30"
        ]
    );
}

#[test]
fn j21_log_that_was_cleaned_or_has_changed_is_told_of() {
    let trial = Case::new().trial;
    let mut log = trial.train_rows.clone();
    assert_eq!(trial.against_log(&log).same, 60);
    // The first ten were cleaned away, one is another now, and one was not there before.
    log.drain(..10);
    log[0].water += 0.5;
    let new = rows("2026-06-04T00:00:00Z", 1);
    log.extend(new.clone());
    let found = trial.against_log(&log);
    assert_eq!((found.same, found.gone.len()), (49, 10));
    assert_eq!(found.gone[9], at("2026-04-14T00:00:00Z"));
    assert_eq!(found.changed, [at("2026-04-15T00:00:00Z"), new[0].start]);

    // The digest is that of the rows after a way through the file.
    let text = serde_json::to_vec_pretty(&trial).unwrap();
    let read: RainTrial = serde_json::from_slice(&text).unwrap();
    assert!(read == trial && read.check().is_ok());
}
