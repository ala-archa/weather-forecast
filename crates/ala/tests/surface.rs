// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used)]

use std::fs;

use ala::core::surface::{
    Available, Day, Outcome, Season, Sight, Sights, SurfaceError, compare, guessed_at, guesses,
    judge, last_seen, nearest,
};
use ala::core::{Areas, ClassMap};
use ala::domain::{Mode, Origin, Sha256Digest, UtcHour, UtcInstant};
use ala::geo::{Frame, Grid, Zone};
use ala::store::{Picture, Scene, Scenes};

/// For the team only: read here, never copied into a program or a log.
const PICTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference/satellite/"
);
const CUT: Frame = Frame {
    west: 460_540,
    north: 4_709_820,
    cols: 252,
    rows: 252,
};

fn at(text: &str) -> UtcInstant {
    text.parse().unwrap()
}

fn day(text: &str) -> UtcHour {
    format!("{text}T06:00:00Z").parse().unwrap()
}

/// Cell with so many square metres of snow and of bare ground, the rest is a cloud.
fn areas(snow: u32, bare: u32) -> Areas {
    let mut areas = Areas::default();
    areas.classes[11] = snow;
    areas.classes[5] = bare;
    areas.classes[9] = 900 - snow - bare;
    areas
}

/// Picture that is here 5 hours after it was taken.
fn sight(id: &str, taken: &str, cells: &[Areas]) -> Sight {
    let taken_at = at(taken);
    Sight {
        picture: id.to_owned(),
        id: id.to_owned(),
        taken_at,
        made_at: taken_at.shifted(3600).unwrap(),
        available: Available::Simulated(taken_at.shifted(5 * 3600).unwrap()),
        cells: Some(cells.to_vec()),
    }
}

fn sights(all: &[Sight]) -> Sights {
    Sights::new(all.to_vec()).unwrap()
}

fn only(all: &[Sight], now: &str) -> Option<f64> {
    last_seen(&sights(all).known(at(now)), at(now))[0]
}

#[test]
fn j27_half_of_0_4_and_0_8_is_0_6_up_to_240_hours() {
    let seen = sight("a", "2026-08-01T05:30:00Z", &[areas(720, 180)]);
    let last = |now| only(std::slice::from_ref(&seen), now);
    assert_eq!(last("2026-08-11T05:30:00Z"), Some(0.8));
    assert_eq!(last("2026-08-11T05:30:00.000001Z"), None);
    assert_eq!(last("2026-08-11T05:30:01Z"), None);
    let half = |now| guesses(0.4, last(now))[2];
    assert!((half("2026-08-11T05:30:00Z") - 0.6).abs() < 1e-12);
    assert_eq!(half("2026-08-11T05:30:01Z"), 0.4);
    assert_eq!(guesses(0.4, None), [0.4; 3]);
    // Bare ground was seen, it is not the same as nothing.
    assert_eq!(guesses(0.4, Some(0.0)), [0.4, 0.0, 0.2]);
}

#[test]
fn j27_nothing_seen_is_no_answer_and_keeps_the_age() {
    let old = sight("a", "2026-08-01T06:00:00Z", &[areas(300, 600)]);
    let cloudy = sight("b", "2026-08-10T06:00:00Z", &[areas(0, 0)]);
    let all = [old, cloudy.clone()];
    assert_eq!(only(&all, "2026-08-11T06:00:00Z"), Some(1.0 / 3.0));
    // The cloudy one is a day old, but it has shown nothing.
    assert_eq!(only(&all, "2026-08-11T06:00:01Z"), None);
    assert_eq!(only(&[cloudy], "2026-08-11T06:00:00Z"), None);
}

#[test]
fn j27_only_what_was_here_in_time_is_seen() {
    let old = sight("a", "2026-08-01T06:00:00Z", &[areas(0, 900)]);
    let new = sight("b", "2026-08-04T01:00:00Z", &[areas(900, 0)]);
    let all = [old.clone(), new.clone()];
    // Here at 06:00, half an hour too late.
    let before = "2026-08-04T05:59:59.999999Z";
    assert_eq!(only(&all, before), Some(0.0));
    assert_eq!(only(&all, "2026-08-04T06:00:00Z"), Some(1.0));
    // A picture cannot be here before it was finished.
    let mut wrong = new;
    wrong.available = Available::Simulated(at("2026-08-02T00:00:00Z"));
    let all = sights(&[old, wrong]);
    let known = |now| all.known(at(now)).len();
    assert_eq!(
        (known("2026-08-04T00:59:59Z"), known("2026-08-04T01:00:00Z")),
        (1, 2)
    );
}

