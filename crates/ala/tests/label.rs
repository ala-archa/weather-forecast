// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod common;

use ala::domain::{Gap, Quality, Reading, Suspicion, UtcHour, UtcInstant};
use ala::ingest::{HUT, HUT_TEMPERATURE, Label, LabelError, hourly_label, is_strict, label_window};
use ala::store::{Archive, ArchiveError, Received};
use ala::wire::{Page, Sample};
use common::fresh_dir;

const SECOND: i128 = 1_000_000_000;

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn hour(number: u32) -> UtcHour {
    UtcHour::floor(at(&format!("{number:02}:00:00")).second())
}

fn after(start: &str, seconds: i64) -> UtcInstant {
    at(start).shifted(seconds).unwrap()
}

fn sample(id: u64, observed_at: UtcInstant, value: f64, qc: Quality) -> Sample {
    Sample {
        id,
        source: HUT.parse().unwrap(),
        key: HUT_TEMPERATURE.parse().unwrap(),
        unit: "degC".parse().unwrap(),
        observed_at,
        received_at: observed_at,
        value: Some(value),
        qc,
    }
}

/// Arrives in the valley at the moment of the measurement.
fn good(id: u64, observed_at: UtcInstant, value: f64) -> Received {
    received(sample(id, observed_at, value, Quality::Ok))
}

fn received(sample: Sample) -> Received {
    Received {
        epoch: "a".parse().unwrap(),
        received_at: sample.observed_at,
        ready_at: sample.observed_at,
        sample,
    }
}

/// The label of 22:00 as it is known an hour later.
fn label(known: &[Received]) -> Label {
    hourly_label(hour(22), hour(23), known).unwrap().unwrap()
}

#[test]
fn nearest_measurement_stands_for_the_hour() {
    let before = good(1, at("21:45:00"), -5.0);
    let after = good(2, at("22:15:00"), -5.5);
    // The earlier one of two equally near, in any order.
    for known in [
        [before.clone(), after.clone()],
        [after.clone(), before.clone()],
    ] {
        let found = label(&known);
        assert_eq!((found.id, found.offset_ns()), (1, -900 * SECOND));
        assert_eq!(found.temperature, Reading::Valid(-5.0));
        assert_eq!((found.hour, found.qc_version), (hour(22), "hut-t1"));
        assert!(found.reasons.is_empty());
    }
    let found = label(std::slice::from_ref(&after));
    assert_eq!((found.id, found.offset_ns()), (2, 900 * SECOND));
    // Fractions of a second count.
    let close = [
        good(4, at("21:59:59.3"), 1.0),
        good(5, at("22:00:00.4"), 1.0),
    ];
    assert_eq!(label(&close).id, 5);
    let nearer = good(3, at("22:14:59.999999999"), -5.5);
    let found = label(&[before, nearer]);
    assert_eq!((found.id, found.offset_ns()), (3, 900 * SECOND - 1));
}

#[test]
fn farther_than_a_quarter_of_an_hour_there_is_no_label() {
    for time in [
        "21:44:59",
        "21:44:59.999999999",
        "22:15:00.000000001",
        "22:15:01",
    ] {
        let known = [good(1, at(time), 0.0)];
        assert_eq!(hourly_label(hour(22), hour(23), &known), Ok(None), "{time}");
    }
    assert_eq!(hourly_label(hour(22), hour(23), &[]), Ok(None));
}

#[test]
fn other_series_are_not_the_temperature_of_the_hut() {
    let mut humidity = good(1, at("22:00:00"), 50.0);
    humidity.sample.key = "bsbmp_humidity_percent".parse().unwrap();
    let mut other = good(2, at("22:00:01"), 5.0);
    other.sample.source = "other".parse().unwrap();
    let known = [humidity, other, good(3, at("22:02:00"), -5.0)];
    assert_eq!(label(&known).id, 3);
    assert_eq!(hourly_label(hour(22), hour(23), &known[..2]), Ok(None));
}

