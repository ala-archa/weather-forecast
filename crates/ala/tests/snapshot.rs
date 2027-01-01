// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use std::fs;
use std::path::Path;

use ala::clock::{ClockError, ClockGuard, ManualClock};
use ala::config::load_valley;
use ala::domain::{
    Exclusion, Mode, Origin, Quality, Record, Sha256Digest, Snapshot, SnapshotContext, UtcHour,
    UtcInstant,
};
use ala::store::{Admission, Arrival, Ledger, LedgerError, SnapshotStore, StoreError};
use common::fresh_dir;

const CONFIG: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../config");
const PROJECT: &[u8] = b"project";

fn at(text: &str) -> UtcInstant {
    text.parse().unwrap()
}

/// Received and stored at the same moment.
fn arrival(now: UtcInstant) -> Arrival {
    Arrival {
        received_at: now,
        stored_at: now,
    }
}

fn hour(text: &str) -> UtcHour {
    text.parse().unwrap()
}

fn context() -> SnapshotContext {
    SnapshotContext {
        mode: Mode::Synthetic,
        algorithm: "baseline-1".to_owned(),
        terrain: "cop30-rgi7".to_owned(),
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
    /// The disk is full until the last minute.
    LateSnapshots,
}

/// Minute from the start, key, end of measurement, content. Every event of the
/// numbered key has its minute as the version.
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

fn event_record(&(minute, key, observed_at, content): &(u32, &str, Option<&str>, &str)) -> Record {
    Record {
        version: (key == "gfs/12").then_some(u64::from(minute)),
        ..record(key, observed_at, content)
    }
}

/// Runs six hours across the new day and returns every cutoff with its file.
fn run_scenario(name: &str, disturbance: Disturbance) -> Vec<(String, Vec<u8>)> {
    let root = fresh_dir(name);
    let store = SnapshotStore::open(&root, Mode::Synthetic).unwrap();
    store.put_object(PROJECT).unwrap();
    let clock = ManualClock::new(at("2026-12-30T21:50:30Z").second());
    let mut guard = ClockGuard::new(120);
    let mut ledger = Ledger::new(Mode::Synthetic);
    let mut cutoffs = Vec::new();
    let mut unsaved = Vec::new();

    for minute in 0..360 {
        let now = guard.now(&clock).unwrap();
        if let Some(cutoff) = ledger.advance(now) {
            cutoffs.push(cutoff);
            unsaved.push(cutoff);
        }
        if disturbance != Disturbance::LateSnapshots || minute == 359 {
            for cutoff in unsaved.drain(..) {
                store
                    .save(&ledger.snapshot(cutoff, context()).unwrap())
                    .unwrap();
            }
        }
        for event in EVENTS.iter().filter(|event| event.0 == minute) {
            store.put_object(event.3.as_bytes()).unwrap();
            let offered = event_record(event);
            let first = ledger.admit(offered.clone(), arrival(now)).unwrap();
            assert!(matches!(first, Admission::New(_)));
            if disturbance == Disturbance::EveryEventTwice {
                let again = ledger.admit(offered, arrival(now)).unwrap();
                assert!(matches!(again, Admission::Repeated(_)));
            }
        }
        if disturbance == Disturbance::EveryEventTwice {
            // The source is read again as a whole every minute.
            assert_eq!(ledger.advance(now), None);
            repeat_all(&mut ledger, minute, now);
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

/// Offers again everything received so far, old revisions as well.
fn repeat_all(ledger: &mut Ledger, minute: u32, now: UtcInstant) {
    for event in EVENTS.iter().filter(|event| event.0 <= minute) {
        let outcome = ledger.admit(event_record(event), arrival(now)).unwrap();
        assert!(matches!(outcome, Admission::Repeated(_)));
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
        ("scenario-late", Disturbance::LateSnapshots),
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
            .admit(record(key, observed_at, content), arrival(at(now)))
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
    ledger
        .admit(first, arrival(at("2026-12-30T09:55:00Z")))
        .unwrap();
    ledger.advance(cutoff.start().into()).unwrap();
    let before = ledger.snapshot(cutoff, context()).unwrap();

    // In the same second, and with the clock moved back within its tolerance.
    for (key, content, now) in [
        ("t", "-8", "2026-12-30T10:00:00Z"),
        ("same-second", "1", "2026-12-30T10:00:00Z"),
        ("moved-back", "2", "2026-12-30T09:58:30Z"),
        ("later", "3", "2026-12-30T10:30:00Z"),
    ] {
        let late = record(key, Some("2026-12-30T09:50:00Z"), content);
        ledger.admit(late, arrival(at(now))).unwrap();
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
        ledger
            .admit(record(key, None, "x"), arrival(at(now)))
            .unwrap();
    }
    let next = ledger.advance(at("2026-12-30T11:00:00Z")).unwrap();
    let snapshot = ledger.snapshot(next, context()).unwrap();
    assert_eq!(snapshot.inputs[1].ready_at, at("2026-12-30T10:20:00Z"));
}

const CUTOFF: &str = "2026-12-30T10:00:00Z";
const NEXT: &str = "2026-12-30T11:00:00Z";
const MILLISECOND_LATER: &str = "2026-12-30T10:00:00.001Z";

fn numbered(version: u64, content: &str) -> Record {
    Record {
        version: Some(version),
        ..record("k", None, content)
    }
}

fn close(ledger: &mut Ledger, cutoff: &str) -> Snapshot {
    let cutoff = ledger.advance(at(cutoff)).unwrap();
    ledger.snapshot(cutoff, context()).unwrap()
}

/// Content digests of the used records.
fn contents(snapshot: &Snapshot) -> Vec<Sha256Digest> {
    snapshot.inputs.iter().map(|input| input.sha256).collect()
}

#[test]
fn a_moment_after_the_cutoff_is_too_late() {
    for (moment, visible) in [
        ("2026-12-30T09:59:59.999999999Z", true),
        (CUTOFF, true),
        ("2026-12-30T10:00:00.000000001Z", false),
        (MILLISECOND_LATER, false),
        ("2026-12-30T10:00:00.7Z", false),
    ] {
        let mut ledger = Ledger::new(Mode::Synthetic);
        let ready = record("ready", None, "1");
        ledger.admit(ready, arrival(at(moment))).unwrap();
        let snapshot = close(&mut ledger, "2026-12-30T10:00:00.8Z");
        assert_eq!(snapshot.inputs.len(), usize::from(visible), "{moment}");
        assert!(snapshot.excluded.is_empty());

        let mut ledger = Ledger::new(Mode::Synthetic);
        let observed = record("observed", Some(moment), "1");
        let early = arrival(at("2026-12-30T09:00:00Z"));
        ledger.admit(observed, early).unwrap();
        let snapshot = close(&mut ledger, CUTOFF);
        assert_eq!(snapshot.inputs.len(), usize::from(visible), "{moment}");
        assert_eq!(snapshot.excluded.len(), usize::from(!visible));
    }
}

#[test]
fn a_withdrawn_measurement_does_not_return() {
    let good = record("k", Some("2026-12-30T09:50:00Z"), "-7");
    for quality in Quality::ALL.into_iter().filter(|q| *q != Quality::Ok) {
        let mut ledger = Ledger::new(Mode::Synthetic);
        let early = arrival(at("2026-12-30T09:55:00Z"));
        ledger.admit(good.clone(), early).unwrap();
        let withdrawn = Record {
            quality,
            ..good.clone()
        };
        let late = arrival(at(MILLISECOND_LATER));
        assert_eq!(ledger.admit(withdrawn, late), Ok(Admission::New(2)));
        // The old good message comes once more.
        assert_eq!(ledger.admit(good.clone(), late), Ok(Admission::Repeated(1)));

        let first = close(&mut ledger, CUTOFF);
        assert_eq!(used(&first), [("k".to_owned(), 1)]);
        let second = close(&mut ledger, NEXT);
        assert!(second.inputs.is_empty(), "{quality}");
        let reasons: Vec<_> = second.excluded.iter().map(|record| record.reason).collect();
        assert_eq!(
            reasons,
            [Exclusion::Superseded, Exclusion::Quality(quality)]
        );
        assert_eq!(ledger.snapshot(first.cutoff, context()), Ok(first));

        let text = serde_json::to_string(&second).unwrap();
        assert!(text.contains(&format!("\"reason\":\"{quality}\"")));
        assert_eq!(serde_json::from_str::<Snapshot>(&text).unwrap(), second);
    }
}

#[test]
fn an_unreliable_time_does_not_hide_a_withdrawal() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let now = arrival(at("2026-12-30T09:55:00Z"));
    let good = record("k", Some("2026-12-30T09:50:00Z"), "-7");
    ledger.admit(good, now).unwrap();
    let withdrawn = Record {
        quality: Quality::ClockUnknown,
        ..record("k", Some("2027-05-01T00:00:00Z"), "-7")
    };
    ledger.admit(withdrawn, now).unwrap();
    assert!(close(&mut ledger, CUTOFF).inputs.is_empty());
}

#[test]
fn a_late_repeat_does_not_undo_a_correction() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let now = arrival(at("2026-12-30T09:20:00Z"));
    for (content, outcome) in [
        ("a", Admission::New(1)),
        ("a", Admission::Repeated(1)),
        ("b", Admission::New(2)),
        ("a", Admission::Repeated(1)),
    ] {
        assert_eq!(ledger.admit(record("k", None, content), now), Ok(outcome));
    }
    let snapshot = close(&mut ledger, CUTOFF);
    assert_eq!(contents(&snapshot), [Sha256Digest::of(b"b")]);
    // The same bytes with another measurement time are other data.
    let moved = record("k", Some("2026-12-30T10:00:00Z"), "a");
    assert_eq!(ledger.admit(moved, now), Ok(Admission::New(3)));
}

#[test]
fn versions_of_the_source_decide() {
    let now = arrival(at("2026-12-30T09:20:00Z"));
    let mut ledger = Ledger::new(Mode::Synthetic);
    for (offered, outcome) in [
        (numbered(1, "a"), Admission::New(1)),
        (numbered(3, "b"), Admission::New(2)),
        (numbered(3, "b"), Admission::Repeated(2)),
        (numbered(1, "a"), Admission::Repeated(1)),
        // Kept, but it does not replace the third version.
        (numbered(2, "c"), Admission::New(3)),
        (numbered(3, "other"), Admission::Conflict),
        (record("k", None, "b"), Admission::Conflict),
    ] {
        assert_eq!(ledger.admit(offered, now), Ok(outcome));
    }
    let snapshot = close(&mut ledger, CUTOFF);
    assert_eq!(used(&snapshot), [("k".to_owned(), 2)]);
    assert_eq!(snapshot.excluded.len(), 2);

    // A new version may return to the earlier contents.
    let returned = ledger.admit(numbered(4, "a"), now);
    assert_eq!(returned, Ok(Admission::New(4)));
    let snapshot = close(&mut ledger, NEXT);
    assert_eq!(contents(&snapshot), [Sha256Digest::of(b"a")]);

    let mut ledger = Ledger::new(Mode::Synthetic);
    ledger.admit(record("k", None, "a"), now).unwrap();
    let mixed = ledger.admit(numbered(1, "a"), now);
    assert_eq!(mixed, Ok(Admission::Conflict));
}

#[test]
fn any_order_of_delivery_gives_the_same_choice() {
    let now = arrival(at("2026-12-30T09:20:00Z"));
    for order in [[1, 2, 3], [3, 2, 1], [2, 3, 1], [3, 1, 2]] {
        let mut ledger = Ledger::new(Mode::Synthetic);
        for version in order {
            let offered = numbered(version, &version.to_string());
            ledger.admit(offered, now).unwrap();
        }
        let snapshot = close(&mut ledger, CUTOFF);
        assert_eq!(contents(&snapshot), [Sha256Digest::of(b"3")], "{order:?}");
    }
}

#[test]
fn first_arrival_is_kept_and_is_not_after_readiness() {
    let mut ledger = Ledger::new(Mode::Synthetic);
    let times = |received_at: &str, stored_at: &str| Arrival {
        received_at: at(received_at),
        stored_at: at(stored_at),
    };
    let first = times("2026-12-30T09:20:00.25Z", "2026-12-30T09:20:01Z");
    // The clock was corrected backwards between the two readings.
    let second = times("2026-12-30T09:30:00Z", "2026-12-30T09:29:59.5Z");
    ledger.admit(record("a", None, "1"), first).unwrap();
    ledger.admit(record("a", None, "1"), second).unwrap();
    ledger.admit(record("b", None, "2"), second).unwrap();
    let snapshot = close(&mut ledger, CUTOFF);
    let actual: Vec<_> = snapshot
        .inputs
        .iter()
        .map(|input| (input.received_at, input.ready_at))
        .collect();
    assert_eq!(
        actual,
        [
            (first.received_at, first.stored_at),
            (second.received_at, second.received_at)
        ]
    );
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
        .admit(
            record("k", None, "data"),
            arrival(at("2026-12-30T09:00:00Z")),
        )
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
        text.replace("\"schema\": 3", "\"schema\": 4"),
        text.replace("2026-12-30T10:00:00Z", "2026-12-30T11:00:00Z"),
        text.replace("\"schema\": 3", "\"schema\": 3, \"extra\": 1"),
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
        .admit(
            record("k", None, "data"),
            arrival(at("2026-12-30T09:00:00Z")),
        )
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
    let project = config.join("weather-forecast-project.yaml");
    let loaded = load_valley(&project, &config.join("weather-forecast-valley.yaml")).unwrap();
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
            ledger.admit(bad.clone(), arrival(now)),
            Err(LedgerError::WrongOrigin(mode, bad.origin))
        );
        let cutoff = ledger.advance(at("2026-12-30T10:00:00Z")).unwrap();
        let own = SnapshotContext { mode, ..context() };
        assert!(ledger.snapshot(cutoff, own).unwrap().inputs.is_empty());
        assert_eq!(
            ledger.admit(good.clone(), arrival(now)),
            Ok(Admission::New(1))
        );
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
