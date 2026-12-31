//! Forecasts that have not come and a hut without a connection: the server part of J19 of
//! the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::fs;

use ala::core::{Change, Remembered, is_signal};
use ala::domain::{Interval, Seq, StreamId, UtcInstant, UtcSecond};
use ala::store::{Event, Hut, OutageError, Registered, Shown};
use ala::wire::{Freshness, Manifest, ReleaseState};

mod archive;

use archive::{Archive, Forecast, Key, date_after, table};

const CUT: f64 = 0.2;

#[test]
fn only_forecasts_that_came_take_part() {
    let of = |shares: [Option<f64>; 3], hidden| {
        let found = Remembered::of(&shares, hidden);
        found.map(|one| (one.count, one.last, one.previous, one.mean, one.highest))
    };
    let all = [Some(0.25), Some(0.5), Some(0.75)];
    assert_eq!(
        of(all, 0),
        Some((3, 0.25, Some(0.5), Some(0.5), Some(0.75)))
    );
    assert_eq!(
        of(all, 1),
        Some((2, 0.5, Some(0.75), Some(0.625), Some(0.75)))
    );
    // A single one is not compared with itself.
    assert_eq!(of(all, 2), Some((1, 0.75, None, None, None)));
    assert_eq!(of(all, 3), None);
    assert_eq!(of(all, 9), None);
    // The mean is of two, and the day before the last one has no forecast.
    let gap = [Some(0.25), None, Some(0.75)];
    assert_eq!(of(gap, 0), Some((2, 0.25, None, Some(0.5), Some(0.75))));
    assert_eq!(of([None, Some(0.5), Some(0.75)], 0), of(all, 1));
    for wrong in [f64::NAN, 1.5, -0.1] {
        assert_eq!(of([Some(wrong), Some(0.5), Some(0.75)], 0), of(all, 1));
    }
    assert_eq!(of([None; 3], 0), None);
}

/// Shares of the first, the second and the third day before the outing.
fn shares(forecasts: &BTreeMap<Key, Forecast>, date: &str, is_region: bool) -> [Option<f64>; 3] {
    [1, 2, 3].map(|days| {
        let forecast = &forecasts[&(date.to_owned(), days)];
        Some(if is_region {
            forecast.any()
        } else {
            forecast.local()
        })
    })
}

/// `series/lag.csv` of the research: hits, false alarms and the Brier score of the last
/// one, the one before it, the mean and the highest, on the days with all measurements.
#[test]
fn j19_archive_without_the_last_forecasts() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let score = |is_region: bool, hidden, way: fn(&Remembered) -> Option<f64>| {
        let (mut hits, mut false_alarms, mut sum, mut count) = (0, 0, 0.0, 0);
        for (date, day) in &archive.days {
            let (truth, is_full) = if is_region {
                (day.region(), day.is_region_full())
            } else {
                (day.local(), day.is_local_full())
            };
            let left = Remembered::of(&shares(&forecasts, date, is_region), hidden).unwrap();
            assert_eq!(left.count, 3 - hidden);
            let (Some(is_bad), Some(share), true) = (truth, way(&left), is_full) else {
                continue;
            };
            let is_named = is_signal(share, CUT).unwrap();
            hits += usize::from(is_bad && is_named);
            false_alarms += usize::from(!is_bad && is_named);
            sum += (share - f64::from(u8::from(is_bad))).powi(2);
            count += 1;
        }
        (
            count,
            hits,
            false_alarms,
            (count > 0).then(|| sum / f64::from(count)),
        )
    };
    type Way = fn(&Remembered) -> Option<f64>;
    let ways: [Way; 4] = [
        |one| Some(one.last),
        |one| one.previous,
        |one| one.mean,
        |one| one.highest,
    ];
    for (is_region, hidden, expected) in [
        (
            false,
            0,
            [
                (40, 18, 0.119_459_10),
                (41, 16, 0.123_275_41),
                (41, 18, 0.119_007_75),
                (41, 21, 0.124_038_04),
            ],
        ),
        (
            false,
            1,
            [
                (41, 16, 0.123_275_41),
                (39, 18, 0.123_574_79),
                (41, 19, 0.121_858_08),
                (41, 19, 0.122_786_95),
            ],
        ),
        (
            true,
            0,
            [
                (35, 40, 0.162_529_25),
                (34, 43, 0.171_015_24),
                (34, 45, 0.167_826_03),
                (35, 48, 0.179_952_90),
            ],
        ),
        (
            true,
            1,
            [
                (34, 43, 0.171_015_24),
                (34, 41, 0.179_442_24),
                (34, 44, 0.173_842_98),
                (34, 46, 0.182_216_63),
            ],
        ),
    ] {
        for (way, (hits, false_alarms, brier)) in ways.into_iter().zip(expected) {
            let found = score(is_region, hidden, way);
            let days = if is_region { 101 } else { 122 };
            assert_eq!((found.0, found.1, found.2), (days, hits, false_alarms));
            assert!((found.3.unwrap() - brier).abs() < 1e-7);
        }
    }
    // After two days only one forecast is left.
    let single = score(true, 2, ways[0]);
    assert_eq!((single.0, single.1, single.2), (101, 34, 41));
    for way in &ways[1..] {
        assert_eq!(score(true, 2, *way), (0, 0, 0, None));
    }
}

