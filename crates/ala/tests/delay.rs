//! Two dates and two lengths of an outing: J17 of the addendum about weather windows. The
//! counts for 18 h need the archive of the research, see the example `return_archive`.

#![allow(clippy::unwrap_used)]

use ala::core::{Onset, at_least, choose_date, either_independent, is_second_better};

mod archive;

use archive::Archive;

#[test]
fn j17_margin_itself_is_not_enough_for_two_dates() {
    let better = |first, second, margin| is_second_better([Some(first), Some(second)], margin);
    for (first, second, margin, expected) in [
        (0.4, 0.3, 0.1, false),
        (0.4, 0.3, 0.0, true),
        (0.4, 0.3 - 1e-9, 0.1, true),
        (0.3, 0.3, 0.0, false),
        (0.3, 0.3 - 1e-14, 0.0, false),
        (0.2, 0.9, 0.0, false),
    ] {
        assert_eq!(
            better(first, second, margin),
            Some(expected),
            "{first} {second}"
        );
    }
    // The rule for three dates takes the same difference.
    assert_eq!(choose_date([Some(0.4), Some(0.3), Some(0.9)], 0.1), Some(1));
    assert_eq!(is_second_better([Some(0.4), None], 0.1), None);
    assert_eq!(is_second_better([None, Some(0.4)], 0.1), None);
    assert_eq!(better(0.4, f64::NAN, 0.1), None);
    assert_eq!(better(1.1, 0.4, 0.1), None);
    assert_eq!(better(0.4, 0.3, -0.1), None);
}

#[test]
fn either_of_two_independent_events() {
    assert_eq!(either_independent(0.5, 0.5), Some(0.75));
    assert_eq!(
        either_independent(0.0, 0.3),
        Some(0.3).map(|share: f64| 1.0 - (1.0 - share))
    );
    assert_eq!(either_independent(1.0, 0.3), Some(1.0));
    assert_eq!(either_independent(f64::NAN, 0.3), None);
    assert_eq!(either_independent(0.3, 1.2), None);
}

#[test]
fn onset_needs_a_quiet_way_before_it() {
    let (yes, no) = (Some(true), Some(false));
    for (passed, last, expected) in [
        (yes, yes, Onset::Before),
        (yes, None, Onset::Before),
        (no, yes, Onset::Began),
        (no, no, Onset::Quiet),
        (no, None, Onset::Unknown),
        (None, yes, Onset::Unknown),
        (None, no, Onset::Unknown),
    ] {
        assert_eq!(Onset::of(passed, last), expected);
    }
}

#[test]
fn j17_worsening_after_noon() {
    let archive = Archive::read();
    let full = archive.days.values().filter(|day| day.is_region_full());
    let half = |day: &archive::Day, number| at_least(1, &day.half(number));
    let onsets: Vec<_> = full
        .map(|day| Onset::of(half(day, 0), half(day, 1)))
        .collect();
    let count = |wanted| onsets.iter().filter(|one| **one == wanted).count();
    let quiet = count(Onset::Quiet);
    assert_eq!((count(Onset::Began), count(Onset::Began) + quiet), (11, 77));
    assert_eq!((count(Onset::Before), count(Onset::Unknown)), (24, 0));
}
