// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::path::Path;

use ala::clock::{ClockError, ClockGuard, ManualClock};
use ala::config::load_valley;
use ala::domain::{
    Exclusion, Mode, Origin, Record, Sha256Digest, Snapshot, SnapshotContext, UtcHour, UtcSecond,
};
use ala::store::{Admission, Ledger, LedgerError, SnapshotStore, StoreError};
use common::fresh_dir;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
const PROJECT: &[u8] = b"project";

fn at(text: &str) -> UtcSecond {
    text.parse().unwrap()
}

fn hour(text: &str) -> UtcHour {
    text.parse().unwrap()
}

fn context() -> SnapshotContext {
    SnapshotContext {
        mode: Mode::Synthetic,
        algorithm: "baseline-1".to_owned(),
        terrain: "hma8_mos_v1".to_owned(),
        ice: "rgi7".to_owned(),
        calibration: None,
        project_sha256: Sha256Digest::of(PROJECT),
        node_sha256: Sha256Digest::of(b"node"),
        lab_sha256: None,
    }
}

fn record(key: &str, observed_at: Option<&str>, content: &str) -> Record {
    Record::describe(
        Origin::Demo,
        "hut".parse().unwrap(),
        key.parse().unwrap(),
        observed_at.map(at),
        content.as_bytes(),
    )
}

/// Key and revision of every used record.
fn used(snapshot: &Snapshot) -> Vec<(String, u32)> {
    snapshot
        .inputs
        .iter()
        .map(|input| (input.key.to_string(), input.revision))
        .collect()
}

#[derive(Clone, Copy, PartialEq)]
enum Disturbance {
    None,
    EveryEventTwice,
    ClockStep(i64),
}

/// Minute from the start, key, end of measurement, content.
const EVENTS: &[(u32, &str, Option<&str>, &str)] = &[
    (0, "gfs/12", None, "run 12"),
    (5, "t/21:50", Some("2026-12-30T21:50:00Z"), "-7.1"),
    (10, "t/22:00", Some("2026-12-30T22:00:00Z"), "-7.2"),
    (
        40,
        "t/21:50",
        Some("2026-12-30T21:50:00Z"),
        "-7.3 corrected",
    ),
    (70, "future", Some("2026-12-31T00:30:00Z"), "0"),
    (125, "gfs/18", None, "run 18"),
    (130, "gfs/12", None, "run 12 fixed"),
    (200, "gfs/12", None, "run 12"),
];

/// Runs six hours across the new day and returns every cutoff with its file.
fn run_scenario(name: &str, disturbance: Disturbance) -> Vec<(String, Vec<u8>)> {
    let root = fresh_dir(name);
    let store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    store.put_object(PROJECT).unwrap();
    let clock = ManualClock::new(at("2026-12-30T21:50:30Z"));
    let mut guard = ClockGuard::new(120);
    let mut ledger = Ledger::new(Mode::Synthetic);
    let mut cutoffs = Vec::new();

    for minute in 0..360 {
        let now = guard.now(&clock).unwrap();
        if let Some(cutoff) = ledger.advance(now) {
            store
                .save(&ledger.snapshot(cutoff, context()).unwrap())
                .unwrap();
            cutoffs.push(cutoff);
        }
        for (_, key, observed_at, content) in EVENTS.iter().filter(|event| event.0 == minute) {
            store.put_object(content.as_bytes()).unwrap();
            let offered = record(key, *observed_at, content);
            let first = ledger.admit(offered.clone(), now).unwrap();
            assert!(matches!(first, Admission::New(_)));
            if disturbance == Disturbance::EveryEventTwice {
                let again = ledger.admit(offered, now).unwrap();
                assert!(matches!(again, Admission::Repeated(_)));
            }
        }
        if disturbance == Disturbance::EveryEventTwice {
            // The source is read again as a whole every minute.
            assert_eq!(ledger.advance(now), None);
            repeat_latest(&mut ledger, minute, now);
        }
        if let Disturbance::ClockStep(step) = disturbance
            && [15, 69, 128].contains(&minute)
        {
            clock.step(step).unwrap();
            assert!(matches!(guard.now(&clock), Err(ClockError::Jumped(_))));
            clock.advance(20).unwrap();
            assert!(matches!(guard.now(&clock), Err(ClockError::Jumped(_))));
            clock.step(-step).unwrap();
            clock.advance(40).unwrap();
        } else {
            clock.advance(60).unwrap();
        }
    }
    assert_eq!(store.last_cutoff().unwrap(), cutoffs.last().copied());

    let mut files: Vec<_> = fs::read_dir(root.join("snapshots"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), cutoffs.len());
    cutoffs
        .iter()
        .zip(files)
        .map(|(cutoff, file)| (cutoff.to_string(), fs::read(file).unwrap()))
        .collect()
}

