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

fn temperature(observed_at: UtcInstant, value: f64) -> Observation {
    Observation {
        source: name("hut"),
        key: name("bsbmp_temp_celsius"),
        unit: name("degC"),
        observed_at: Some(observed_at),
        measured: Measured::new(Some(value), Quality::Ok).unwrap(),
    }
}

/// Reading with a good clock.
fn read_at(shown: UtcInstant) -> ReadAt {
    ReadAt {
        boot: name("boot-1"),
        clock: ClockState::Trusted,
        since_boot: Duration::from_secs(60),
        shown: Some(shown),
    }
}

/// Events measured every minute.
fn minutes(range: std::ops::Range<i64>) -> Vec<Observation> {
    range
        .map(|minute| temperature(at(minute * 60), minute as f64))
        .collect()
}

impl Journal {
    /// Records with a good clock, one second after the last observation.
    fn put(&mut self, observations: &[Observation]) -> Vec<Recorded> {
        self.put_on(observations, false)
    }

    fn put_on(&mut self, observations: &[Observation], is_disk_full: bool) -> Vec<Recorded> {
        let last = observations.last().unwrap().observed_at.unwrap_or(at(0));
        let read_at = read_at(last.shifted(1).unwrap());
        self.record_with(observations, &[], &read_at, None, is_disk_full)
            .unwrap()
    }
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
        let recorded = journal.put(&[temperature(now, 1.0)]);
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
    // The clock is good since then.
    journal.record(&[], &[], &read_at(at(0)), None).unwrap();
    // The window of 15 minutes moves by one minute, as when a sensor is polled.
    for minute in 0..30 {
        let window = minutes(minute..minute + 15);
        let recorded = journal.put(&window);
        let new = recorded
            .iter()
            .filter(|one| matches!(one, Recorded::New(_)));
        assert_eq!(new.count(), if minute == 0 { 15 } else { 1 });
    }
    // The same measurement read later, when the clock is not trusted any more.
    let changed = ReadAt {
        clock: ClockState::Changed,
        ..read_at(at(7200))
    };
    let later = [temperature(at(60), 1.0)];
    let recorded = journal.record(&later, &[], &changed, None).unwrap();
    assert_eq!(recorded, [Recorded::Repeated]);

    let samples = read_all(&mut journal);
    assert_eq!(samples.len(), 44);
    let first = &samples[1];
    assert_eq!(
        (first.received_at, first.qc),
        (at(14 * 60 + 1), Quality::Ok)
    );
}

