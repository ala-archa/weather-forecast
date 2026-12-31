//! Window and state of a release at different moments.
// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;

use ala::domain::UtcInstant;
use ala::wire::{Freshness, Manifest, Moment, PublicStatus, ReleaseState, Window};

/// The reference functions of the specification.
#[rustfmt::skip]
#[allow(dead_code, clippy::all)]
#[path = "../../../doc/ala-archa-rust-spec-v1.0/lab/src/lib.rs"]
mod reference;

const FRESHNESS: Freshness = Freshness {
    aging_after_h: 3,
    stale_after_h: 6,
    clock_error_s: 120,
};

/// The reference release, from 2026-01-01T00:00:00Z, cut to the given length.
fn release(hours: usize) -> Manifest {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-rust-spec-v1.0/fixtures/complete/manifest.json"
    );
    let whole = Manifest::parse(fs::read(path).unwrap()).unwrap();
    let objects = whole.objects()[..=hours].to_vec();
    let manifest = Manifest::build(whole.release().clone(), objects).unwrap();
    assert_eq!(manifest.hours(), hours);
    manifest
}

fn at(text: &str) -> UtcInstant {
    text.parse().unwrap()
}

/// Moment that many seconds after the anchor.
fn after(seconds: u32) -> UtcInstant {
    let (day, rest) = (seconds / 86_400 + 1, seconds % 86_400);
    let (hour, minute, second) = (rest / 3600, rest / 60 % 60, rest % 60);
    at(&format!(
        "2026-01-{day:02}T{hour:02}:{minute:02}:{second:02}Z"
    ))
}

fn judge(manifest: &Manifest, now: UtcInstant) -> (ReleaseState, u32, u32) {
    let (state, Window { first, count }) = FRESHNESS.judge(Some(manifest), Moment::Trusted(now));
    (state, first, count)
}

#[test]
fn states_change_exactly_at_their_boundaries() {
    use ReleaseState::{Aging, Expired, Fresh, Stale};
    let long = release(84);
    let short = release(72);
    for (seconds, state, first, in_long, in_short) in [
        (0, Fresh, 0, 72, 72),
        (3 * 3600 - 1, Fresh, 2, 72, 70),
        (3 * 3600, Aging, 3, 72, 69),
        (6 * 3600 - 1, Aging, 5, 72, 67),
        (6 * 3600, Stale, 6, 72, 66),
        (12 * 3600, Stale, 12, 72, 60),
        (13 * 3600 - 1, Stale, 12, 72, 60),
        (13 * 3600, Stale, 13, 71, 59),
        (72 * 3600 - 1, Stale, 71, 13, 1),
    ] {
        let now = after(seconds);
        assert_eq!(judge(&long, now), (state, first, in_long), "{seconds}");
        assert_eq!(judge(&short, now), (state, first, in_short), "{seconds}");
    }
    assert_eq!(judge(&short, after(72 * 3600)), (Expired, 72, 0));
    assert_eq!(judge(&long, after(84 * 3600 - 1)), (Stale, 83, 1));
    assert_eq!(judge(&long, after(84 * 3600)), (Expired, 84, 0));
    assert_eq!(judge(&long, at("2036-01-01T00:00:00Z")), (Expired, 84, 0));
}

#[test]
fn window_equals_the_reference_at_every_age() {
    for hours in 72..=84 {
        let manifest = release(hours);
        for age in 0..100 {
            let (state, first, count) = judge(&manifest, after(age * 3600 + 1799));
            let expected = reference::window(i64::from(age), hours as i64);
            let shown = (count > 0).then(|| i64::from(first)..i64::from(first + count));
            assert_eq!(shown, expected, "{hours} hours at {age}");
            assert_eq!(state == ReleaseState::Expired, expected.is_none());
        }
    }
}

#[test]
fn release_from_the_future_means_a_wrong_clock() {
    // The release was generated at 00:02.
    let manifest = release(84);
    let unknown = (ReleaseState::ClockUnknown, 0, 0);
    let fresh = (ReleaseState::Fresh, 0, 72);
    assert_eq!(judge(&manifest, at("2026-01-01T00:00:00Z")), fresh);
    assert_eq!(judge(&manifest, at("2025-12-31T23:59:59.999Z")), unknown);
    assert_eq!(judge(&manifest, at("1970-01-01T00:00:10Z")), unknown);

    // The anchor itself may be a little ahead, no hours before it appear.
    let mut draft = manifest.release().clone();
    draft.generated = "2026-01-01T00:00:00Z".parse().unwrap();
    let early = Manifest::build(draft, manifest.objects().to_vec()).unwrap();
    assert_eq!(judge(&early, at("2025-12-31T23:58:00Z")), fresh);
    assert_eq!(judge(&early, at("2025-12-31T23:57:59Z")), unknown);
}

#[test]
fn unknown_time_hides_everything_but_the_number() {
    let manifest = release(84);
    let now = after(3600);
    let status = |release, moment| {
        let stream = "demo-compact-v1".parse().unwrap();
        let status = PublicStatus::new(stream, release, moment, &FRESHNESS);
        serde_json::to_string(&status).unwrap()
    };
    assert_eq!(
        status(Some(&manifest), Moment::Trusted(now)),
        r#"{"stream":"demo-compact-v1","state":"fresh","seq":1,"first_offset":1,"usable_hours":72,"now":"2026-01-01T01:00:00Z"}"#
    );
    assert_eq!(
        status(Some(&manifest), Moment::Untrusted(now)),
        r#"{"stream":"demo-compact-v1","state":"clock_unknown","seq":1,"first_offset":0,"usable_hours":0,"now":"2026-01-01T01:00:00Z"}"#
    );
    assert_eq!(
        status(None, Moment::Trusted(now)),
        r#"{"stream":"demo-compact-v1","state":"empty","seq":null,"first_offset":0,"usable_hours":0,"now":"2026-01-01T01:00:00Z"}"#
    );
    assert!(status(None, Moment::Untrusted(now)).contains("clock_unknown"));
}