fn repeat_latest(ledger: &mut Ledger, minute: u32, now: UtcSecond) {
    for (index, event) in EVENTS.iter().enumerate() {
        let is_latest = event.0 <= minute
            && !EVENTS[index + 1..]
                .iter()
                .any(|later| later.1 == event.1 && later.0 <= minute);
        if is_latest {
            let outcome = ledger
                .admit(record(event.1, event.2, event.3), now)
                .unwrap();
            assert!(matches!(outcome, Admission::Repeated(_)));
        }
    }
}

#[test]
fn repeats_and_clock_changes_give_the_same_cutoffs_and_snapshots() {
    let expected = run_scenario("scenario-plain", Disturbance::None);
    let cutoffs: Vec<_> = expected.iter().map(|(cutoff, _)| cutoff.as_str()).collect();
    assert_eq!(
        cutoffs,
        [
            "2026-12-30T21:00:00Z",
            "2026-12-30T22:00:00Z",
            "2026-12-30T23:00:00Z",
            "2026-12-31T00:00:00Z",
            "2026-12-31T01:00:00Z",
            "2026-12-31T02:00:00Z",
            "2026-12-31T03:00:00Z",
        ]
    );
    for (name, disturbance) in [
        ("scenario-twice", Disturbance::EveryEventTwice),
        ("scenario-back", Disturbance::ClockStep(-3 * 3600)),
        ("scenario-forward", Disturbance::ClockStep(3 * 3600)),
    ] {
        assert!(run_scenario(name, disturbance) == expected, "{name}");
    }
}

#[test]
fn snapshot_selects_what_was_available() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let admissions = [
        ("run", None, "a", "2026-12-30T08:00:00Z"),
        ("run", None, "b", "2026-12-30T09:00:00Z"),
        (
            "t",
            Some("2026-12-30T10:00:00Z"),
            "x",
            "2026-12-30T09:59:00Z",
        ),
        (
            "future",
            Some("2026-12-30T10:00:01Z"),
            "y",
            "2026-12-30T09:59:00Z",
        ),
        // Exactly at the cutoff, while it is still open.
        ("edge", None, "z", "2026-12-30T10:00:00Z"),
    ];
    for (key, observed_at, content, now) in admissions {
        ledger
            .admit(record(key, observed_at, content), at(now))
            .unwrap();
    }
    let cutoff = hour("2026-12-30T10:00:00Z");
    assert_eq!(
        ledger.snapshot(cutoff, context()),
        Err(LedgerError::CutoffOpen(cutoff))
    );
    assert_eq!(ledger.advance(at("2026-12-30T10:00:00Z")), Some(cutoff));
    let snapshot = ledger.snapshot(cutoff, context()).unwrap();
    assert_eq!(
        used(&snapshot),
        [
            ("edge".to_owned(), 1),
            ("run".to_owned(), 2),
            ("t".to_owned(), 1)
        ]
    );
    let excluded: Vec<_> = snapshot
        .excluded
        .iter()
        .map(|record| (record.key.to_string(), record.revision, record.reason))
        .collect();
    assert_eq!(
        excluded,
        [
            ("future".to_owned(), 1, Exclusion::ObservedAfterCutoff),
            ("run".to_owned(), 1, Exclusion::Superseded),
        ]
    );
}

#[test]
fn late_arrivals_do_not_change_a_closed_snapshot() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let cutoff = hour("2026-12-30T10:00:00Z");
    let first = record("t", Some("2026-12-30T09:50:00Z"), "-7");
    ledger.admit(first, at("2026-12-30T09:55:00Z")).unwrap();
    ledger.advance(cutoff.start()).unwrap();
    let before = ledger.snapshot(cutoff, context()).unwrap();

    // In the same second, and with the clock moved back within its tolerance.
    for (key, content, now) in [
        ("t", "-8", "2026-12-30T10:00:00Z"),
        ("same-second", "1", "2026-12-30T10:00:00Z"),
        ("moved-back", "2", "2026-12-30T09:58:30Z"),
        ("later", "3", "2026-12-30T10:30:00Z"),
    ] {
        let late = record(key, Some("2026-12-30T09:50:00Z"), content);
        ledger.admit(late, at(now)).unwrap();
    }
    assert_eq!(ledger.advance(at("2026-12-30T09:58:30Z")), None);
    assert_eq!(ledger.snapshot(cutoff, context()).unwrap(), before);

    let next = ledger.advance(at("2026-12-30T11:00:00Z")).unwrap();
    let after = ledger.snapshot(next, context()).unwrap();
    assert_eq!(after.inputs.len(), 4);
    assert_eq!(ledger.snapshot(cutoff, context()).unwrap(), before);
}

