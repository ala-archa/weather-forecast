//! The afternoon after a measured morning: J29 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use ala::core::{Afternoon, Loss, MEMBERS, Outing, Window, is_in_time, is_signal};
use ala::domain::{UtcOffset, UtcSecond};

mod archive;

use archive::Archive;

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

const CUT: f64 = 0.2;

/// Members with these gusts in the four blocks, the rest are like the last one.
fn outing(rows: &[[f64; 4]]) -> Outing {
    let last = rows.last().unwrap();
    let all = rows.iter().chain(std::iter::repeat(last));
    let rows = |count| vec![vec![0.0; count]; usize::from(MEMBERS)];
    Outing {
        window: Window::after("2026-11-16T12:00:00Z".parse().unwrap(), BISHKEK, 1, 6, 12).unwrap(),
        temperature: Ok(rows(5)),
        gust: Ok(all
            .take(usize::from(MEMBERS))
            .map(|row| row.to_vec())
            .collect()),
        water: Ok(rows(4)),
    }
}

fn assert_near(one: f64, other: f64) {
    assert!((one - other).abs() < 1e-12, "{one} {other}");
}

#[test]
fn members_with_the_same_morning_weigh_more() {
    // One strong afternoon after a morning of 10 m/s, 50 quiet ones after 14 m/s.
    let outing = outing(&[[4.0, 10.0, 0.0, 15.0], [14.0, 3.0, 14.9, 0.0]]);
    let of = |measured: &[f64], limit| {
        let measured: Vec<_> = measured.iter().copied().map(Some).collect();
        Afternoon::of(&outing, &measured, limit).unwrap()
    };
    let same = of(&[2.0, 10.0, 0.0, 1.0, 1.0, 1.0], 15.0);
    let other = 50.0 * (-2.0_f64).exp();
    assert_near(same.raw, 1.0 / 51.0);
    assert_near(same.weighted, 1.0 / (1.0 + other));
    assert_near(same.half, (same.raw + same.weighted) / 2.0);
    let squares = 1.0 + 50.0 * (-4.0_f64).exp();
    assert_near(same.effective, (1.0 + other).powi(2) / squares);
    // The first three hours are the first block alone: 4 and 14 m/s in the members.
    let early = of(&[1.0, 4.0, 1.0], 15.0);
    assert_near(early.weighted, 1.0 / (1.0 + 50.0 * (-12.5_f64).exp()));
    // Halfway between them nothing is told apart.
    let equal = of(&[9.0, 9.0, 9.0], 15.0);
    assert_near(equal.weighted, equal.raw);
    assert_near(equal.effective, 51.0);
    // The limit itself is an event, the gusts of the morning are none.
    assert_near(of(&[9.0; 3], 14.9).raw, 1.0);
    assert_near(of(&[9.0; 3], 14.95).raw, 1.0 / 51.0);
}

#[test]
fn far_morning_leaves_the_nearest_members() {
    let outing = outing(&[[20.0, 0.0, 16.0, 0.0], [10.0, 0.0, 0.0, 0.0]]);
    let found = Afternoon::of(&outing, &[Some(500.0); 3], 15.0).unwrap();
    assert_near(found.weighted, 1.0);
    assert_near(found.effective, 1.0);
}

#[test]
fn j29_no_whole_morning_no_correction() {
    let good = outing(&[[5.0; 4]]);
    let of = |outing: &Outing, measured: &[Option<f64>]| Afternoon::of(outing, measured, 15.0);
    assert!(of(&good, &[Some(5.0); 3]).is_some() && of(&good, &[Some(5.0); 6]).is_some());
    for place in 0..3 {
        for wrong in [None, Some(f64::NAN), Some(-1.0), Some(f64::INFINITY)] {
            let mut measured = [Some(5.0); 3];
            measured[place] = wrong;
            assert_eq!(of(&good, &measured), None);
        }
    }
    for hours in [0, 1, 4, 9, 12] {
        assert_eq!(of(&good, &vec![Some(5.0); hours]), None, "{hours}");
    }
    // What is left of six hours is not a morning of three.
    let half_lost = [Some(5.0), None, Some(5.0), None, Some(5.0), None];
    assert_eq!(of(&good, &half_lost), None);
    let mut lost = good.clone();
    lost.gust = Err(Vec::<Loss<_>>::new());
    assert_eq!(of(&lost, &[Some(5.0); 3]), None);
}

#[test]
fn six_hours_are_ready_only_after_the_noon() {
    let noon: UtcSecond = "2026-12-06T06:00:00Z".parse().unwrap();
    // The hour is taken as closed a quarter after its end.
    let ready = |hours: i64| noon.checked_add((hours - 6) * 3600 + 900).unwrap().into();
    assert!(is_in_time(ready(3), noon));
    assert!(!is_in_time(ready(6), noon));
    assert!(!is_in_time(noon.into(), noon));
}