#[test]
fn versions_are_settled_before_the_picture_is_used() {
    let first = sight("a_0", "2026-08-01T06:00:00Z", &[areas(900, 0)]);
    let mut second = first.clone();
    second.id = "a_1".to_owned();
    second.made_at = at("2026-08-02T00:00:00Z");
    second.available = Available::Simulated(at("2026-08-02T01:00:00Z"));
    second.cells = Some(vec![areas(0, 900)]);
    let all = [second.clone(), first.clone()];
    assert_eq!(only(&all, "2026-08-02T00:59:59Z"), Some(1.0));
    assert_eq!(only(&all, "2026-08-02T01:00:00Z"), Some(0.0));
    // The last one must not be used, the first one does not come back.
    second.cells = None;
    let all = [first.clone(), second.clone()];
    assert_eq!(only(&all, "2026-08-02T01:00:00Z"), None);
    // One that was made earlier and comes later changes nothing.
    second.made_at = at("2026-08-01T06:30:00Z");
    assert_eq!(only(&[first, second], "2026-08-02T01:00:00Z"), Some(1.0));
}

#[test]
fn of_equal_times_the_fuller_cell_counts_and_then_the_smaller_name() {
    let time = "2026-08-01T06:00:00Z";
    let [a, b, c] = [
        sight("a", time, &[areas(0, 100)]),
        sight("b", time, &[areas(200, 0)]),
        sight("c", time, &[areas(0, 200)]),
    ];
    for all in [[a.clone(), b.clone(), c.clone()], [c, b, a]] {
        assert_eq!(only(&all, "2026-08-02T06:00:00Z"), Some(1.0));
    }
}

#[test]
fn target_is_the_nearest_picture_whatever_it_shows() {
    let pick = |all: &[Sight]| {
        let all = sights(all);
        let known = all.known(at("2026-08-02T00:00:00Z"));
        nearest(&known, day("2026-08-01")).map(|one| one.id.clone())
    };
    let clear = [areas(900, 0)];
    let near = sight("near", "2026-08-01T05:57:00Z", &[areas(0, 0)]);
    let far = sight("far", "2026-08-01T06:07:00Z", &clear);
    // Clouds are no reason to take another one.
    assert_eq!(pick(&[far.clone(), near]), Some("near".to_owned()));
    let early = sight("z", "2026-08-01T05:53:00Z", &clear);
    assert_eq!(pick(&[far.clone(), early.clone()]), Some("z".to_owned()));
    let same = sight("y", "2026-08-01T05:53:00Z", &clear);
    assert_eq!(pick(&[early, same, far]), Some("y".to_owned()));
    let edge = |taken| pick(&[sight("edge", taken, &clear)]);
    assert!(edge("2026-08-01T05:45:00Z").is_some() && edge("2026-08-01T06:15:00Z").is_some());
    assert_eq!(edge("2026-08-01T05:44:59.999999Z"), None);
    assert_eq!(edge("2026-08-01T06:15:00.000001Z"), None);
}

#[test]
fn usual_share_is_of_the_sums_of_the_same_month_before_the_freeze() {
    let frozen = at("2026-01-01T00:00:00Z");
    let all = [
        sight("a", "2024-08-01T06:00:00Z", &[areas(900, 0), areas(0, 0)]),
        sight("b", "2025-08-31T06:00:00Z", &[areas(0, 100), areas(0, 0)]),
        // Another picture of the same date does not count twice.
        sight("c", "2025-08-31T06:07:00Z", &[areas(900, 0), areas(900, 0)]),
        sight("d", "2025-09-01T06:00:00Z", &[areas(0, 900), areas(0, 900)]),
        // Was not here before the freeze.
        sight("e", "2025-12-31T20:00:00Z", &[areas(900, 0), areas(900, 0)]),
    ];
    let mut late = sight("f", "2025-08-20T06:00:00Z", &[areas(0, 900), areas(0, 900)]);
    late.available = Available::Simulated(at("2026-01-01T00:00:01Z"));
    let mut all = all.to_vec();
    all.push(late);
    let season = Season::of(&sights(&all), frozen).unwrap();
    let august = day("2026-08-15");
    // 900 of 1000 square metres, not the mean of the two shares.
    assert_eq!(season.share(august, 0), Some(0.9));
    assert_eq!(season.share(august, 1), None);
    assert_eq!(
        (season.dates(august), season.dates(day("2026-12-01"))),
        (2, 0)
    );
    assert_eq!(season.share(day("2026-09-30"), 1), Some(0.0));
    assert_eq!(season.share(day("2026-12-01"), 0), None);
}