#[test]
fn open_window_and_later_arrivals_are_refused() {
    let mut known = [good(1, at("22:00:00"), -5.0)];
    for cutoff in [21, 22] {
        assert_eq!(
            hourly_label(hour(22), hour(cutoff), &known),
            Err(LabelError::WindowOpen(hour(22)))
        );
    }
    known[0].ready_at = at("23:00:00");
    assert_eq!(label(&known).ready_at, at("23:00:00"));
    known[0].ready_at = at("23:00:00.000000001");
    assert_eq!(
        hourly_label(hour(22), hour(23), &known),
        Err(LabelError::AfterCutoff)
    );
}

/// T05: two different values within a millisecond.
#[test]
fn collision_leaves_the_hour_without_a_usable_label() {
    use Suspicion::{Collision, Jump, SharpJump};
    let first = good(1, at("22:07:57.761"), -15.0);
    let second = good(2, at("22:07:57.762"), -2.44);
    let farther = good(3, at("22:09:57.761"), -2.44);

    // The same phase of a minute is no fault.
    let alone = label(std::slice::from_ref(&first));
    assert_eq!(alone.temperature.usable(), Some(&-15.0));
    assert_eq!(alone.offset_ns(), 477_761_000_000);

    let found = label(&[first, second.clone(), farther]);
    // The good one a bit farther is not taken instead.
    assert_eq!((found.id, found.temperature), (1, Reading::Suspect(-15.0)));
    assert_eq!(found.temperature.usable(), None);
    assert!(found.reasons.iter().eq(&[Collision, Jump, SharpJump]));

    // The hut has marked the second one, but recorded the first one as good before.
    let mut marked = second;
    marked.sample.qc = Quality::Suspect;
    let found = label(&[good(1, at("22:07:57.761"), -15.0), marked]);
    assert_eq!(found.temperature, Reading::Suspect(-15.0));
    assert!(found.reasons.contains(&Collision));
}

/// T05: equal values for an hour, which the hut has noticed only at the end.
#[test]
fn plateau_is_known_when_it_has_lasted_an_hour() {
    let row: Vec<_> = (0..=30)
        .map(|n| good(n + 1, after("22:00:00", n as i64 * 120), -7.2))
        .collect();
    let of = |known: &[Received]| hourly_label(hour(22), hour(23), known).unwrap().unwrap();
    assert_eq!(of(&row[..30]).temperature, Reading::Valid(-7.2));
    let found = of(&row);
    assert_eq!(found.temperature, Reading::Suspect(-7.2));
    assert!(found.reasons.iter().eq(&[Suspicion::Stuck]));
    // This was found with the last of them.
    assert_eq!(found.ready_at, at("23:00:00"));

    // In the middle of a longer row only the nearest part is needed.
    let (from, to) = label_window(hour(20)).unwrap();
    assert_eq!((from, to), (at("18:42:30"), at("21:17:30")));
    let row: Vec<_> = (0..100)
        .map(|n| good(n + 1, after("18:00:00", n as i64 * 150), 1.0))
        .filter(|one| (from..=to).contains(&one.sample.observed_at))
        .collect();
    let found = hourly_label(hour(20), hour(23), &row).unwrap().unwrap();
    assert!(found.reasons.contains(&Suspicion::Stuck));
}

#[test]
fn quality_of_the_measurement_itself() {
    use Quality::{ClockUnknown, Invalid, Missing, Ok, Suspect};
    let gap = Reading::Missing;
    for (value, qc, expected) in [
        (Some(0.0), Ok, Reading::Valid(0.0)),
        (Some(-70.0), Ok, Reading::Valid(-70.0)),
        (Some(55.0), Ok, Reading::Valid(55.0)),
        (Some(1.0), Suspect, Reading::Suspect(1.0)),
        (Some(1.0), Invalid, gap(Gap::Invalid)),
        (Some(1.0), ClockUnknown, gap(Gap::ClockUnknown)),
        (Some(-70.1), Ok, gap(Gap::Invalid)),
        (Some(55.1), Suspect, gap(Gap::Invalid)),
        // An impossible value is worse than a wrong clock.
        (Some(99.0), ClockUnknown, gap(Gap::Invalid)),
        (None, Missing, gap(Gap::Absent)),
        (None, Invalid, gap(Gap::Invalid)),
        (None, ClockUnknown, gap(Gap::ClockUnknown)),
    ] {
        let mut one = good(1, at("22:00:00"), 0.0);
        (one.sample.value, one.sample.qc) = (value, qc);
        // A usable one is near, but there is no jump to it.
        let next = good(2, at("22:02:00"), value.unwrap_or(0.0).clamp(-70.0, 55.0));
        let found = label(&[one, next]);
        assert_eq!(
            (found.id, found.temperature),
            (1, expected),
            "{value:?} {qc}"
        );
    }
    let mut kelvin = good(1, at("22:00:00"), 20.0);
    kelvin.sample.unit = "K".parse().unwrap();
    assert_eq!(label(&[kelvin]).temperature, gap(Gap::Invalid));
}