/// Hits, false alarms, lost and new hits of the days with a whole afternoon, and the Brier
/// score. Raw, weighted, half.
type Score = [([usize; 4], f64); 3];

fn score(archive: &Archive, hours: usize, limit: f64, first: &str) -> (usize, Score) {
    let mut score: Score = Default::default();
    let mut days = 0;
    for (date, day) in archive
        .days
        .iter()
        .filter(|(date, _)| date.as_str() >= first)
    {
        let outing = &archive.outings[&(date.clone(), 1)];
        let found = Afternoon::of(outing, &day.gust[..hours], limit);
        let whole: Option<Vec<f64>> = day.gust[6..].iter().copied().collect();
        let (Some(found), Some(whole)) = (found, whole) else {
            continue;
        };
        days += 1;
        let is_met = whole.iter().any(|gust| *gust >= limit);
        let was_named = is_signal(found.raw, CUT).unwrap();
        let ways = [found.raw, found.weighted, found.half];
        for ((counts, sum), share) in score.iter_mut().zip(ways) {
            let is_named = is_signal(share, CUT).unwrap();
            let tests = [
                is_met && is_named,
                !is_met && is_named,
                is_met && was_named && !is_named,
                is_met && !was_named && is_named,
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += usize::from(test);
            }
            *sum += (share - f64::from(u8::from(is_met))).powi(2);
        }
    }
    (days, score.map(|(counts, sum)| (counts, sum / days as f64)))
}

/// `wind/return_scores.csv` of the research, it begins in October.
#[test]
fn j29_afternoons_of_the_archive() {
    let archive = Archive::read();
    for (hours, limit, days, expected) in [
        (
            3,
            12.0,
            84,
            [
                ([24, 11, 0, 0], 0.144_070_046),
                ([25, 13, 1, 2], 0.127_163_521),
                ([24, 10, 0, 0], 0.133_381_480),
            ],
        ),
        (
            3,
            15.0,
            84,
            [
                ([8, 11, 0, 0], 0.078_445_104),
                ([9, 7, 0, 1], 0.075_089_506),
                ([8, 11, 0, 0], 0.072_344_431),
            ],
        ),
        (
            3,
            18.0,
            84,
            [
                ([3, 8, 0, 0], 0.021_983_303),
                ([2, 7, 1, 0], 0.028_839_551),
                ([2, 9, 1, 0], 0.021_885_056),
            ],
        ),
        (
            6,
            12.0,
            82,
            [
                ([24, 11, 0, 0], 0.147_508_932),
                ([24, 10, 1, 1], 0.134_969_777),
                ([24, 9, 1, 1], 0.138_778_323),
            ],
        ),
        (
            6,
            15.0,
            82,
            [
                ([8, 11, 0, 0], 0.080_358_399),
                ([9, 9, 0, 1], 0.086_779_575),
                ([9, 11, 0, 1], 0.079_870_377),
            ],
        ),
        (
            6,
            18.0,
            82,
            [
                ([3, 8, 0, 0], 0.022_519_481),
                ([3, 5, 0, 0], 0.022_860_400),
                ([3, 8, 0, 0], 0.019_438_299),
            ],
        ),
    ] {
        let (count, found) = score(&archive, hours, limit, "2026-10-01");
        assert_eq!(count, days);
        for ((counts, brier), (known, known_brier)) in found.into_iter().zip(expected) {
            assert_eq!(counts, known, "{hours} {limit}");
            assert!((brier - known_brier).abs() < 1e-8, "{hours} {limit}");
        }
    }
    // The whole series, counted apart from this code.
    let (days, found) = score(&archive, 3, 18.0, "2026-08-22");
    let losses = found.map(|(counts, _)| counts[2]);
    assert_eq!((days, losses), (124, [0, 1, 1]));
}

/// A quiet morning takes the signal back on the day of a gust above 18 m/s.
#[test]
fn j29_quiet_morning_hides_the_gust() {
    let archive = Archive::read();
    let date = "2026-12-06".to_owned();
    let day = &archive.days[&date];
    let outing = &archive.outings[&(date, 1)];
    let of = |hours: usize| Afternoon::of(outing, &day.gust[..hours], 18.0).unwrap();
    assert!(day.gust[6..].iter().flatten().any(|gust| *gust >= 18.0));
    let early = of(3);
    let near = |one: f64, other: f64| (one - other).abs() < 5e-5;
    assert!(near(early.raw, 0.3137) && near(early.weighted, 0.0821) && near(early.half, 0.1979));
    assert!((early.effective - 35.982).abs() < 5e-4);
    let named = [early.raw, early.weighted, early.half].map(|share| is_signal(share, CUT));
    assert_eq!(named, [Some(true), Some(false), Some(false)]);
    // Six hours would keep it, but they are over when the afternoon has begun.
    assert_eq!(is_signal(of(6).weighted, CUT), Some(true));
}