#[test]
fn errors_are_weighted_by_the_land_of_the_control() {
    let usual = |cell: usize| [Some(0.5), Some(0.0), None, Some(0.0)][cell];
    let last = [Some(1.0), None, Some(1.0), Some(1.0)];
    let seen = [areas(600, 0), areas(100, 100), areas(900, 0), areas(0, 0)];
    let found = judge(2, usual, &last, &seen).unwrap();
    // The third cell has no usual share, the last one shows nothing.
    assert_eq!(
        (found.days, found.common_m2, found.replaced),
        (2, 800, 0.25)
    );
    let expected = [
        (600.0 * 0.25 + 200.0 * 0.25) / 800.0,
        (200.0 * 0.25) / 800.0,
        (600.0 * 0.0625 + 200.0 * 0.25) / 800.0,
    ];
    assert_eq!(found.errors, expected);
    assert_eq!(judge(1, |_| None, &last, &seen), None);
    assert_eq!(judge(1, usual, &last, &[areas(0, 0)]), None);
}

#[test]
fn guess_is_made_half_an_hour_before_the_same_time() {
    let made = |days| guessed_at(day("2026-08-04"), days).unwrap();
    assert_eq!(made(1), at("2026-08-03T05:30:00Z"));
    assert_eq!(made(3), at("2026-08-01T05:30:00Z"));
}

fn tried(all: &[Sight]) -> Vec<Day> {
    let days = (at("2026-08-04T00:00:00Z"), at("2026-08-08T00:00:00Z"));
    let frozen = at("2026-01-01T00:00:00Z");
    compare(&sights(all), frozen, days, at("2026-08-09T00:00:00Z")).unwrap()
}

#[test]
fn every_day_has_one_outcome_and_the_same_control_for_all_guesses() {
    // A quarter of the land is just enough.
    let mut unusable = sight("d5", "2026-08-05T06:00:00Z", &[areas(900, 0)]);
    unusable.cells = None;
    let all = [
        sight("past", "2025-08-05T06:00:00Z", &[areas(0, 900)]),
        sight("d1", "2026-08-01T06:00:00Z", &[areas(900, 0)]),
        sight("d2", "2026-08-02T06:00:00Z", &[areas(0, 900)]),
        sight("d4", "2026-08-04T06:00:00Z", &[areas(225, 0)]),
        unusable,
        sight("d6", "2026-08-06T06:00:00Z", &[areas(224, 0)]),
        // A clear one an hour later does not stand in for the cloudy one.
        sight("d6-clear", "2026-08-06T07:00:00Z", &[areas(900, 0)]),
    ];
    let found = tried(&all);
    let names: Vec<_> = found.iter().map(|one| one.id.as_deref()).collect();
    assert_eq!(names, [Some("d4"), Some("d5"), Some("d6"), None, None]);
    let Outcome::Judged(trials) = &found[0].outcome else {
        panic!("{:?}", found[0]);
    };
    // On the 1st at 05:30 nothing was seen, on the 2nd the first one, on the 3rd the next.
    let errors = trials.map(|one| (one.days, one.replaced, one.errors));
    let bare = [1.0, 1.0, 1.0];
    assert_eq!(
        errors,
        [(1, 0.0, bare), (2, 0.0, [1.0, 0.0, 0.25]), (3, 1.0, bare)]
    );
    assert_eq!(found[1].outcome, Outcome::Unusable);
    assert_eq!(found[2].outcome, Outcome::Hidden);
    assert_eq!(found[3].outcome, Outcome::NoPicture);

    // What the control shows is not known to any guess: only the errors follow it.
    let mut other = all.clone();
    other[3].cells = Some(vec![areas(0, 225)]);
    let Outcome::Judged(trials) = &tried(&other)[0].outcome else {
        panic!("no trial");
    };
    assert_eq!(trials.map(|one| one.errors[1]), [0.0, 1.0, 0.0]);
    // Without the past there is no usual share, whatever was seen lately.
    assert_eq!(tried(&all[1..])[0].outcome, Outcome::NoSeason);
}

#[test]
fn wrong_plans_are_refused() {
    let one = sight("a", "2026-08-01T06:00:00Z", &[areas(900, 0)]);
    let mut real = one.clone();
    real.available = Available::Ready(at("2026-08-01T07:00:00Z"));
    let mixed = Sights::new(vec![one.clone(), real]);
    assert_eq!(mixed.unwrap_err(), SurfaceError::Mixed);
    let compared = |frozen| {
        let days = (at("2026-08-04T00:00:00Z"), at("2026-08-04T00:00:00Z"));
        compare(
            &sights(std::slice::from_ref(&one)),
            frozen,
            days,
            at("2026-08-09T00:00:00Z"),
        )
    };
    assert!(compared(at("2026-08-01T05:30:00Z")).is_ok());
    let late = at("2026-08-01T05:30:01Z");
    assert_eq!(compared(late).unwrap_err(), SurfaceError::LateFreeze(late));
}

fn map(name: &str) -> ClassMap {
    let codes = fs::read(format!("{PICTURES}{name}.scl8")).unwrap();
    ClassMap::new(CUT, codes).unwrap()
}

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
}