/// T04: such a time says nothing about the order of measurements.
#[test]
fn unreliable_neighbour_does_not_blame_a_good_measurement() {
    let mut wrong = good(2, at("22:02:00"), 20.0);
    let main = good(1, at("22:00:00"), -5.0);
    let found = label(&[main.clone(), wrong.clone()]);
    assert_eq!(found.temperature, Reading::Suspect(-5.0));
    // The earlier suspicion was lifted by the correction and not before it.
    (wrong.sample.qc, wrong.ready_at) = (Quality::ClockUnknown, at("22:40:00"));
    let found = label(&[main, wrong]);
    assert_eq!(found.temperature, Reading::Valid(-5.0));
    assert_eq!(found.ready_at, at("22:40:00"));
}

#[test]
fn label_is_not_ready_before_its_window_ends() {
    let main = good(1, at("22:00:00"), -5.0);
    assert_eq!(label(std::slice::from_ref(&main)).ready_at, at("22:15:00"));
    // What is too far to matter does not delay it, even if the caller has it.
    let far = good(2, after("22:00:00", 3751), -5.0);
    let found = hourly_label(
        hour(22),
        UtcHour::floor(after("23:00:00", 3600).second()),
        &[main, far],
    );
    assert_eq!(found.unwrap().unwrap().ready_at, at("22:15:00"));
}

struct Valley(Archive);

impl Valley {
    fn new(test: &str) -> Self {
        let stream = "demo-compact-v1".parse().unwrap();
        Self(Archive::open(&fresh_dir(test), stream).unwrap())
    }

    fn page(epoch: &str, samples: Vec<Sample>) -> Page {
        Page {
            epoch: epoch.parse().unwrap(),
            oldest: 1,
            next_after: samples.last().unwrap().id,
            samples,
            frames: Vec::new(),
        }
    }

    fn take(&mut self, epoch: &str, samples: Vec<Sample>, time: UtcInstant) {
        let page = Self::page(epoch, samples);
        self.0.accept(&page, time, || Some(time)).unwrap();
    }

    fn label(&self, of: u32, cutoff: u32) -> Option<Label> {
        self.0.close(hour(cutoff)).unwrap();
        let window = label_window(hour(of)).unwrap();
        let known = self.0.known_at(hour(cutoff), window).unwrap();
        hourly_label(hour(of), hour(cutoff), &known).unwrap()
    }
}

/// T02, T04: what was known at an earlier cutoff stays, later corrections count later.
#[test]
fn corrections_make_new_labels_and_keep_the_old_ones() {
    use Quality::{ClockUnknown, Ok};
    let mut valley = Valley::new("label-corrections");
    let near = at("10:01:00.5");
    let farther = at("10:05:00");
    valley.take("a", vec![sample(1, farther, -4.0, Ok)], at("10:05:01"));
    let first = valley.label(10, 11).unwrap();
    assert_eq!((first.id, first.offset_ns()), (1, 300 * SECOND));

    // A nearer one was delayed.
    valley.take("a", vec![sample(2, near, -4.1, Ok)], at("11:00:00.001"));
    let second = valley.label(10, 12).unwrap();
    assert_eq!(
        (second.id, second.offset_ns()),
        (2, 60 * SECOND + SECOND / 2)
    );
    assert_eq!(second.temperature, Reading::Valid(-4.1));
    assert_eq!(second.ready_at, at("11:00:00.001"));

    // Its withdrawal brings back neither its earlier revision nor the farther one.
    valley.take(
        "a",
        vec![sample(3, near, -4.1, ClockUnknown)],
        at("12:30:00"),
    );
    let third = valley.label(10, 13).unwrap();
    assert_eq!((third.id, third.temperature.usable()), (3, None));
    assert_eq!(third.temperature.qc(), ClockUnknown);

    // A repeated page and a new journal with the same measurement change nothing.
    valley.take(
        "a",
        vec![sample(3, near, -4.1, ClockUnknown)],
        at("13:10:00"),
    );
    valley.take("b", vec![sample(1, near, -4.1, Ok)], at("13:20:00"));
    assert_eq!(valley.label(10, 14), Some(third.clone()));

    for (cutoff, earlier) in [(11, first), (12, second), (13, third)] {
        assert_eq!(valley.label(10, cutoff), Some(earlier));
    }
}

