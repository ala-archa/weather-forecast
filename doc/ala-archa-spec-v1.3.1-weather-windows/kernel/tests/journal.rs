//! Minimal in-memory contract examples. A production database must enforce uniqueness atomically.
//! Each example fixes all omitted dimensions (dataset, target window, experiment, etc.).
use std::collections::BTreeMap;
use window13::{change, Change};

#[derive(Debug, PartialEq)]
enum Insert {
    New,
    Replay,
    Conflict,
}

fn put<K: Ord, V: PartialEq>(table: &mut BTreeMap<K, V>, key: K, value: V) -> Insert {
    match table.get(&key) {
        Some(v) if *v == value => Insert::Replay,
        Some(_) => Insert::Conflict,
        None => {
            table.insert(key, value);
            Insert::New
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Event {
    packet: (&'static str, u64),
    recipient: &'static str,
    at: i64,
    recorded: i64,
    tx: u64,
}
const MINUTE: i64 = 60_000_000_000; // ns after 12:00 UTC for this example
fn visible(e: Event, as_of: i64, tx: u64) -> bool {
    e.at <= as_of && e.recorded <= as_of && e.tx <= tx
}

#[test]
fn snapshot_and_late_ack() {
    // Input and forecast are immutable. Later rows use their own identities.
    let snapshot = ("snap-1", 0, 31, "inputs-A");
    let forecast = (snapshot.0, "W", 4 * MINUTE);
    let packet = ("map", 7);
    let publication = Event {
        packet,
        recipient: "valley",
        at: 7 * MINUTE,
        recorded: 7 * MINUTE,
        tx: 33,
    };
    let ack = Event {
        packet,
        recipient: "pi",
        at: 35 * MINUTE,
        recorded: 35 * MINUTE,
        tx: 34,
    };
    let mut events = BTreeMap::new();
    assert_eq!(put(&mut events, ("delivery", 1), ack), Insert::New);
    assert_eq!(put(&mut events, ("delivery", 1), ack), Insert::Replay);
    assert_eq!(
        put(&mut events, ("delivery", 1), Event { tx: 42, ..ack }),
        Insert::Conflict
    );
    assert_eq!(events.len(), 1);
    let delivered = |event: Event, as_of, tx| {
        event.packet == publication.packet
            && event.recipient == "pi"
            && visible(publication, as_of, tx)
            && visible(event, as_of, tx)
    };
    assert!(visible(publication, 10 * MINUTE, 34));
    assert!(!delivered(ack, 10 * MINUTE, 34));
    assert!(!delivered(ack, 35 * MINUTE - 1, 34));
    assert!(!delivered(ack, 36 * MINUTE, 33));
    assert!(delivered(ack, 36 * MINUTE, 34));
    for other in [
        Event {
            recorded: 40 * MINUTE,
            ..ack
        },
        Event {
            packet: ("map", 9),
            ..ack
        },
        Event {
            packet: ("other", 7),
            ..ack
        },
        Event {
            recipient: "other",
            ..ack
        },
    ] {
        assert!(!delivered(other, 36 * MINUTE, 34))
    }
    let eligible = |observed_at| {
        (0..=8 * MINUTE).contains(&forecast.2)
            && forecast.2 < 720 * MINUTE
            && forecast.2 < observed_at
    };
    let mut evaluations = BTreeMap::new();
    // Deliberately invalid observation time on re-evaluation rejects this match.
    put(
        &mut evaluations,
        ("r1", "W", "truth-A"),
        eligible(721 * MINUTE),
    );
    put(
        &mut evaluations,
        ("r2", "W", "truth-B"),
        eligible(4 * MINUTE),
    );
    assert!(evaluations[&("r1", "W", "truth-A")]);
    assert!(!evaluations[&("r2", "W", "truth-B")]);
    assert_eq!(forecast.2, 4 * MINUTE);
    assert_eq!(snapshot.3, "inputs-A");
}

#[derive(Debug, Clone, Copy, Ord, PartialOrd, Eq, PartialEq)]
struct Physical {
    product: &'static str,
    grid: &'static str,
    node: u32,
    member: u8,
    level: &'static str,
    end_hr: u16,
}
// In this fixture accumulation starts at lead 0 of a single init. Variable, provider
// per product, member role, statistic and target slot are fixed for this test.
#[test]
fn supports_are_distinct() {
    let ifs = Physical {
        product: "IFS",
        grid: "a",
        node: 1,
        member: 1,
        level: "sfc",
        end_hr: 24,
    };
    let gefs = Physical {
        product: "GEFS",
        grid: "b",
        ..ifs
    };
    let neighbor = Physical { node: 2, ..ifs };
    let mut rows = BTreeMap::new();
    for key in [ifs, gefs, neighbor] {
        assert_eq!(put(&mut rows, ("start", key), Some("r1")), Insert::New);
        let end = Physical { end_hr: 27, ..key };
        let value = if key == gefs { None } else { Some("r1") };
        assert_eq!(put(&mut rows, ("end", end), value), Insert::New);
    }
    assert_eq!(rows.len(), 6);
    assert_eq!(put(&mut rows, ("start", ifs), Some("r2")), Insert::Conflict);
    let complete = |key| {
        rows[&("start", key)].is_some() && rows[&("end", Physical { end_hr: 27, ..key })].is_some()
    };
    assert!(complete(ifs) && complete(neighbor));
    assert!(!complete(gefs));
    assert_eq!(51 * (3 * 13 + 2 * 6), 2601);
}

#[test]
fn transition_key_and_missing_forecast() {
    // Fixed target 2026-08-29, full window, regional bAll. Slots remain defined
    // for a missing D2. Cut IDs 20 and 30 refer to exact percent thresholds.
    let mut transitions = BTreeMap::new();
    for (trial, d2) in [("complete", Some(0.17977127)), ("gap", None)] {
        let values = [Some(0.17567704), d2, Some(0.20708096)];
        for cut in [20, 30] {
            for (a, b) in [(3, 2), (2, 1), (3, 1)] {
                let key = (trial, a, b, "same_method", cut);
                let result = || change(values[a - 1], values[b - 1], f64::from(cut) / 100.);
                assert_eq!(put(&mut transitions, key, result()), Insert::New);
                assert_eq!(put(&mut transitions, key, result()), Insert::Replay);
            }
        }
    }
    assert_eq!(transitions.len(), 12);
    let get = |trial, a, b, cut| &transitions[&(trial, a, b, "same_method", cut)];
    assert_eq!(get("complete", 3, 2, 20), &Change::Cleared);
    assert_eq!(get("complete", 2, 1, 20), &Change::Quiet);
    assert_eq!(get("complete", 3, 1, 20), &Change::Cleared);
    assert_eq!(get("complete", 3, 1, 30), &Change::Quiet);
    assert_eq!(get("gap", 3, 2, 20), &Change::Unknown);
    assert_eq!(get("gap", 2, 1, 20), &Change::Unknown);
    assert_eq!(get("gap", 3, 1, 20), &Change::Cleared);
    let mut decisions = BTreeMap::new();
    let plan = ("snapshot", "margin10", "original_dates", "initial");
    assert_eq!(put(&mut decisions, plan, ("hash1", "missing")), Insert::New);
    assert_eq!(put(&mut decisions, plan, ("hash2", "D3")), Insert::Conflict);
}