/// The cells that the pictures of the research cover, the area of the specification. Its
/// first one has the row and the column 34 here.
fn covered(cells: Vec<Areas>) -> Vec<Areas> {
    let old = 34..34 + 167;
    let cells = Grid::cells().zip(cells);
    cells
        .filter(|(cell, _)| old.contains(&cell.row()) && old.contains(&cell.col()))
        .map(|(_, areas)| areas)
        .collect()
}

/// S03: the centre and the area of a cell are different answers.
#[test]
fn centre_is_the_class_of_one_pixel() {
    let map = map("S2B_43TDH_20261230_0_L2A");
    let (centres, cells) = (covered(map.centres(grid())), covered(map.areas(grid())));
    let is_whole = |one: &Areas| one.classes.iter().filter(|area| **area > 0).eq([&900]);
    assert!(centres.iter().all(is_whole));
    // The pixel under the centre always touches the cell.
    for (centre, areas) in centres.iter().zip(&cells) {
        let class = centre.classes.iter().position(|area| *area > 0).unwrap();
        assert!(areas.classes[class] > 0);
    }
    assert_ne!(centres, cells);

    // The centre of the first cell is 26 m east and 30 m south of the corner of the cut,
    // so it is in the second pixel of the second row.
    let small = Frame {
        cols: 3,
        rows: 3,
        ..CUT
    };
    let mut codes = vec![5; 9];
    codes[4] = 11;
    let centres = covered(ClassMap::new(small, codes).unwrap().centres(grid()));
    assert_eq!(centres[0].snow_or_ice(), 900);
    // The next centre to the east is 56 m from the edge, in the third pixel.
    assert_eq!(centres[1].land(), 900);
    assert_eq!(centres[2].uncovered, 900);
}

struct Root(std::path::PathBuf);

impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// In the journal a picture is available when the server has it, not when the catalog does.
#[test]
fn journal_repeats_an_earlier_moment_with_its_versions() {
    let root = std::env::temp_dir().join(format!("ala-surface-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap();
    let root = Root(root);
    let mut journal = Scenes::open(&root.0, Mode::Shadow).unwrap();
    let taken = "2026-12-23T06:07:09Z";
    let scene = |id: &str, made: &str, here: &str| Scene {
        tile: "MGRS-43TDH".to_owned(),
        datatake: "GS2B_20261223".to_owned(),
        strip: None,
        id: id.to_owned(),
        platform: "sentinel-2b".to_owned(),
        baseline: "05.13".to_owned(),
        acquired_at: at(taken),
        generated_at: at(made),
        updated_at: at(made),
        uri: "https://example.org/SCL.tif".to_owned(),
        etag: None,
        frame: CUT,
        parser: "scl-1".to_owned(),
        first_seen: at(here),
        received_at: at(here),
        decoded_at: at(here),
        sha256: Sha256Digest::of(id.as_bytes()),
        rejection: None,
    };
    let versions = [
        scene("one", "2026-12-23T08:00:00Z", "2026-12-24T05:30:00Z"),
        scene("two", "2026-12-24T01:00:00Z", "2026-12-24T05:30:01Z"),
    ];
    for one in &versions {
        let now = one.received_at;
        journal.admit(Origin::Live, one, || Some(now)).unwrap();
    }
    let closed: UtcHour = "2026-12-24T06:00:00Z".parse().unwrap();
    let from = at("2026-12-01T00:00:00Z").second();
    assert!(journal.arrived(closed, from).is_err());
    journal.close(closed.checked_add(-1).unwrap()).unwrap();
    assert!(journal.arrived(closed, from).is_err());
    journal.close(closed).unwrap();
    let arrived = journal.arrived(closed, from).unwrap();
    assert_eq!(arrived.len(), 2);
    let sight = |one: ala::store::KnownScene| Sight {
        picture: one.scene.identity().1,
        id: one.scene.id,
        taken_at: one.scene.acquired_at,
        made_at: one.scene.generated_at,
        available: Available::Ready(one.ready_at),
        cells: Some(map("S2B_43TDH_20261223_0_L2A").areas(grid())),
    };
    let all = Sights::new(arrived.into_iter().map(sight).collect()).unwrap();
    let known = |now| {
        let known = all.known(at(now));
        known.iter().map(|one| one.id.as_str()).collect::<Vec<_>>()
    };
    assert_eq!(known("2026-12-24T05:29:59Z"), [""; 0]);
    assert_eq!(known("2026-12-24T05:30:00Z"), ["one"]);
    assert_eq!(known("2026-12-24T05:30:01Z"), ["two"]);
    // The last version is the only answer of the closed cutoff itself.
    assert_eq!(journal.known_at(closed, from).unwrap().len(), 1);
}