#[test]
fn ready_time_never_decreases() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    for (key, now) in [("a", "2026-12-30T10:20:00Z"), ("b", "2026-12-30T10:19:00Z")] {
        ledger.admit(record(key, None, "x"), at(now)).unwrap();
    }
    let next = ledger.advance(at("2026-12-30T11:00:00Z")).unwrap();
    let snapshot = ledger.snapshot(next, context()).unwrap();
    assert_eq!(snapshot.inputs[1].ready_at, at("2026-12-30T10:20:00Z"));
}

#[test]
fn returning_content_is_a_new_revision() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let now = at("2026-12-30T10:20:00Z");
    for (content, outcome) in [
        ("a", Admission::New(1)),
        ("a", Admission::Repeated(1)),
        ("b", Admission::New(2)),
        ("a", Admission::New(3)),
    ] {
        assert_eq!(ledger.admit(record("k", None, content), now), Ok(outcome));
    }
    // The same bytes with another measurement time are other data.
    let moved = record("k", Some("2026-12-30T10:00:00Z"), "a");
    assert_eq!(ledger.admit(moved, now), Ok(Admission::New(4)));
}

#[test]
fn missed_hours_are_skipped_and_a_restart_does_not_repeat_one() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let cutoff = ledger.advance(at("2026-12-30T10:05:00Z")).unwrap();
    let store = SnapshotStore::open(&fresh_dir("restart"), Mode::Synthetic).unwrap();
    assert_eq!(store.last_cutoff().unwrap(), None);
    store.put_object(PROJECT).unwrap();
    store
        .save(&ledger.snapshot(cutoff, context()).unwrap())
        .unwrap();

    let mut restarted = Ledger::new(Mode::Synthetic);
    restarted.restore_cutoff(store.last_cutoff().unwrap().unwrap());
    assert_eq!(restarted.advance(at("2026-12-30T10:40:00Z")), None);
    assert_eq!(
        restarted.advance(at("2026-12-30T15:10:00Z")),
        Some(hour("2026-12-30T15:00:00Z"))
    );
    // An older value does not reopen anything.
    restarted.restore_cutoff(cutoff);
    assert_eq!(restarted.advance(at("2026-12-30T15:20:00Z")), None);
}

/// Store with one snapshot of one record.
fn stored(name: &str) -> (std::path::PathBuf, SnapshotStore, Snapshot) {
    let root = fresh_dir(name);
    let store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    store.put_object(PROJECT).unwrap();
    store.put_object(b"data").unwrap();
    let mut ledger = Ledger::new(Mode::Synthetic);
    ledger
        .admit(record("k", None, "data"), at("2026-12-30T09:00:00Z"))
        .unwrap();
    let cutoff = ledger.advance(at("2026-12-30T10:00:00Z")).unwrap();
    let snapshot = ledger.snapshot(cutoff, context()).unwrap();
    store.save(&snapshot).unwrap();
    (root, store, snapshot)
}

#[test]
fn saved_snapshot_is_immutable() {
    let (root, store, snapshot) = stored("immutable");
    assert_eq!(store.load(snapshot.cutoff).unwrap(), snapshot);
    store.save(&snapshot).unwrap();

    let mut other = snapshot.clone();
    other.context.algorithm = "baseline-2".to_owned();
    let conflict = store.save(&other);
    assert!(matches!(conflict, Err(StoreError::Conflict(_))));
    let reopened = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    assert_eq!(reopened.load(snapshot.cutoff).unwrap(), snapshot);
}