#[test]
fn another_value_at_the_same_time_is_kept_once() {
    let root = Root::new("collision");
    let mut journal = root.open();
    let both = [temperature(at(0), -15.0), temperature(at(0), -2.44)];
    let new = [Recorded::New(1), Recorded::New(2)];
    assert_eq!(journal.put(&both), new);
    for _ in 0..3 {
        assert_eq!(journal.put(&both), [Recorded::Repeated; 2]);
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
    assert_eq!(journal.put(&others), new);
    assert_eq!(journal.put(&others), [Recorded::Repeated; 4]);
}

#[test]
fn observation_without_a_time_gets_no_number() {
    let root = Root::new("no-time");
    let mut journal = root.open();
    let mut unknown = [temperature(at(0), 1.0)];
    let unreadable = ReadAt {
        clock: ClockState::Unreadable,
        shown: None,
        ..read_at(at(0))
    };
    let recorded = journal.record(&unknown, &[], &unreadable, None).unwrap();
    assert_eq!(recorded, [Recorded::LocalOnly]);
    let recorded = journal.record(&unknown, &[], &unreadable, None).unwrap();
    assert_eq!(recorded, [Recorded::Repeated]);
    // Equal values without a time may be different measurements.
    unknown[0].observed_at = None;
    for _ in 0..2 {
        assert_eq!(journal.put(&unknown), [Recorded::LocalOnly]);
    }
    assert_eq!(journal.put(&minutes(0..1)), [Recorded::New(1)]);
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
    journal.put(&observations);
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
    journal.put(&minutes(0..3));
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
    journal.put(&minutes(0..10));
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
    let daily: Vec<_> = (0..10).map(|day| temperature(at(day * DAY), 1.0)).collect();
    for one in daily.chunks(1) {
        journal.put(one);
    }
    let now = at(9 * DAY + 1);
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
    let late = temperature(at(99 * DAY), 1.0);
    assert_eq!(journal.put(&[late]), [Recorded::New(11)]);
    assert!(journal.losses().unwrap().is_empty());
}

#[test]
fn wrong_times_do_not_stop_the_cleaning() {
    const DAY: i64 = 86_400;
    let root = Root::new("clean-clock");
    let mut journal = root.open();
    // The clock was in the future for a while and in the past later.
    let days = [0, 4000, 1, 2, 40, -4000, 41, 5000];
    let events = days.map(|day| temperature(at(day * DAY), 1.0));
    for one in events.chunks(1) {
        journal.put(one);
    }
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
    journal.put_on(&minutes(0..kept), true);
    assert_eq!(read_all(&mut journal).len() as i64, kept);
    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, 10).unwrap();

    // Confirmed events go first.
    journal.put_on(&minutes(kept..kept + 10), true);
    assert!(journal.losses().unwrap().is_empty());
    for start in [kept + 10, kept + 15] {
        journal.put_on(&minutes(start..start + 5), true);
    }
    // Repeated events need no room.
    journal.put_on(&minutes(kept..kept + 20), true);
    let loss = Loss {
        first: 11,
        last: 20,
        received_from: at((kept - 1) * 60 + 1),
        received_to: at((kept - 1) * 60 + 1),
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
    journal.put_on(&minutes(kept + 20..kept + 30), true);
    let losses = journal.losses().unwrap();
    assert_eq!(losses.len(), 2);
    assert_eq!((losses[1].first, losses[1].last), (26, 30));
}

#[test]
fn free_space_of_the_disk_is_checked() {
    let root = Root::new("space");
    let (mut journal, _) = Journal::open(&root.0, u64::MAX).unwrap();
    let events = minutes(0..ALWAYS_KEPT + 1);
    journal.record(&events, &[], &read_at(at(0)), None).unwrap();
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
        for recorded in journal.put(&minutes(minute * 3..minute * 3 + 3)) {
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
    assert_eq!(journal.put(&next), [Recorded::New(last + 1)]);
}

#[test]
fn return_to_an_earlier_state_changes_the_epoch() {
    for is_confirmation in [false, true] {
        let root = Root::new(&format!("rollback-{is_confirmation}"));
        let mut journal = root.open();
        journal.put(&minutes(0..3));
        let old = journal.epoch().clone();
        journal.confirm(&old, 2).unwrap();
        drop(journal);
        let file = root.0.join(DIRECTORY).join(DATABASE);
        let earlier = fs::read(&file).unwrap();
        let mut journal = root.open();
        journal.put(&minutes(3..10));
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
    journal.put(&minutes(0..2000));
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
        assert_eq!(journal.put(&minutes(0..1)), [Recorded::New(1)]);
    }
}

#[test]
fn journal_with_a_wrong_value_is_put_aside() {
    let root = Root::new("condemned");
    let mut journal = root.open();
    journal.put(&minutes(0..2));
    let old = journal.epoch().clone();
    journal
        .database
        .execute("UPDATE events SET qc = 'okk' WHERE id = 2", [])
        .unwrap();
    let error = journal.page(None, 0).unwrap_err();
    assert!(error.is_damage());
    journal.condemn().unwrap();
    let (journal, aside) = Journal::open(&root.0, 0).unwrap();
    assert!(aside.unwrap().join(DATABASE).exists());
    assert_ne!(*journal.epoch(), old);
    drop(journal);
    let (_, aside) = Journal::open(&root.0, 0).unwrap();
    assert_eq!(aside, None);
}

#[test]
fn last_events_stay_when_the_clock_runs_ahead() {
    let root = Root::new("ahead");
    let mut journal = root.open();
    let count = ALWAYS_KEPT + 5;
    journal.put(&minutes(0..count));
    let epoch = journal.epoch().clone();
    journal.confirm(&epoch, count as u64).unwrap();
    assert_eq!(journal.clean(at(400 * 86_400), 30).unwrap(), 5);
    let repeated = journal.put(&minutes(count - 15..count));
    assert_eq!(repeated, [Recorded::Repeated; 15]);
}

#[test]
fn failed_write_leaves_no_trace() {
    let root = Root::new("failed");
    let mut journal = root.open();
    journal.put(&minutes(0..3));
    let limit = |journal: &Journal, pages: i64| {
        let query = format!("PRAGMA max_page_count = {pages}");
        journal.database.query_row(&query, [], |_| Ok(())).unwrap();
    };
    limit(&journal, 1);
    let period = journal.period();
    let changed = ReadAt {
        clock: ClockState::Changed,
        ..read_at(at(0))
    };
    let refused = journal.record(&minutes(3..3000), &[], &changed, None);
    assert_eq!(journal.period(), period);
    assert!(
        matches!(refused, Err(JournalError::Database(_))),
        "{refused:?}"
    );
    limit(&journal, 1_000_000);
    assert_eq!(read_all(&mut journal).len(), 3);
    assert_eq!(journal.put(&minutes(3..4)), [Recorded::New(4)]);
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

#[test]
fn restart_of_the_machine_differs_from_a_new_journal() {
    const HOUR: i64 = 3600;
    let root = Root::new("periods");
    let mut journal = root.open();
    let epoch = journal.epoch().clone();
    let reading = |boot: &str, clock, since_boot: i64, shown: i64| ReadAt {
        boot: name(boot),
        clock,
        since_boot: Duration::from_secs(since_boot as u64),
        shown: Some(at(shown)),
    };
    use ClockState::{Changed, Trusted};
    let measured = |shown: i64| [temperature(at(shown), shown as f64)];
    let record = |journal: &mut Journal, count: usize, read_at: ReadAt, shown: i64| {
        let recorded = journal
            .record(&measured(shown)[..count], &[], &read_at, None)
            .unwrap();
        assert_eq!(recorded.len(), count);
    };
    record(&mut journal, 1, reading("a", Trusted, 100, 0), 0);
    record(&mut journal, 1, reading("a", Trusted, 160, 60), 60);
    // The sensor is silent, the node is not.
    record(&mut journal, 0, reading("a", Trusted, 220, 120), 120);
    // The clock is moved three hours back and returns.
    record(
        &mut journal,
        1,
        reading("a", Changed, 280, 180 - 3 * HOUR),
        180 - 3 * HOUR,
    );
    record(&mut journal, 1, reading("a", Trusted, 340, 240), 240);
    // The program is started again.
    drop(journal);
    let mut journal = root.open();
    record(&mut journal, 1, reading("a", Trusted, 400, 300), 300);
    // The machine has no power for two days.
    drop(journal);
    let mut journal = root.open();
    record(
        &mut journal,
        1,
        reading("b", Trusted, 30, 48 * HOUR),
        48 * HOUR,
    );

    assert_eq!(*journal.epoch(), epoch);
    let seconds = |time: i64| Duration::from_secs(time as u64);
    let period = |boot: &str, clock, since_boot: (i64, i64), shown: (i64, i64), events| Period {
        boot: name(boot),
        clock,
        since_boot: (seconds(since_boot.0), seconds(since_boot.1)),
        shown: (Some(at(shown.0)), Some(at(shown.1))),
        events: Some(events),
    };
    let back = 180 - 3 * HOUR;
    let expected = [
        period("a", Trusted, (100, 220), (0, 120), (1, 2)),
        period("a", Changed, (280, 280), (back, back), (3, 3)),
        period("a", Trusted, (340, 340), (240, 240), (4, 4)),
        period("a", Trusted, (400, 400), (300, 300), (5, 5)),
        period("b", Trusted, (30, 30), (48 * HOUR, 48 * HOUR), (6, 6)),
    ];
    assert_eq!(journal.periods().unwrap(), expected);

    // Only the event with a wrong time is marked, numbers have no holes.
    let samples = read_all(&mut journal);
    let qc: Vec<_> = samples.iter().map(|sample| sample.qc).collect();
    let mut expected = [Quality::Ok; 6];
    expected[2] = Quality::ClockUnknown;
    assert_eq!(qc, expected);
    assert_eq!(samples[2].value, Some(back as f64));
    assert!(samples.iter().map(|sample| sample.id).eq(1..=6));

    // The same page before and after the confirmation.
    let page = journal.page(Some(&epoch), 0).unwrap();
    journal.confirm(&epoch, 6).unwrap();
    assert_eq!(journal.page(Some(&epoch), 0).unwrap(), page);

    // A lost journal has another epoch on the same boot.
    drop(journal);
    fs::remove_dir_all(root.0.join(DIRECTORY)).unwrap();
    let mut journal = root.open();
    record(
        &mut journal,
        1,
        reading("b", Trusted, 90, 49 * HOUR),
        49 * HOUR,
    );
    assert_ne!(*journal.epoch(), epoch);
    assert_eq!(journal.periods().unwrap()[0].boot, name("b"));
}

#[test]
fn wrong_clock_does_not_hide_other_faults() {
    let root = Root::new("qc-order");
    let mut journal = root.open();
    let changed = ReadAt {
        clock: ClockState::Changed,
        ..read_at(at(0))
    };
    let faults = [
        (Some(1.0), Quality::Ok, Quality::ClockUnknown),
        (Some(2.0), Quality::Suspect, Quality::ClockUnknown),
        (Some(99.0), Quality::Invalid, Quality::Invalid),
        (None, Quality::Missing, Quality::Missing),
    ];
    let observations = faults.map(|(value, qc, _)| Observation {
        measured: Measured::new(value, qc).unwrap(),
        ..temperature(at(0), 0.0)
    });
    journal.record(&observations, &[], &changed, None).unwrap();
    let written: Vec<_> = read_all(&mut journal).iter().map(|one| one.qc).collect();
    assert_eq!(written, faults.map(|(.., expected)| expected));
}

#[test]
fn journal_without_periods_is_continued() {
    let root = Root::new("upgrade");
    fs::create_dir(root.0.join(DIRECTORY)).unwrap();
    let old = Connection::open(root.0.join(DIRECTORY).join(DATABASE)).unwrap();
    old.execute_batch(SCHEMA).unwrap();
    old.execute_batch(
        "INSERT INTO journal VALUES (1, 'old', 1, 1);
         INSERT INTO events VALUES (1, 'hut', 'bsbmp_temp_celsius', 'degC',
             '2026-12-30T10:00:00Z', '2026-12-30T10:00:01Z', 1798624801, 0.0, 'ok');
         PRAGMA user_version = 1;",
    )
    .unwrap();
    drop(old);
    let mut journal = root.open();
    assert_eq!(*journal.epoch(), name("old"));
    assert_eq!(
        journal.put(&minutes(0..2)),
        [Recorded::Repeated, Recorded::New(2)]
    );
    assert_eq!(journal.periods().unwrap()[0].events, Some((2, 2)));
    let (source, key) = (name("hut"), name("bsbmp_temp_celsius"));
    assert!(journal.findings(&source, &key).unwrap().is_empty());
}

#[test]
fn measurement_is_judged_by_the_clock_of_its_own_time() {
    use ClockState::{Changed, Trusted, Unreadable};
    let root = Root::new("trust");
    let mut journal = root.open();
    let mut read = |boot: &str, clock, since_boot: i64, shown: Option<i64>, measured: &[i64]| {
        let read_at = ReadAt {
            boot: name(boot),
            clock,
            since_boot: Duration::from_secs(since_boot as u64),
            shown: shown.map(at),
        };
        let observations: Vec<_> = measured
            .iter()
            .map(|&time| temperature(at(time), since_boot as f64))
            .collect();
        journal.record(&observations, &[], &read_at, None).unwrap();
        let mut samples = read_all(&mut journal);
        let new = samples.split_off(samples.len() - measured.len());
        let is_good = |sample: &Sample| match sample.qc {
            Quality::Ok => true,
            Quality::ClockUnknown => false,
            other => panic!("{other}"),
        };
        new.iter().map(is_good).collect::<Vec<_>>()
    };
    // Nobody has seen the clock before the first reading.
    assert_eq!(read("a", Trusted, 1000, Some(0), &[-1, 0]), [false, true]);
    // The clock goes two hours forward soon after a reading and comes back.
    assert_eq!(read("a", Trusted, 1600, Some(600), &[1, 600]), [true; 2]);
    let ahead = 7200;
    let shown = Some(1200 + ahead);
    assert_eq!(
        read("a", Changed, 2200, shown, &[590, 700 + ahead]),
        [false; 2]
    );
    // Both kinds of time are read late.
    let measured = [500, 700, 1100 + ahead, 1500 + ahead, 1800];
    let expected = [true, false, false, false, true];
    assert_eq!(read("a", Trusted, 2800, Some(1800), &measured), expected);
    // Even when the real time comes there, it is not known which clock it was.
    let measured = [1100 + ahead, 1900 + ahead];
    let shown = Some(3000 + ahead);
    assert_eq!(
        read("a", Trusted, 4000 + ahead, shown, &measured),
        [false, true]
    );

    // An unreadable clock says nothing about the time in between.
    let start = 4000 + ahead;
    assert!(read("a", Unreadable, start + 600, None, &[]).is_empty());
    let shown = Some(4200 + ahead);
    let measured = [3500 + ahead, 4200 + ahead];
    assert_eq!(
        read("a", Trusted, start + 1200, shown, &measured),
        [false, true]
    );

    // Another start of the machine: the time without power is not covered.
    let day = 86_400;
    let measured = [4100 + ahead, day, day + 60];
    let expected = [true, false, true];
    // The first one is from before the last reading of the earlier boot.
    let shown = Some(day + 60);
    let result = read(
        "b",
        Trusted,
        60,
        shown,
        &[4200 + ahead, measured[1], measured[2]],
    );
    assert_eq!(result, expected);
}

#[test]
fn clock_is_followed_through_a_restart_of_the_program() {
    // The second pause differs from the change of the wall clock by a minute.
    for (shown, is_covered) in [(660, true), (720, false)] {
        let root = Root::new(&format!("trust-restart-{shown}"));
        let mut journal = root.open();
        let first = ReadAt {
            since_boot: Duration::from_secs(100),
            ..read_at(at(0))
        };
        journal.record(&[], &[], &first, None).unwrap();
        drop(journal);
        let mut journal = root.open();
        let second = ReadAt {
            since_boot: Duration::from_secs(760),
            ..read_at(at(shown))
        };
        journal.record(&minutes(5..6), &[], &second, None).unwrap();
        let qc = read_all(&mut journal)[0].qc;
        assert_eq!(qc == Quality::Ok, is_covered, "{shown}: {qc}");
    }
}

#[test]
fn event_belongs_to_the_period_of_its_reading() {
    let root = Root::new("attribution");
    let mut journal = root.open();
    let second = ReadAt {
        clock: ClockState::Unreadable,
        since_boot: Duration::from_millis(61_500),
        shown: None,
        ..read_at(at(0))
    };
    journal
        .record(&minutes(0..1), &[], &read_at(at(0)), None)
        .unwrap();
    journal.record(&minutes(1..2), &[], &second, None).unwrap();
    for (table, expected) in [("events", (1, 60_000)), ("local_only", (2, 61_500))] {
        let query = format!("SELECT period, since_boot_ms FROM {table}");
        let found: (i64, i64) = journal
            .database
            .query_row(&query, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!(found, expected, "{table}");
    }
}

#[test]
fn number_of_periods_is_limited() {
    let root = Root::new("many-periods");
    let mut journal = root.open();
    journal.record(&[], &[], &read_at(at(0)), None).unwrap();
    journal
        .database
        .execute("UPDATE periods SET id = ?1", [PERIODS_KEPT])
        .unwrap();
    journal
        .database
        .execute(
            "INSERT INTO periods SELECT 1, boot, clock, 0, 0, NULL, NULL, NULL, NULL FROM periods",
            [],
        )
        .unwrap();
    drop(journal);
    let mut journal = root.open();
    journal.record(&[], &[], &read_at(at(0)), None).unwrap();
    let ids: i64 = journal
        .database
        .query_row("SELECT min(id) FROM periods", [], |row| row.get(0))
        .unwrap();
    assert_eq!((journal.periods().unwrap().len(), ids), (2, PERIODS_KEPT));
}

#[test]
fn skipped_time_is_asked_from_the_latest_hole() {
    const HISTORY: u32 = 10_000;
    let root = Root::new("windows");
    let mut journal = root.open();
    let window = |from: i64, to: i64| Window {
        from: at(from).second(),
        to: at(to).second(),
    };
    let mut ask = |asked: Asked| {
        journal
            .record(&[], &[], &read_at(at(0)), Some(asked))
            .unwrap();
        journal.skipped(900).unwrap()
    };
    let now = |time: i64| Asked::Present {
        window: window(time - 900, time),
        history_s: HISTORY,
    };
    let past = |from, to| Asked::Past(window(from, to));
    assert_eq!(ask(now(900)), None);
    assert_eq!(ask(now(1000)), None);
    // A hole begins a minute earlier, the last samples may have been late.
    assert_eq!(ask(now(3700)), Some(window(940, 1840)));
    assert_eq!(ask(now(7300)), Some(window(3640, 4540)));
    // Answers about the past.
    assert_eq!(ask(past(3640, 4540)), Some(window(4540, 5440)));
    assert_eq!(ask(past(4540, 5440)), Some(window(5440, 6340)));
    assert_eq!(ask(past(5440, 6340)), Some(window(6340, 6400)));
    assert_eq!(ask(past(6340, 6400)), Some(window(940, 1840)));
    assert_eq!(ask(past(940, 1840)), Some(window(1840, 2740)));
    // Too old times are given up.
    assert_eq!(ask(now(12_800)), Some(window(7240, 8140)));
    assert_eq!(ask(past(7240, 11_900)), None);
    assert_eq!(ask(now(40_000)), Some(window(30_000, 30_900)));
    // One answer may cover several holes.
    assert_eq!(ask(now(42_000)), Some(window(39_940, 40_840)));
    assert_eq!(ask(past(30_000, 40_000)), Some(window(40_000, 40_900)));
    assert_eq!(ask(past(40_000, 41_100)), None);
}

#[test]
fn clock_that_was_ahead_hides_no_hole() {
    const HISTORY: u32 = 10_000;
    let root = Root::new("windows-ahead");
    let mut journal = root.open();
    let mut ask = |time: i64| {
        let window = Window {
            from: at(time - 900).second(),
            to: at(time).second(),
        };
        let asked = Asked::Present {
            window,
            history_s: HISTORY,
        };
        journal
            .record(&[], &[], &read_at(at(time)), Some(asked))
            .unwrap();
        let hole = journal.skipped(u32::MAX).unwrap()?;
        let since = |time: UtcSecond| time.unix() - at(0).second().unix();
        Some((since(hole.from), since(hole.to)))
    };
    assert_eq!(ask(900), None);
    ask(1_000_000);
    assert_eq!(ask(20_000), Some((10_000, 19_100)));
    // A small correction is not a wrong clock.
    let root = Root::new("windows-corrected");
    let mut journal = root.open();
    for time in [2000, 1900] {
        let window = Window {
            from: at(time - 900).second(),
            to: at(time).second(),
        };
        let asked = Asked::Present {
            window,
            history_s: HISTORY,
        };
        journal
            .record(&[], &[], &read_at(at(time)), Some(asked))
            .unwrap();
        assert_eq!(journal.skipped(900).unwrap(), None);
    }
}

#[test]
fn reason_found_later_does_not_change_the_event() {
    use Suspicion::{Collision, Jump};
    let root = Root::new("findings");
    let mut journal = root.open();
    let first = minutes(0..1);
    journal.record(&first, &[], &read_at(at(0)), None).unwrap();
    let (epoch, page) = (journal.epoch().clone(), journal.page(None, 0).unwrap());

    let finding = |observed_at, reason| Finding {
        source: name("hut"),
        key: name("bsbmp_temp_celsius"),
        observed_at,
        reason,
    };
    let time = first[0].observed_at.unwrap();
    for (seconds, reasons) in [(60, &[Collision][..]), (120, &[Collision, Jump])] {
        let findings: Vec<_> = reasons.iter().map(|one| finding(time, *one)).collect();
        let recorded = journal.record(&first, &findings, &read_at(at(seconds)), None);
        assert_eq!(recorded.unwrap(), [Recorded::Repeated]);
    }
    drop(journal);

    let mut journal = root.open();
    // The page has the same number, value and quality, the reasons are only here.
    assert_eq!(*journal.epoch(), epoch);
    assert_eq!(journal.page(None, 0).unwrap(), page);
    let (source, key) = (name("hut"), name("bsbmp_temp_celsius"));
    let expected = [
        (finding(time, Collision), Some(at(60))),
        (finding(time, Jump), Some(at(120))),
    ];
    assert_eq!(journal.findings(&source, &key).unwrap(), expected);
    journal.clean(at(0), 1).unwrap();
    assert_eq!(journal.findings(&source, &key).unwrap(), expected);
    // The reasons live as long as the event.
    journal.clean(at(2 * SECONDS_PER_DAY), 1).unwrap();
    assert_eq!(journal.findings(&source, &key).unwrap(), expected);
    let last = journal.page(None, 0).unwrap().next_after;
    journal.confirm(&epoch, last).unwrap();
    journal.clean_with(at(2 * SECONDS_PER_DAY), 1, 0).unwrap();
    assert!(journal.findings(&source, &key).unwrap().is_empty());
}

#[test]
fn known_reason_applies_to_a_later_event() {
    let root = Root::new("known-reason");
    let mut journal = root.open();
    let observations = minutes(0..2);
    let finding = Finding {
        source: name("hut"),
        key: name("bsbmp_temp_celsius"),
        observed_at: observations[1].observed_at.unwrap(),
        reason: Suspicion::Jump,
    };
    let findings = [finding.clone()];
    // A clock that is not trusted cannot tell when the reason was found.
    let mut behind = read_at(at(60));
    behind.clock = ClockState::Behind;
    journal.record(&[], &findings, &behind, None).unwrap();
    let (source, key) = (&finding.source, &finding.key);
    let kept = [(finding.clone(), None)];
    assert_eq!(journal.findings(source, key).unwrap(), kept);

    let root = Root::new("known-reason-good");
    let mut journal = root.open();
    journal
        .record(&[], &findings, &read_at(at(0)), None)
        .unwrap();
    journal.put(&observations);
    let qualities = journal.page(None, 0).unwrap().samples;
    let qualities: Vec<_> = qualities.iter().map(|one| one.qc).collect();
    assert_eq!(qualities, [Quality::Ok, Quality::Suspect]);
}

#[test]
fn trust_is_told_without_recording_the_reading() {
    let root = Root::new("trust-before");
    let mut journal = root.open();
    journal.record(&[], &[], &read_at(at(0)), None).unwrap();
    let periods = journal.periods().unwrap();
    let trust = journal.trust(&read_at(at(60))).unwrap();
    assert!(trust.covers(at(0)) && trust.covers(at(60)));
    assert!(!trust.covers(at(61)) && !trust.covers(at(-1)));
    assert_eq!(journal.periods().unwrap(), periods);
}

#[test]
fn journals_of_all_versions_are_continued() {
    let schemas = [SCHEMA, SCHEMA_PERIODS, SCHEMA_WINDOWS, SCHEMA_FINDINGS];
    assert_eq!(schemas.len() as i64, DATABASE_VERSION);
    for version in 1..=schemas.len() {
        let root = Root::new(&format!("upgrade-{version}"));
        fs::create_dir(root.0.join(DIRECTORY)).unwrap();
        let old = Connection::open(root.0.join(DIRECTORY).join(DATABASE)).unwrap();
        for schema in &schemas[..version] {
            old.execute_batch(schema).unwrap();
        }
        old.execute("INSERT INTO journal VALUES (1, 'old', 0, 0)", [])
            .unwrap();
        old.pragma_update(None, "user_version", version as i64)
            .unwrap();
        drop(old);
        let mut journal = root.open();
        assert_eq!(*journal.epoch(), name("old"), "{version}");
        assert_eq!(journal.put(&minutes(0..1)), [Recorded::New(1)]);
        assert_eq!(journal.skipped(900).unwrap(), None);
        let (source, key) = (name("hut"), name("bsbmp_temp_celsius"));
        assert!(journal.findings(&source, &key).unwrap().is_empty());
    }
}