/// A measurement that comes after a forecast does not change it, only the newer ones.
#[test]
fn j19_older_forecasts_stay_as_they_were() {
    let (members, mut observations) = (table("members.csv"), table("obs.csv"));
    let date = "2026-11-16";
    let read = |observations: &archive::Table| {
        let archive = Archive::new(&members, observations);
        let drifts = archive.drifts();
        let drifts = [1, 2, 3].map(|days| drifts[&(date.to_owned(), days)].clone());
        (drifts, shares(&archive.forecasts(), date, true))
    };
    let before = read(&observations);
    // The day when the second one was made, the first one knows it already.
    let late = date_after(date, -2);
    let row = observations
        .iter_mut()
        .find(|row| row["t"].starts_with(&late));
    let row = row.unwrap();
    for slot in 0..5 {
        row.insert(format!("c{slot}"), "35".to_owned());
    }
    let after = read(&observations);
    assert_ne!(after.0[0], before.0[0]);
    assert_eq!(after.0[1..], before.0[1..]);
    assert_eq!(after.1[1..], before.1[1..]);
}

const HOUR_S: i64 = 3600;

/// The reference release starts at midnight of 1 January. The numbered ones follow it.
fn release(seq: u64, start_h: i64, hours: usize) -> Manifest {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-rust-spec-v1.0/fixtures/complete/manifest.json"
    );
    let whole = Manifest::parse(fs::read(path).unwrap()).unwrap();
    let mut draft = whole.release().clone();
    draft.seq = Seq::try_from(seq).unwrap();
    draft.anchor = at(start_h, 0).second().try_into().unwrap();
    draft.generated = at(start_h, 120);
    Manifest::build(draft, whole.objects()[..=hours].to_vec()).unwrap()
}

fn at(hours: i64, seconds: i64) -> UtcInstant {
    second(hours, seconds).into()
}

fn second(hours: i64, seconds: i64) -> UtcSecond {
    let start: UtcSecond = "2026-01-01T00:00:00Z".parse().unwrap();
    start.checked_add(hours * HOUR_S + seconds).unwrap()
}

fn span(from_h: i64, to_h: i64) -> Interval {
    Interval::new(second(from_h, 0), second(to_h, 0)).unwrap()
}

fn registered(event: Event, time: UtcInstant) -> Registered {
    Registered {
        number: 1,
        event,
        happened_at: time,
        registered_at: time,
    }
}

/// A release made at the hour of its anchor and confirmed ten minutes later.
fn events(manifests: &[Manifest]) -> Vec<Registered> {
    let of = |manifest: &Manifest| {
        let release = manifest.release();
        let start: UtcInstant = release.anchor.start().into();
        let confirmed = release.anchor.start().checked_add(600).unwrap();
        [
            registered(
                Event::Released {
                    stream: release.stream.clone(),
                    seq: release.seq,
                    cutoff: Some(release.anchor),
                    manifest: manifest.sha256(),
                },
                start,
            ),
            registered(
                Event::Confirmed {
                    stream: release.stream.clone(),
                    seq: release.seq,
                    recipient: "hut".to_owned(),
                },
                confirmed.into(),
            ),
        ]
    };
    manifests.iter().flat_map(of).collect()
}

fn hut(stream: &StreamId) -> Hut<'_> {
    Hut {
        stream,
        recipient: "hut",
        freshness: Freshness {
            aging_after_h: 3,
            stale_after_h: 6,
            clock_error_s: 120,
        },
    }
}

