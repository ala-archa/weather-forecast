#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Write};
use std::process::{Command, Stdio};

use super::*;
use crate::clock::{Clock, ManualClock};

const START: &str = "2026-12-30T10:00:00Z";

/// State directory of one test.
struct Root(PathBuf);

impl Root {
    fn new(test: &str) -> Self {
        let name = format!("ala-journal-{test}-{}", std::process::id());
        let root = std::env::temp_dir().join(name);
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        fs::create_dir_all(&root).unwrap();
        Self(root)
    }

    fn open(&self) -> Journal {
        let (journal, damaged) = Journal::open(&self.0, 0).unwrap();
        assert_eq!(damaged, None);
        journal
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn name(text: &str) -> Name {
    text.parse().unwrap()
}

fn at(seconds: i64) -> UtcInstant {
    START
        .parse::<UtcInstant>()
        .unwrap()
        .shifted(seconds)
        .unwrap()
}

fn temperature(observed_at: UtcInstant, received_at: UtcInstant, value: f64) -> Observation {
    Observation {
        source: name("hut"),
        key: name("bsbmp_temp_celsius"),
        unit: name("degC"),
        observed_at: Some(observed_at),
        received_at: Some(received_at),
        measured: Measured::new(Some(value), Quality::Ok).unwrap(),
    }
}

/// Events measured and received every minute.
fn minutes(range: std::ops::Range<i64>) -> Vec<Observation> {
    range
        .map(|minute| temperature(at(minute * 60), at(minute * 60 + 1), minute as f64))
        .collect()
}

fn ids(page: &Page) -> Vec<u64> {
    page.samples.iter().map(|sample| sample.id).collect()
}

/// Reads everything page by page, as the valley server does.
fn read_all(journal: &mut Journal) -> Vec<Sample> {
    let (mut samples, mut after) = (Vec::new(), 0);
    loop {
        let epoch = journal.epoch().clone();
        let page = journal.page(Some(&epoch), after).unwrap();
        assert!(page.samples.len() <= PAGE_SAMPLES);
        if page.samples.is_empty() {
            assert_eq!(page.next_after, after);
            return samples;
        }
        after = page.next_after;
        samples.extend(page.samples);
    }
}

#[test]
fn numbers_do_not_depend_on_the_clock() {
    let root = Root::new("clock");
    let mut journal = root.open();
    let clock = ManualClock::new(START.parse().unwrap());
    let mut times = Vec::new();
    for step in [0, 3 * 3600, -9 * 3600, 400 * 86_400, -400 * 86_400] {
        clock.step(step).unwrap();
        clock.advance(60).unwrap();
        let now = clock.read().unwrap().utc;
        times.push(now);
        let recorded = journal.record(&[temperature(now, now, 1.0)]).unwrap();
        assert_eq!(recorded, [Recorded::New(times.len() as u64)]);
        // A restart changes nothing.
        drop(journal);
        journal = root.open();
    }
    assert!(!times.is_sorted());
    let samples = read_all(&mut journal);
    let written: Vec<_> = samples.iter().map(|sample| sample.observed_at).collect();
    assert_eq!(written, times);
    for after in 0..=5 {
        let page = journal.page(None, after).unwrap();
        assert_eq!(ids(&page), (after + 1..=5).collect::<Vec<_>>());
        assert_eq!((page.oldest, page.next_after), (1, 5));
    }
}

#[test]
fn repeated_reading_adds_nothing() {
    let root = Root::new("repeat");
    let mut journal = root.open();
    // The window of 15 minutes moves by one minute, as when a sensor is polled.
    for minute in 0..30 {
        let window = minutes(minute..minute + 15);
        let recorded = journal.record(&window).unwrap();
        let new = recorded
            .iter()
            .filter(|one| matches!(one, Recorded::New(_)));
        assert_eq!(new.count(), if minute == 0 { 15 } else { 1 });
    }
    // The same measurement read later, when the clock is not trusted any more.
    let mut later = temperature(at(60), at(7200), 1.0);
    later.measured = Measured::new(Some(1.0), Quality::ClockUnknown).unwrap();
    assert_eq!(journal.record(&[later]).unwrap(), [Recorded::Repeated]);

    let samples = read_all(&mut journal);
    assert_eq!(samples.len(), 44);
    let first = &samples[1];
    assert_eq!((first.received_at, first.qc), (at(61), Quality::Ok));
}

#[test]
fn another_value_at_the_same_time_is_kept_once() {
    let root = Root::new("collision");
    let mut journal = root.open();
    let both = [
        temperature(at(0), at(1), -15.0),
        temperature(at(0), at(1), -2.44),
    ];
    let new = [Recorded::New(1), Recorded::New(2)];
    assert_eq!(journal.record(&both).unwrap(), new);
    for _ in 0..3 {
        assert_eq!(journal.record(&both).unwrap(), [Recorded::Repeated; 2]);
    }
    let mut others = [
        both[0].clone(),
        both[0].clone(),
        both[0].clone(),
        both[0].clone(),
    ];
    others[0].source = name("other");
    others[1].key = name("other");
    others[2].unit = name("K");
    others[3].measured = Measured::new(None, Quality::Missing).unwrap();
    let new = [3, 4, 5, 6].map(Recorded::New);
    assert_eq!(journal.record(&others).unwrap(), new);
    assert_eq!(journal.record(&others).unwrap(), [Recorded::Repeated; 4]);
}

#[test]
fn observation_without_a_time_gets_no_number() {
    let root = Root::new("no-time");
    let mut journal = root.open();
    let mut unknown = [
        temperature(at(0), at(1), 1.0),
        temperature(at(0), at(1), 1.0),
    ];
    unknown[0].observed_at = None;
    unknown[1].received_at = None;
    assert_eq!(journal.record(&unknown).unwrap(), [Recorded::LocalOnly; 2]);
    // Equal values without a time may be different measurements.
    let expected = [Recorded::LocalOnly, Recorded::Repeated];
    assert_eq!(journal.record(&unknown).unwrap(), expected);
    assert_eq!(journal.record(&minutes(0..1)).unwrap(), [Recorded::New(1)]);
    assert_eq!(read_all(&mut journal).len(), 1);
}

#[test]
fn values_fit_their_quality() {
    use Quality::{ClockUnknown, Invalid, Missing, Ok as Good, Suspect};
    for (value, qc, is_valid) in [
        (Some(0.0), Good, true),
        (None, Good, false),
        (Some(f64::NAN), Good, false),
        (Some(1.0), Suspect, true),
        (None, Suspect, false),
        (None, Missing, true),
        (Some(1.0), Missing, false),
        (None, Invalid, true),
        (Some(99.0), Invalid, true),
        (Some(f64::INFINITY), Invalid, false),
        (Some(1.0), ClockUnknown, true),
        (None, ClockUnknown, true),
    ] {
        assert_eq!(Measured::new(value, qc).is_ok(), is_valid, "{value:?} {qc}");
    }
}

#[test]
fn page_follows_the_contract() {
    let root = Root::new("contract");
    let mut journal = root.open();
    let mut observations = minutes(0..600);
    observations[0].observed_at = Some("2026-12-30T10:00:00.7615Z".parse().unwrap());
    observations[1].measured = Measured::new(None, Quality::Missing).unwrap();
    journal.record(&observations).unwrap();
    let page = journal.page(None, 0).unwrap();
    assert_eq!((page.samples.len(), page.next_after), (256, 256));
    assert_eq!(read_all(&mut journal).len(), 600);

    let json = serde_json::to_value(&page).unwrap();
    let schema = include_str!("../../../../../contracts/observations.schema.json");
    let schema: serde_json::Value = serde_json::from_str(schema).unwrap();
    let item = &schema["properties"]["samples"]["items"];
    for (object, schema) in [(&json, &schema), (&json["samples"][0], item)] {
        let mut required: Vec<_> = schema["required"].as_array().unwrap().iter().collect();
        required.sort_by_key(|name| name.as_str());
        let mut fields: Vec<_> = object.as_object().unwrap().keys().collect();
        fields.sort();
        assert_eq!(required, fields);
    }
    let first = &json["samples"][0];
    assert_eq!(first["observed_at"], "2026-12-30T10:00:00.7615Z");
    assert_eq!(json["samples"][1]["value"], serde_json::Value::Null);
    assert_eq!(serde_json::from_value::<Page>(json).unwrap(), page);
}

#[test]
fn cursor_of_another_journal_is_refused() {
    let root = Root::new("epoch");
    let mut journal = root.open();
    journal.record(&minutes(0..3)).unwrap();
    let old = journal.epoch().clone();
    drop(journal);
    assert_eq!(*root.open().epoch(), old);

    fs::remove_dir_all(root.0.join(DIRECTORY)).unwrap();
    let mut journal = root.open();
    assert_ne!(*journal.epoch(), old);
    let page = journal.page(None, 0).unwrap();
    assert_eq!((page.oldest, page.next_after), (1, 0));
    let refused = journal.page(Some(&old), 0);
    assert!(matches!(refused, Err(JournalError::OtherEpoch { .. })));
    let refused = journal.confirm(&old, 1);
    assert!(matches!(refused, Err(JournalError::OtherEpoch { .. })));
}

#[test]
fn only_given_numbers_are_confirmed() {
    let root = Root::new("confirm");
    let mut journal = root.open();
    journal.record(&minutes(0..10)).unwrap();
    let epoch = journal.epoch().clone();
    for (through, confirmed) in [(4, 4), (4, 4), (2, 4), (10, 10)] {
        journal.confirm(&epoch, through).unwrap();
        let transaction = journal.database.transaction().unwrap();
        assert_eq!(numbers(&transaction).unwrap(), (10, confirmed));
    }
    let refused = journal.page(None, 11);
    let ahead = matches!(
        refused,
        Err(JournalError::Ahead {
            asked: 11,
            last: 10
        })
    );
    assert!(ahead);
    // Confirmed events are still there for another reading.
    assert_eq!(read_all(&mut journal).len(), 10);
}

#[test]
fn only_confirmed_old_events_are_removed() {
    const DAY: i64 = 86_400;
    let root = Root::new("clean");
    let mut journal = root.open();
    let daily: Vec<_> = (0..10)
        .map(|day| temperature(at(day * DAY), at(day * DAY), 1.0))
        .collect();
    journal.record(&daily).unwrap();
    let now = at(9 * DAY);
    assert_eq!(journal.clean_with(now, 3, 0).unwrap(), 0);

    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, 4).unwrap();
    assert_eq!(journal.clean_with(now, 3, 0).unwrap(), 4);
    journal.confirm(&epoch, 10).unwrap();
    // An event that is exactly three days old stays.
    assert_eq!(journal.clean_with(now, 3, 0).unwrap(), 2);
    assert_eq!(journal.clean_with(now, 3, 0).unwrap(), 0);

    let page = journal.page(Some(&epoch), 0).unwrap();
    assert_eq!((page.oldest, ids(&page)), (7, vec![7, 8, 9, 10]));
    assert_eq!(journal.page(Some(&epoch), 6).unwrap(), page);
    let refused = journal.page(Some(&epoch), 5);
    assert!(matches!(
        refused,
        Err(JournalError::Gone {
            after: 5,
            oldest: 7
        })
    ));

    // Numbers go on after everything has been removed and the node is restarted.
    assert_eq!(journal.clean_with(at(99 * DAY), 3, 0).unwrap(), 4);
    drop(journal);
    let mut journal = root.open();
    let page = journal.page(Some(&epoch), 10).unwrap();
    assert_eq!((page.oldest, page.next_after), (11, 10));
    let late = temperature(at(99 * DAY), at(99 * DAY), 1.0);
    assert_eq!(journal.record(&[late]).unwrap(), [Recorded::New(11)]);
    assert!(journal.losses().unwrap().is_empty());
}

#[test]
fn wrong_times_do_not_stop_the_cleaning() {
    const DAY: i64 = 86_400;
    let root = Root::new("clean-clock");
    let mut journal = root.open();
    // The clock was in the future for a while and in the past later.
    let days = [0, 4000, 1, 2, 40, -4000, 41, 5000];
    let events = days.map(|day| temperature(at(day * DAY), at(day * DAY), 1.0));
    journal.record(&events).unwrap();
    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, 8).unwrap();
    // The event of the past waits behind the one of the day 40.
    assert_eq!(journal.clean_with(at(42 * DAY), 30, 0).unwrap(), 4);
    assert_eq!(ids(&journal.page(None, 0).unwrap()), [5, 6, 7, 8]);
}