#[test]
fn damage_is_detected_and_repaired_by_the_same_bytes() {
    let (root, store, snapshot) = stored("damaged");
    let object = root
        .join("objects")
        .join(Sha256Digest::of(b"data").to_string());

    fs::write(&object, b"dat4").unwrap();
    let damaged = store.load(snapshot.cutoff);
    assert!(matches!(damaged, Err(StoreError::DamagedObject(_))));
    store.put_object(b"data").unwrap();
    assert!(store.load(snapshot.cutoff).is_ok());

    fs::remove_file(&object).unwrap();
    let missing = store.load(snapshot.cutoff);
    assert!(matches!(missing, Err(StoreError::MissingObject(_))));

    let file = root.join("snapshots/20261230T10Z.json");
    let text = fs::read_to_string(&file).unwrap();
    for bad in [
        text[..text.len() / 2].to_owned(),
        text.replace("\"schema\": 2", "\"schema\": 3"),
        text.replace("2026-12-30T10:00:00Z", "2026-12-30T11:00:00Z"),
        text.replace("\"schema\": 2", "\"schema\": 2, \"extra\": 1"),
    ] {
        assert_ne!(bad, text);
        fs::write(&file, bad).unwrap();
        let result = store.load(snapshot.cutoff);
        assert!(matches!(result, Err(StoreError::BadSnapshot(..))));
    }
}

#[test]
fn interrupted_write_leaves_no_snapshot() {
    let root = fresh_dir("interrupted");
    let store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    let mut ledger = Ledger::new(Mode::Synthetic);
    ledger
        .admit(record("k", None, "data"), at("2026-12-30T09:00:00Z"))
        .unwrap();
    let cutoff = ledger.advance(at("2026-12-30T10:00:00Z")).unwrap();
    let snapshot = ledger.snapshot(cutoff, context()).unwrap();

    // Stopped before all objects were written.
    store.put_object(PROJECT).unwrap();
    let missing = store.save(&snapshot);
    assert!(matches!(missing, Err(StoreError::MissingObject(_))));
    // Stopped before the rename, both for an object and for the snapshot.
    let digest = Sha256Digest::of(b"data");
    fs::write(root.join(format!("objects/.tmp-{digest}")), b"da").unwrap();
    fs::write(root.join("snapshots/.tmp-20261230T10Z.json"), b"{").unwrap();
    assert_eq!(store.last_cutoff().unwrap(), None);

    store.put_object(b"data").unwrap();
    store.save(&snapshot).unwrap();
    assert_eq!(store.last_cutoff().unwrap(), Some(cutoff));
    assert_eq!(store.load(cutoff).unwrap(), snapshot);
}

#[test]
fn context_comes_from_the_checked_configuration() {
    let config = Path::new(CONFIG);
    let project = config.join("project.yaml");
    let loaded = load_valley(&project, &config.join("valley.yaml")).unwrap();
    let context = loaded.snapshot_context();
    let text = fs::read_to_string(&project).unwrap();
    assert!(text.contains(&format!("algorithm: {}\n", context.algorithm)));
    assert!(text.contains(&format!("terrain: {}\n", context.terrain)));
    assert!(text.contains(&format!("ice: {}\n", context.ice)));
    assert_eq!(loaded.project_bytes, text.as_bytes());
    assert_eq!(context.project_sha256, Sha256Digest::of(text.as_bytes()));
}

#[test]
fn demo_and_live_data_never_mix() {
    let now = at("2026-12-30T09:00:00Z");
    let demo = record("k", None, "data");
    let live = Record {
        origin: Origin::Live,
        ..demo.clone()
    };
    for (mode, good, bad) in [
        (Mode::Operational, &live, &demo),
        (Mode::Shadow, &live, &demo),
        (Mode::Synthetic, &demo, &live),
    ] {
        let mut ledger = Ledger::new(mode);
        assert_eq!(
            ledger.admit(bad.clone(), now),
            Err(LedgerError::WrongOrigin(mode, bad.origin))
        );
        let cutoff = ledger.advance(at("2026-12-30T10:00:00Z")).unwrap();
        let own = SnapshotContext { mode, ..context() };
        assert!(ledger.snapshot(cutoff, own).unwrap().inputs.is_empty());
        assert_eq!(ledger.admit(good.clone(), now), Ok(Admission::New(1)));
        for other in [Mode::Operational, Mode::Shadow, Mode::Synthetic] {
            let foreign = SnapshotContext {
                mode: other,
                ..context()
            };
            assert_eq!(ledger.snapshot(cutoff, foreign).is_ok(), other == mode);
        }
    }
}

#[test]
fn snapshot_of_another_mode_is_refused() {
    let (root, _, snapshot) = stored("other-mode");
    for mode in [Mode::Operational, Mode::Shadow] {
        let store = SnapshotStore::open(&root, mode).unwrap();
        let loaded = store.load(snapshot.cutoff);
        assert!(matches!(loaded, Err(StoreError::WrongMode(..))));
        let saved = store.save(&snapshot);
        assert!(matches!(saved, Err(StoreError::WrongMode(..))));
    }
}