#[test]
fn j19_hut_lives_on_the_last_release_and_then_on_none() {
    // One release every six hours for five days, of 84 hours each.
    let manifests: Vec<_> = (0..20)
        .map(|number| release(number + 1, number as i64 * 6, 84))
        .collect();
    let stream = manifests[0].release().stream.clone();
    let events = events(&manifests);
    let shown = |outage, hours, seconds| {
        let now = (at(hours, seconds), true);
        hut(&stream)
            .shown(&events, &manifests, outage, now)
            .unwrap()
    };
    let seq = |one: &Shown| one.seq.map(Seq::get);
    // From 06 of the second day by the local time, 12 hours.
    let outing = span(48, 60);

    let usual = shown(None, 42, 700);
    assert_eq!((seq(&usual), usual.state), (Some(8), ReleaseState::Fresh));
    assert!(usual.covers(outing));
    // The next one is there only when the node has confirmed it.
    assert_eq!(seq(&shown(None, 48, 599)), Some(8));
    assert_eq!(seq(&shown(None, 48, 600)), Some(9));

    let outage = Some(span(6, 200));
    for (hours, seconds, state, is_covered) in [
        (5, 3599, ReleaseState::Aging, true),
        (6, 600, ReleaseState::Stale, true),
        (48, 0, ReleaseState::Stale, true),
        // The first hour of the outing is over and is not shown any more.
        (49, 0, ReleaseState::Stale, false),
        (83, 3599, ReleaseState::Stale, false),
        (84, 0, ReleaseState::Expired, false),
        (120, 0, ReleaseState::Expired, false),
    ] {
        let found = shown(outage, hours, seconds);
        assert_eq!((seq(&found), found.state), (Some(1), state), "{hours}");
        assert_eq!(found.covers(outing), is_covered, "{hours}");
    }
    // The last hour that is left, and the first one after it.
    let last = shown(outage, 83, 3599);
    assert!(last.covers(span(83, 84)) && !last.covers(span(83, 85)));
    assert!(!last.covers(span(82, 84)) && !shown(outage, 84, 0).covers(span(83, 84)));
    // Only 72 hours are shown of a release that is still young.
    assert!(shown(outage, 6, 0).covers(span(6, 78)));
    assert!(!shown(outage, 6, 0).covers(span(6, 79)));

    // The release confirmed after the outage ends the gap, those within it are lost.
    let short = Some(span(6, 24));
    assert_eq!(seq(&shown(short, 23, 3599)), Some(1));
    assert_eq!(seq(&shown(short, 24, 599)), Some(1));
    assert_eq!(seq(&shown(short, 24, 600)), Some(5));
    // Nothing was ever delivered, and no older forecast takes the place.
    let empty = shown(Some(span(0, 200)), 48, 0);
    assert_eq!(
        (seq(&empty), empty.state, empty.covers(outing)),
        (None, ReleaseState::Empty, false)
    );
}

#[test]
fn j19_hut_without_a_clock_or_a_whole_release_shows_nothing() {
    let manifests = [release(1, 0, 84), release(2, 6, 84)];
    let stream = manifests[0].release().stream.clone();
    let mut events = events(&manifests);
    let shown = |events: &[Registered], manifests: &[Manifest], is_clock_ok| {
        hut(&stream).shown(events, manifests, None, (at(7, 0), is_clock_ok))
    };
    let blind = shown(&events, &manifests, false).unwrap();
    assert_eq!(
        (blind.seq.map(Seq::get), blind.state),
        (Some(2), ReleaseState::ClockUnknown)
    );
    assert!(!blind.covers(span(8, 9)));

    let second = Seq::try_from(2).unwrap();
    let found = shown(&events, &manifests[..1], true);
    assert_eq!(found, Err(OutageError::NoManifest(second)));
    // The same number with other contents.
    let forged = [manifests[0].clone(), release(2, 6, 72)];
    let found = shown(&events, &forged, true);
    assert_eq!(found, Err(OutageError::OtherManifest(second)));
    let made = events.remove(2);
    assert_eq!(
        shown(&events, &manifests, true),
        Err(OutageError::NeverReleased(second))
    );
    events.insert(2, made);

    // Another node and another stream say nothing about this one.
    let other: StreamId = "other".parse().unwrap();
    for (stream, recipient) in [(&stream, "elsewhere"), (&other, "hut")] {
        let hut = Hut {
            stream,
            recipient,
            ..hut(stream)
        };
        let found = hut
            .shown(&events, &manifests, None, (at(7, 0), true))
            .unwrap();
        assert_eq!(found.state, ReleaseState::Empty);
    }
}

/// Without the last forecast the change to it is not known, the older one is.
#[test]
fn lost_forecast_does_not_clear_a_signal() {
    let share = |shares: [Option<f64>; 3], days: usize| shares[days - 1];
    let shares = [None, Some(0.1), Some(0.3)];
    let change = |old, new| Change::of(share(shares, old), share(shares, new), CUT);
    assert_eq!(
        [(3, 2), (2, 1), (3, 1)].map(|(old, new)| change(old, new)),
        [Change::Cleared, Change::Unknown, Change::Unknown]
    );
}