#[test]
fn loss_on_a_full_disk_is_noted() {
    let root = Root::new("full");
    let mut journal = root.open();
    let kept = ALWAYS_KEPT;
    // A few events are always written.
    journal.record_with(&minutes(0..kept), true).unwrap();
    assert_eq!(read_all(&mut journal).len() as i64, kept);
    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, 10).unwrap();

    // Confirmed events go first.
    journal
        .record_with(&minutes(kept..kept + 10), true)
        .unwrap();
    assert!(journal.losses().unwrap().is_empty());
    for start in [kept + 10, kept + 15] {
        journal
            .record_with(&minutes(start..start + 5), true)
            .unwrap();
    }
    // Repeated events need no room.
    journal
        .record_with(&minutes(kept..kept + 20), true)
        .unwrap();
    let loss = Loss {
        first: 11,
        last: 20,
        received_from: at(10 * 60 + 1),
        received_to: at(19 * 60 + 1),
    };
    assert_eq!(journal.losses().unwrap(), [loss]);
    assert_eq!(journal.page(None, 0).unwrap().oldest, 21);
    let refused = journal.page(Some(&epoch), 10);
    assert!(matches!(
        refused,
        Err(JournalError::Gone {
            after: 10,
            oldest: 21
        })
    ));

    // The next loss after a confirmation is another one.
    journal.confirm(&epoch, 25).unwrap();
    journal
        .record_with(&minutes(kept + 20..kept + 30), true)
        .unwrap();
    let losses = journal.losses().unwrap();
    assert_eq!(losses.len(), 2);
    assert_eq!((losses[1].first, losses[1].last), (26, 30));
}

