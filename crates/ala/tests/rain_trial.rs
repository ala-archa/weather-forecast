//! Training of the calibration for the mark of rain and its trial on later days: J15 and
//! J21 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use ala::core::{RainTrainingError, Window};
use ala::domain::{Sha256Digest, UtcHour, UtcInstant, UtcSecond};
use ala::ingest::wis2::MARK_VERSION;
use ala::ingest::{
    ALGORITHM, CONTROL, EnsembleId, FitEntry, FitKey, FitSet, FitSetError, NoFit, RainRow,
    RainTrial, RainTrialError, RainTrialResult, RunChoice, rows_digest,
};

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
    let window = Window::after(cutoff, days, 6, hours).unwrap();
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
    train: Vec<RainRow>,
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
            },
            train,
            test,
            now: at("2026-07-25T00:00:00Z").into(),
        }
    }

    fn run(&self) -> Result<RainTrialResult, RainTrialError> {
        self.trial.run(&self.train, &self.test, self.now)
    }

    /// With the rows of the training registered as they are now.
    fn run_registered(&mut self) -> Result<RainTrialResult, RainTrialError> {
        self.trial.train_sha256 = rows_digest(&self.train).unwrap();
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
    assert!(case.trial.check(&case.train).is_ok());
    for name in ["", "rain 1", "дождь", &"x".repeat(65)] {
        case.trial.id = name.to_owned();
        assert_eq!(case.trial.check(&case.train), Err(RainTrialError::Name));
    }
    let mut case = Case::new();
    for row in &mut case.train {
        row.is_marked = true;
    }
    case.trial.train_sha256 = rows_digest(&case.train).unwrap();
    let one = RainTrialError::Training(RainTrainingError::OneOutcome);
    assert_eq!(case.trial.check(&case.train), Err(one));
}

#[test]
fn j21_rows_that_do_not_belong_to_the_trial_are_refused() {
    let start = at("2026-04-15T00:00:00Z");
    let spoil = |change: fn(&mut RainRow)| {
        let mut case = Case::new();
        change(&mut case.train[10]);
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
    case.train.swap(3, 4);
    assert_eq!(case.run_registered(), Err(RainTrialError::Order));
    let mut case = Case::new();
    case.train.push(case.test[0].clone());
    let outside = RainTrialError::OutsidePeriod(case.test[0].start);
    assert_eq!(case.run_registered(), Err(outside));
    // Rows that have changed since the registration, even to better ones.
    let mut case = Case::new();
    case.train[0].is_marked = true;
    assert_eq!(case.run(), Err(RainTrialError::OtherRows));
    let mut case = Case::new();
    case.trial.algorithm = "logistic-l2-2".to_owned();
    assert_eq!(case.run(), Err(RainTrialError::OtherRules));
}

#[test]
fn j21_absent_dates_are_counted_and_an_empty_test_is_no_result() {
    let mut case = Case::new();
    case.train.remove(20);
    case.test.truncate(25);
    let found = case.run_registered().unwrap();
    assert_eq!(found.absent, [1, 5]);
    case.test.clear();
    assert_eq!(case.run(), Err(RainTrialError::NoTest));
    for row in &mut case.train {
        row.is_marked = false;
    }
    case.test = Case::new().test;
    let one = RainTrialError::Training(RainTrainingError::OneOutcome);
    assert_eq!(case.run_registered(), Err(one));
}