/// T04: a long break leaves hours without labels, measurements that come late fill only
/// later cutoffs.
#[test]
fn delayed_measurements_do_not_reach_earlier_cutoffs() {
    let mut valley = Valley::new("label-delay");
    let samples = [9, 10]
        .into_iter()
        .zip(1..)
        .map(|(number, id)| sample(id, hour(number).start().into(), -3.0, Quality::Ok))
        .collect();
    valley.take("a", samples, at("15:30:00"));
    for cutoff in [11, 15] {
        assert_eq!(valley.label(9, cutoff), None);
    }
    let window = label_window(hour(9)).unwrap();
    assert!(matches!(
        valley.0.known_at(hour(16), window),
        Err(ArchiveError::CutoffOpen(_))
    ));
    let found = valley.label(9, 16).unwrap();
    assert_eq!((found.id, found.ready_at), (1, at("15:30:00")));
    assert_eq!(valley.label(12, 16), None);
}

/// Measurements at the given seconds from 22:00, the first of them stands for the hour.
fn strict(seconds: &[i64], cutoff: UtcHour) -> Option<bool> {
    let ids = 1..;
    let known: Vec<_> = ids
        .zip(seconds)
        .map(|(id, second)| good(id, after("22:00:00", *second), -5.0))
        .collect();
    is_strict(hour(22), after("22:00:00", seconds[0]), cutoff, &known)
}

#[test]
fn narrow_mask_needs_a_close_measurement_away_from_gaps() {
    let next = hour(23);
    // Closer than half an hour to each other, on both sides.
    let around = [-1799, 1799];
    let with = |offset| [&[offset][..], &around].concat();
    assert_eq!(strict(&with(0), next), Some(true));
    assert_eq!(strict(&[60, -1739, 1859], next), Some(true));
    assert_eq!(strict(&[-60, -1859, 1739], next), Some(true));
    assert_eq!(strict(&[61, -1738, 1860], next), Some(false));
    assert_eq!(strict(&[-61, -1860, 1738], next), Some(false));
    // Half an hour is a gap already.
    assert_eq!(strict(&[0, -1800, 1799], next), Some(false));
    assert_eq!(strict(&[0, -1799, 1800], next), Some(false));
    // 10 minutes from a gap are enough, a second less is not.
    assert_eq!(strict(&[0, -600, 600], next), Some(true));
    assert_eq!(strict(&[0, -599, 600], next), Some(false));
    assert_eq!(strict(&[0, -600, 599], next), Some(false));
}

/// What follows is not known yet, but what is wrong already stays so.
#[test]
fn narrow_mask_waits_for_the_end_of_a_possible_gap() {
    let known = |seconds: &[i64]| -> Vec<Received> {
        let one = |(id, second): (u64, &i64)| good(id, after("22:00:00", *second), -5.0);
        (1..).zip(seconds).map(one).collect()
    };
    let far = |cutoff| is_strict(hour(22), at("22:00:00"), cutoff, &known(&[0, -1000, 100]));
    assert_eq!(far(hour(22)), None);
    assert_eq!(far(hour(23)), Some(false));
    // A measurement without a value does not fill a gap.
    let mut gone = known(&[0, -1000, 1000]);
    gone[2].sample.value = None;
    let found = is_strict(hour(22), at("22:00:00"), hour(23), &gone);
    assert_eq!(found, Some(false));
}