#[test]
fn free_space_of_the_disk_is_checked() {
    let root = Root::new("space");
    let (mut journal, _) = Journal::open(&root.0, u64::MAX).unwrap();
    let events = minutes(0..ALWAYS_KEPT + 1);
    journal.record(&events).unwrap();
    assert_eq!(journal.losses().unwrap().len(), 1);
}

#[test]
fn journal_of_another_version_is_refused() {
    let root = Root::new("version");
    let journal = root.open();
    let version = DATABASE_VERSION + 1;
    journal
        .database
        .pragma_update(None, "user_version", version)
        .unwrap();
    drop(journal);
    let refused = Journal::open(&root.0, 0);
    assert!(matches!(refused, Err(JournalError::DatabaseVersion(found)) if found == version));
}

/// Not a test by itself: `killed_process_loses_no_event` runs it in another process.
#[test]
fn child_that_records() {
    let Ok(root) = std::env::var("ALA_JOURNAL_ROOT") else {
        return;
    };
    let (mut journal, _) = Journal::open(Path::new(&root), 0).unwrap();
    let mut output = std::io::stdout();
    for minute in 0.. {
        for recorded in journal
            .record(&minutes(minute * 3..minute * 3 + 3))
            .unwrap()
        {
            let Recorded::New(id) = recorded else {
                panic!("{recorded:?}");
            };
            writeln!(output, "recorded {id}").unwrap();
        }
    }
}

