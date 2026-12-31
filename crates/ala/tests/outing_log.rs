//! What is fixed first, what counts in a report and what has reached the hut: J01 of the
//! addendum about whole outings.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::PathBuf;

use ala::core::Target;
use ala::domain::{Interval, Seq, Sha256Digest, StreamId, UtcHour, UtcInstant, UtcSecond};
use ala::store::{
    Admission, Basis, Chosen, Delivery, Evening, Event, EventLog, Fixed, NotEligible, OutingChoice,
    OutingEntry, OutingForecast, OutingLog, OutingLogError, Phase,
};

const HUT: &str = "edge.example";

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let name = format!("ala-outing-log-{}-{name}", std::process::id());
        let dir = std::env::temp_dir().join(name);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    fn log(&self) -> OutingLog {
        OutingLog::open(&self.0.join("outings")).unwrap()
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn at(time: &str) -> UtcInstant {
    format!("2026-12-29T{time}Z").parse().unwrap()
}

fn cutoff() -> UtcHour {
    "2026-12-29T12:00:00Z".parse().unwrap()
}

fn start() -> UtcSecond {
    "2026-12-30T00:00:00Z".parse().unwrap()
}

fn forecast(event: &str, share: Result<f64, String>) -> OutingEntry {
    let window = Interval::new(start(), start().checked_add(12 * 3600).unwrap()).unwrap();
    OutingEntry::Forecast(OutingForecast {
        target: Target {
            trial: "live".to_owned(),
            candidate: "raw".to_owned(),
            area: "isoc/Adygene".to_owned(),
            geometry: Sha256Digest::of(b"node"),
            window,
            part: window,
            event: event.to_owned(),
        },
        cutoff: cutoff(),
        days: 1,
        share,
        votes: None,
        mean: Some(-0.1 - 0.2),
        inputs: None,
        history: vec![(7, None), (8, Some(0.1 + 0.2))],
    })
}

fn choice(phase: Phase) -> OutingEntry {
    OutingEntry::Choice(OutingChoice {
        trial: "live".to_owned(),
        cutoff: cutoff(),
        plan: cutoff(),
        candidate: "raw".to_owned(),
        policy: "move_by_0.10".to_owned(),
        phase,
        parent: None,
        scores: vec![
            (start().checked_add(86400).unwrap(), Some(0.1)),
            (start(), None),
        ],
        chosen: Chosen::Missing,
    })
}

fn evening() -> OutingEntry {
    OutingEntry::Evening(Evening {
        trial: "live".to_owned(),
        cutoff: cutoff(),
        basis: Ok(Basis {
            snapshot: Sha256Digest::of(b"snapshot"),
            settings: Sha256Digest::of(b"settings"),
            program: "1.0.0".to_owned(),
            mode: "shadow".to_owned(),
            run: "2026-12-29T00:00:00Z".parse().unwrap(),
        }),
    })
}

fn fixed(entry: OutingEntry, frozen_at: &str) -> Fixed {
    Fixed {
        entry,
        frozen_at: at(frozen_at),
    }
}

#[test]
fn j01_first_entries_stay_with_their_time() {
    let root = Root::new("first");
    let mut log = root.log();
    let entries = [
        forecast("wind", Ok(0.1 + 0.2)),
        forecast("cold", Err("no run".to_owned())),
        choice(Phase::First),
        choice(Phase::Review),
    ];
    let first = "12:04:00.000000001";
    let mut freeze = |entries: &[OutingEntry], time: &str| {
        let now = at(time);
        log.freeze(entries, || Some(now)).unwrap()
    };
    assert_eq!(freeze(&entries, first), Admission::New(4));
    assert_eq!(freeze(&entries, "15:00:00"), Admission::Repeated(4));
    // Nothing of a contradiction is kept, the new part neither.
    let other = [
        forecast("rain", Ok(0.5)),
        forecast("wind", Ok(0.1)),
        evening(),
    ];
    assert_eq!(freeze(&other, "15:00:00"), Admission::Conflict);
    // Another thread of the same server.
    let mut second = root.log();
    let again = second.freeze(&entries, || Some(at("12:05:00")));
    assert_eq!(again.unwrap(), Admission::Repeated(4));

    let kept = root.log().read(cutoff()).unwrap();
    let expected = entries.clone().map(|entry| fixed(entry, first));
    assert_eq!(kept, expected);
    assert_eq!(second.last_evening().unwrap(), None);
    second
        .freeze(&[evening()], || Some(at("12:06:00")))
        .unwrap();
    assert_eq!(second.last_evening().unwrap(), Some(cutoff()));
    assert_eq!(root.log().read(cutoff()).unwrap()[..4], expected);
    let next = cutoff().checked_add(24).unwrap();
    assert_eq!(second.read(next).unwrap(), []);
}

#[test]
fn nothing_is_fixed_without_a_time_after_the_cutoff() {
    let root = Root::new("time");
    let mut log = root.log();
    let entries = [forecast("wind", Ok(0.5))];
    let without = log.freeze(&entries, || None);
    assert!(matches!(without, Err(OutingLogError::Clock)));
    let early = log.freeze(&entries, || Some(at("11:59:59.999999999")));
    assert!(matches!(early, Err(OutingLogError::BeforeCutoff(_))));
    assert_eq!(log.read(cutoff()).unwrap(), []);
    let exact = log.freeze(&entries, || Some(at("12:00:00")));
    assert_eq!(exact.unwrap(), Admission::New(1));
}

#[test]
fn eight_minutes_are_in_time() {
    let is_in_time = |entry, time| fixed(entry, time).is_in_time();
    for entry in [forecast("wind", Ok(0.5)), choice(Phase::First)] {
        assert!(is_in_time(entry.clone(), "12:00:00"));
        assert!(is_in_time(entry.clone(), "12:08:00"));
        assert!(!is_in_time(entry, "12:08:00.000000001"));
    }
    assert!(!is_in_time(evening(), "12:00:00"));
    // The first of the compared outings has begun, whatever the order of the dates is.
    let mut begun = choice(Phase::First);
    if let OutingEntry::Choice(one) = &mut begun {
        one.scores[1].0 = at("12:05:00").second();
    }
    assert!(is_in_time(begun.clone(), "12:04:59"));
    assert!(!is_in_time(begun, "12:05:00"));
}

/// J01: the inputs at 12:00, the forecast at 12:04, the map at 12:07 and its confirmation
/// at 12:35. None of them changes another.
#[test]
fn j01_fixing_eligibility_and_delivery_are_three_different_things() {
    let root = Root::new("three");
    let stream: StreamId = "ala-archa-1".parse().unwrap();
    let other: StreamId = "ala-archa-2".parse().unwrap();
    let mut log = root.log();
    log.freeze(&[forecast("wind", Ok(0.5))], || Some(at("12:04:00")))
        .unwrap();
    let mut events = EventLog::open(&root.0).unwrap();
    let released = |stream: &StreamId, seq: u64, cutoff| Event::Released {
        stream: stream.clone(),
        seq: Seq::try_from(seq).unwrap(),
        manifest: Sha256Digest::of(b"manifest"),
        cutoff,
    };
    let confirmed = |stream: &StreamId, seq: u64, recipient: &str| Event::Confirmed {
        stream: stream.clone(),
        seq: Seq::try_from(seq).unwrap(),
        recipient: recipient.to_owned(),
    };
    let mut note = |event, happened: &str, registered: &str| {
        events
            .register(&[(event, at(happened))], at(registered))
            .unwrap();
    };
    // Those of another stream, of another cutoff and of an unknown one do not count.
    let before = cutoff().checked_add(-1).unwrap();
    note(released(&other, 9, Some(cutoff())), "12:01:00", "12:01:00");
    note(released(&stream, 6, Some(before)), "12:01:00", "12:01:00");
    note(released(&stream, 8, None), "12:01:00", "12:01:00");
    note(released(&stream, 7, Some(cutoff())), "12:07:00", "12:07:00");
    // Another number, another node and another stream confirm nothing.
    note(confirmed(&stream, 6, HUT), "12:08:00", "12:08:00");
    note(
        confirmed(&stream, 7, "other.example"),
        "12:08:00",
        "12:08:00",
    );
    note(confirmed(&other, 7, HUT), "12:08:00", "12:08:00");
    note(confirmed(&stream, 7, HUT), "12:35:00", "12:40:00");
    note(confirmed(&stream, 7, HUT), "12:50:00", "12:50:00");

    let known = |time: &str| events.known_at(at(time), i64::MAX).unwrap();
    let delivery = |time: &str| Delivery::of(cutoff(), (&stream, HUT), &known(time));
    let seq = Seq::try_from(7).unwrap();
    assert_eq!(delivery("12:06:00"), Delivery::NoRelease);
    assert_eq!(delivery("12:10:00"), Delivery::Unknown(seq));
    // It has happened by 12:36, but nobody knew here.
    assert_eq!(delivery("12:36:00"), Delivery::Unknown(seq));
    let done = Delivery::Confirmed(seq, at("12:35:00"));
    assert_eq!(delivery("12:40:00"), done);
    assert_eq!(delivery("13:00:00"), done);

    let kept = log.read(cutoff()).unwrap();
    let measured = [at("23:00:00"), at("22:00:00")];
    let eligible =
        |time: &str, observed: &[UtcInstant]| kept[0].eligible(observed, &stream, &known(time));
    // The delivery does not matter, the work of the server does.
    assert_eq!(eligible("12:10:00", &measured), Ok(()));
    assert_eq!(eligible("12:06:00", &measured), Err(NotEligible::NoRelease));
    assert_eq!(eligible("13:00:00", &[]), Err(NotEligible::NothingMeasured));
    assert_eq!(
        eligible("13:00:00", &[measured[0], at("12:04:00")]),
        Err(NotEligible::AfterMeasurement)
    );
    let late = fixed(forecast("wind", Ok(0.5)), "12:09:00");
    assert_eq!(
        late.eligible(&measured, &stream, &known("13:00:00")),
        Err(NotEligible::Late)
    );
    // Nothing of this is written back.
    assert_eq!(log.read(cutoff()).unwrap(), kept);
    assert_eq!(kept[0].frozen_at, at("12:04:00"));
}

#[test]
fn refused_release_is_not_delivered_until_it_is_confirmed() {
    let root = Root::new("refused");
    let stream: StreamId = "ala-archa-1".parse().unwrap();
    let seq = Seq::try_from(7).unwrap();
    let mut events = EventLog::open(&root.0).unwrap();
    let mut state = |event, time: &str| {
        events.register(&[(event, at(time))], at(time)).unwrap();
        let known = events.known_at(at(time), i64::MAX).unwrap();
        Delivery::of(cutoff(), (&stream, HUT), &known)
    };
    let released = Event::Released {
        stream: stream.clone(),
        seq,
        manifest: Sha256Digest::of(b"manifest"),
        cutoff: Some(cutoff()),
    };
    assert_eq!(state(released, "12:07:00"), Delivery::Unknown(seq));
    let refused = Event::Refused {
        stream: stream.clone(),
        seq,
        recipient: HUT.to_owned(),
        reason: "no place".to_owned(),
    };
    assert_eq!(state(refused, "12:08:00"), Delivery::Refused(seq));
    let confirmed = Event::Confirmed {
        stream: stream.clone(),
        seq,
        recipient: HUT.to_owned(),
    };
    let done = Delivery::Confirmed(seq, at("12:09:00"));
    assert_eq!(state(confirmed, "12:09:00"), done);
}
