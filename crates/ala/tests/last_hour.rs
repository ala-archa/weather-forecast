// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use ala::domain::{Quality, UtcHour, UtcInstant};
use ala::ingest::{HUT, HUT_TEMPERATURE, LabelError, last_hour, last_hour_window};
use ala::store::Received;
use ala::wire::Sample;

fn at(text: &str) -> UtcInstant {
    format!("2026-12-29T{text}Z").parse().unwrap()
}

fn cutoff() -> UtcHour {
    UtcHour::floor(at("12:00:00").second())
}

fn sample(time: &str, value: f64) -> Received {
    let observed_at = at(time);
    Received {
        epoch: "a".parse().unwrap(),
        received_at: observed_at,
        ready_at: observed_at,
        sample: Sample {
            id: 1,
            source: HUT.parse().unwrap(),
            key: HUT_TEMPERATURE.parse().unwrap(),
            unit: "degC".parse().unwrap(),
            observed_at,
            received_at: observed_at,
            value: Some(value),
            qc: Quality::Ok,
        },
    }
}

fn medians(known: &[Received]) -> Vec<Option<f64>> {
    let found = last_hour(cutoff(), known).unwrap();
    found
        .slices
        .map(|one| one.map(|one| one.temperature))
        .into()
}

#[test]
fn end_of_a_slice_belongs_to_it_and_its_start_does_not() {
    let known = [
        // The hour before.
        sample("11:00:00", -1.0),
        sample("11:00:01", -2.0),
        sample("11:10:01", -4.0),
        sample("12:00:00", -5.0),
    ];
    let expected = [Some(-2.0), Some(-4.0), None, None, None, Some(-5.0)];
    assert_eq!(medians(&known), expected);
    let known = [sample("11:10:00", -3.0), sample("11:20:00", -4.0)];
    assert_eq!(medians(&known)[..3], [Some(-3.0), Some(-4.0), None]);
}

#[test]
fn slice_has_the_medians_of_its_values_and_of_its_times() {
    let known = [
        sample("11:21:00", -4.0),
        sample("11:22:00", -9.0),
        sample("11:29:00", -5.0),
        sample("11:29:30", -6.0),
    ];
    let slice = last_hour(cutoff(), &known).unwrap().slices[2].unwrap();
    assert_eq!(slice.temperature, -5.5);
    assert_eq!(
        (slice.time, slice.first_at),
        (at("11:25:30"), at("11:21:00"))
    );
    let slice = last_hour(cutoff(), &known[..3]).unwrap().slices[2].unwrap();
    assert_eq!((slice.temperature, slice.time), (-5.0, at("11:22:00")));
}

#[test]
fn only_measurements_of_good_quality_count() {
    let mut known = vec![
        sample("11:55:00", -8.0),
        // An impossible change, both are suspect.
        sample("11:58:00", -7.0),
        sample("11:59:00", 25.0),
    ];
    assert_eq!(medians(&known)[5], Some(-8.0));
    known[2].sample.value = Some(-4.0);
    known[2].sample.qc = Quality::Suspect;
    assert_eq!(medians(&known)[5], Some(-7.5));
    known[1].sample.qc = Quality::ClockUnknown;
    known[2].sample.qc = Quality::Invalid;
    let found = last_hour(cutoff(), &known).unwrap();
    assert_eq!(found.last_at, Some(at("11:55:00")));
}

#[test]
fn last_measurement_is_at_most_a_quarter_of_an_hour_old() {
    let is_fresh = |time| {
        let found = last_hour(cutoff(), &[sample(time, -5.0)]).unwrap();
        found.is_fresh(cutoff())
    };
    assert!(is_fresh("11:45:00") && is_fresh("12:00:00"));
    assert!(!is_fresh("11:44:59.999999999"));
    assert!(!last_hour(cutoff(), &[]).unwrap().is_fresh(cutoff()));
}

#[test]
fn nothing_after_the_cutoff_may_be_given() {
    let mut late = sample("11:59:00", -5.0);
    late.ready_at = at("12:00:00.001");
    for known in [late, sample("12:00:00.001", -5.0)] {
        assert_eq!(last_hour(cutoff(), &[known]), Err(LabelError::AfterCutoff));
    }
    // A row of equal values may begin long before the hour.
    let (from, to) = last_hour_window(cutoff()).unwrap();
    assert_eq!((from, to), (at("09:57:30"), at("12:00:00")));
}