#[test]
fn killed_process_loses_no_event() {
    let root = Root::new("killed");
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "store::journal::tests::child_that_records"])
        .arg("--nocapture")
        .env("ALA_JOURNAL_ROOT", &root.0)
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut confirmed = 0;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let Some((_, id)) = line.split_once("recorded ") else {
            continue;
        };
        confirmed = id.parse().unwrap();
        if confirmed == 100 {
            child.kill().unwrap();
        }
    }
    child.wait().unwrap();
    let mut journal = root.open();
    let samples = read_all(&mut journal);
    let last = samples.len() as u64;
    assert!(
        confirmed >= 100 && last >= confirmed,
        "{last} of {confirmed}"
    );
    // Batches are whole and numbers have no holes.
    assert_eq!(last % 3, 0);
    assert!(samples.iter().map(|sample| sample.id).eq(1..=last));
    let next = minutes(last as i64..last as i64 + 1);
    assert_eq!(journal.record(&next).unwrap(), [Recorded::New(last + 1)]);
}

#[test]
fn return_to_an_earlier_state_changes_the_epoch() {
    for is_confirmation in [false, true] {
        let root = Root::new(&format!("rollback-{is_confirmation}"));
        let mut journal = root.open();
        journal.record(&minutes(0..3)).unwrap();
        let old = journal.epoch().clone();
        journal.confirm(&old, 2).unwrap();
        drop(journal);
        let file = root.0.join(DIRECTORY).join(DATABASE);
        let earlier = fs::read(&file).unwrap();
        let mut journal = root.open();
        journal.record(&minutes(3..10)).unwrap();
        drop(journal);
        fs::write(&file, earlier).unwrap();

        let mut journal = root.open();
        assert_eq!(*journal.epoch(), old);
        let refused = if is_confirmation {
            journal.confirm(&old, 10)
        } else {
            journal.page(Some(&old), 10).map(|_| ())
        };
        assert!(matches!(refused, Err(JournalError::OtherEpoch { .. })));
        let epoch = journal.epoch().clone();
        assert_ne!(epoch, old);
        drop(journal);
        // What is left can be read again from the beginning.
        let mut journal = root.open();
        assert_eq!(*journal.epoch(), epoch);
        assert_eq!(read_all(&mut journal).len(), 3);
        let transaction = journal.database.transaction().unwrap();
        assert_eq!(numbers(&transaction).unwrap(), (3, 0));
    }
}

#[test]
fn damaged_journal_is_put_aside() {
    let root = Root::new("damaged");
    let mut journal = root.open();
    journal.record(&minutes(0..2000)).unwrap();
    let old = journal.epoch().clone();
    drop(journal);
    let file = root.0.join(DIRECTORY).join(DATABASE);
    let whole = fs::read(&file).unwrap();
    let mut in_the_middle = whole.clone();
    let middle = whole.len() / 2 / 4096 * 4096;
    in_the_middle[middle..middle + 4096].fill(0xa5);
    let cut = whole[..whole.len() / 2].to_vec();
    for damaged in [in_the_middle, cut, b"not a database".repeat(100)] {
        fs::write(&file, &damaged).unwrap();
        let (mut journal, aside) = Journal::open(&root.0, 0).unwrap();
        assert_eq!(fs::read(aside.unwrap().join(DATABASE)).unwrap(), damaged);
        assert_ne!(*journal.epoch(), old);
        assert_eq!(journal.record(&minutes(0..1)).unwrap(), [Recorded::New(1)]);
    }
}

#[test]
fn last_events_stay_when_the_clock_runs_ahead() {
    let root = Root::new("ahead");
    let mut journal = root.open();
    let count = ALWAYS_KEPT + 5;
    journal.record(&minutes(0..count)).unwrap();
    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, count as u64).unwrap();
    assert_eq!(journal.clean(at(400 * 86_400), 30).unwrap(), 5);
    let repeated = journal.record(&minutes(count - 15..count)).unwrap();
    assert_eq!(repeated, [Recorded::Repeated; 15]);
}

#[test]
fn failed_write_leaves_no_trace() {
    let root = Root::new("failed");
    let mut journal = root.open();
    journal.record(&minutes(0..3)).unwrap();
    let limit = |journal: &Journal, pages: i64| {
        let query = format!("PRAGMA max_page_count = {pages}");
        journal.database.query_row(&query, [], |_| Ok(())).unwrap();
    };
    limit(&journal, 1);
    let refused = journal.record(&minutes(3..3000));
    assert!(
        matches!(refused, Err(JournalError::Database(_))),
        "{refused:?}"
    );
    limit(&journal, 1_000_000);
    assert_eq!(read_all(&mut journal).len(), 3);
    assert_eq!(journal.record(&minutes(3..4)).unwrap(), [Recorded::New(4)]);
}

#[test]
fn every_event_is_forced_to_the_disk() {
    let root = Root::new("full-sync");
    let journal = root.open();
    let level: i64 = journal
        .database
        .pragma_query_value(None, "synchronous", |row| row.get(0))
        .unwrap();
    assert_eq!(level, 2);
}

#[test]
fn absent_value_is_not_a_missing_one() {
    let sample = r#"{"id":1,"source":"hut","key":"t","unit":"degC","value":null,"qc":"missing",
        "observed_at":"2026-12-30T10:00:00Z","received_at":"2026-12-30T10:00:01Z"}"#;
    assert!(serde_json::from_str::<Sample>(sample).is_ok());
    let without = sample.replace(r#""value":null,"#, "");
    assert!(serde_json::from_str::<Sample>(&without).is_err());
}
