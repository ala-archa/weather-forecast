//! Choice of a date and its review on the second evening: J16 of the addendum about
//! weather windows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use ala::core::{
    Chances, Review, SimpleScores, choose_by_score, choose_date, is_refused, review, saved_outings,
};

mod archive;

use archive::{Archive, Factors, Forecast, Key, LIMITS, date_after, has, table};

const MARGIN: f64 = 0.1;

fn all(shares: [f64; 3]) -> [Option<f64>; 3] {
    shares.map(Some)
}

#[test]
fn j16_first_date_stays_until_the_margin() {
    for (shares, expected) in [
        ([0.3, 0.2, 0.2], 1),
        ([0.3, 0.200_01, 0.25], 0),
        ([0.4, 0.4, 0.4], 0),
        ([0.3, 0.25, 0.1], 2),
        // The difference is below 0.1 by the rounding only.
        ([0.4, 0.5, 0.3], 2),
        ([0.4, 0.3 + 1e-9, 1.0], 0),
        ([0.5, 0.2 + 1e-14, 0.2], 1),
        ([0.5, 0.2 + 1e-9, 0.2], 2),
        ([0.0, 1.0, 1.0], 0),
    ] {
        assert_eq!(
            choose_date(all(shares), MARGIN),
            Some(expected),
            "{shares:?}"
        );
    }
    assert_eq!(choose_date(all([0.3, 0.299, 0.4]), 0.0), Some(1));
    assert_eq!(choose_date(all([0.3, 0.3, 0.3]), 0.0), Some(0));
    for place in 0..3 {
        for wrong in [None, Some(f64::NAN), Some(-0.01), Some(1.01)] {
            let mut shares = all([0.9, 0.5, 0.1]);
            shares[place] = wrong;
            assert_eq!(choose_date(shares, MARGIN), None);
            assert_eq!(is_refused(shares, 0.2), None);
        }
    }
    for wrong in [f64::NAN, -0.1, 1.5] {
        assert_eq!(choose_date(all([0.9, 0.5, 0.1]), wrong), None);
        assert_eq!(is_refused(all([0.9, 0.5, 0.1]), wrong), None);
    }
}

#[test]
fn j16_refusal_does_not_depend_on_the_margin() {
    let equal = all([0.4; 3]);
    assert_eq!(
        (choose_date(equal, MARGIN), is_refused(equal, 0.2)),
        (Some(0), Some(true))
    );
    // The second date is within the limit although the choice stays with the first one.
    let near = all([0.25, 0.2, 0.9]);
    assert_eq!(
        (choose_date(near, MARGIN), is_refused(near, 0.2)),
        (Some(0), Some(false))
    );
    assert_eq!(
        is_refused(all([0.9, 0.200_000_000_000_000_1, 0.9]), 0.2),
        Some(false)
    );
    assert_eq!(is_refused(all([0.9, 0.2 + 1e-9, 0.9]), 0.2), Some(true));
}

#[test]
fn scores_above_one_are_compared_as_they_are() {
    let scores = all([2.4, 2.35, 2.3]);
    assert_eq!(choose_by_score(scores, MARGIN), Some(2));
    assert_eq!(choose_by_score(all([2.4, 2.35, 2.31]), MARGIN), Some(0));
    assert_eq!(choose_date(scores, MARGIN), None);
    assert_eq!(choose_by_score([Some(1.0), None, Some(0.0)], MARGIN), None);
}

#[test]
fn review_compares_the_new_shares_only() {
    let fresh = |second, third| [Some(second), Some(third)];
    for (chosen, shares, margin, expected) in [
        (None, fresh(0.0, 1.0), MARGIN, Review::NotNeeded),
        (Some(0), fresh(0.0, 1.0), MARGIN, Review::NotNeeded),
        (Some(1), fresh(0.5, 0.4), MARGIN, Review::Compared(2)),
        (Some(1), fresh(0.5, 0.41), MARGIN, Review::Compared(1)),
        (Some(1), fresh(0.5, 0.41), 0.0, Review::Compared(2)),
        (Some(2), fresh(0.4, 0.5), MARGIN, Review::Compared(1)),
        (Some(2), fresh(0.5, 0.4), MARGIN, Review::Compared(2)),
        // Of two equal ones the earlier.
        (Some(2), fresh(0.5, 0.5), 0.0, Review::Compared(1)),
        (Some(2), fresh(0.5, 0.5), MARGIN, Review::Compared(2)),
        (Some(1), [None, Some(0.0)], MARGIN, Review::Unavailable(1)),
        (Some(2), [Some(0.0), None], MARGIN, Review::Unavailable(2)),
        (
            Some(2),
            fresh(0.0, f64::NAN),
            MARGIN,
            Review::Unavailable(2),
        ),
        (Some(2), fresh(0.0, 1.1), MARGIN, Review::Unavailable(2)),
    ] {
        assert_eq!(
            review(chosen, shares, margin),
            expected,
            "{chosen:?} {shares:?}"
        );
    }
}

#[test]
fn j16_unknown_truth_of_a_common_date_cancels_out() {
    assert_eq!(saved_outings([([1, 1], None)]), (0, 0));
    assert_eq!(saved_outings([([1, 0], None)]), (0, 1));
    assert_eq!(saved_outings([([0, 2], None)]), (-2, 0));
    let dates = [
        ([3, 1], Some(true)),
        ([0, 2], Some(false)),
        ([0, 1], Some(true)),
        ([1, 0], None),
    ];
    assert_eq!(saved_outings(dates), (1, 2));
}

/// Shares and measurements of the three dates after every evening, two last ones have no
/// third date.
struct Plans<'a> {
    archive: &'a Archive,
    forecasts: &'a BTreeMap<Key, Forecast>,
    evenings: Vec<String>,
    is_region: bool,
}

impl<'a> Plans<'a> {
    fn new(archive: &'a Archive, forecasts: &'a BTreeMap<Key, Forecast>, is_region: bool) -> Self {
        let first = archive.days.keys().map(|date| date_after(date, -1));
        let evenings = first.filter(|evening| {
            let mut dates = (1..=3).map(|days| date_after(evening, days));
            dates.all(|date| archive.days.contains_key(&date))
        });
        Self {
            archive,
            forecasts,
            evenings: evenings.collect(),
            is_region,
        }
    }

    fn day(&self, evening: &str, place: usize) -> &archive::Day {
        &self.archive.days[&date_after(evening, place as i64 + 1)]
    }

    fn truth(&self, evening: &str, place: usize) -> Option<bool> {
        let day = self.day(evening, place);
        if self.is_region {
            day.region()
        } else {
            day.local()
        }
    }

    fn is_full(&self, evening: &str) -> bool {
        (0..3).all(|place| {
            let day = self.day(evening, place);
            if self.is_region {
                day.is_region_full()
            } else {
                day.is_local_full()
            }
        })
    }

    fn scores(&self, evening: &str, score: impl Fn(&Key) -> f64) -> [Option<f64>; 3] {
        [1, 2, 3].map(|days| Some(score(&(date_after(evening, i64::from(days)), days))))
    }

    fn share(&self, key: &Key) -> f64 {
        let forecast = &self.forecasts[key];
        if self.is_region {
            forecast.any()
        } else {
            forecast.local()
        }
    }

    fn shares(&self, evening: &str) -> [Option<f64>; 3] {
        self.scores(evening, |key| self.share(key))
    }

    /// Bad outings of the full plans.
    fn count_bad(&self, choices: &[usize]) -> usize {
        let plans = self.evenings.iter().zip(choices);
        plans
            .filter(|(evening, place)| {
                self.is_full(evening) && self.truth(evening, **place) == Some(true)
            })
            .count()
    }
}

/// Numbers of a row under these names.
fn numbers<const N: usize>(row: &archive::Row, names: [&str; N]) -> [i64; N] {
    names.map(|name| row[name].parse::<f64>().unwrap() as i64)
}

#[test]
fn j16_choices_of_the_archive() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let (mut agreed, mut partial) = (0, 0);
    let (expected, details) = (table("uncertain.csv"), table("partial.csv"));
    for is_region in [false, true] {
        let plans = Plans::new(&archive, &forecasts, is_region);
        assert_eq!(plans.evenings.len(), 128);
        let scope = if is_region { "regional" } else { "local" };
        for row in expected.iter().filter(|row| row["scope"] == scope) {
            let choose = |evening: &String| match row["policy"].as_str() {
                "d1" => 0,
                "best" => choose_date(plans.shares(evening), 0.0).unwrap(),
                "wind" => {
                    let wind = plans.scores(evening, |key| forecasts[key].factors()[0]);
                    choose_date(wind, 0.0).unwrap()
                }
                policy => {
                    let margin: f64 = policy.strip_prefix("margin").unwrap().parse().unwrap();
                    choose_date(plans.shares(evening), margin / 100.0).unwrap()
                }
            };
            let choices: Vec<_> = plans.evenings.iter().map(choose).collect();
            let mut dates: BTreeMap<String, ([u32; 2], Option<bool>)> = BTreeMap::new();
            // Moved, better, worse, not known, and the full ones: all, bad before, moved.
            let mut counts = [0; 7];
            let mut full_dates = std::collections::BTreeSet::new();
            for (evening, &place) in plans.evenings.iter().zip(&choices) {
                for (column, place) in [0, place].into_iter().enumerate() {
                    let date = date_after(evening, place as i64 + 1);
                    let truth = plans.truth(evening, place);
                    dates.entry(date).or_insert(([0; 2], truth)).0[column] += 1;
                }
                let truth = (plans.truth(evening, 0), plans.truth(evening, place));
                let is_moved = place > 0;
                let is_full = plans.is_full(evening);
                if is_full {
                    full_dates.insert(date_after(evening, place as i64 + 1));
                }
                let tests = [
                    is_moved,
                    truth == (Some(true), Some(false)),
                    truth == (Some(false), Some(true)),
                    is_moved && (truth.0.is_none() || truth.1.is_none()),
                    is_full,
                    is_full && truth.0 == Some(true),
                    is_full && is_moved,
                ];
                for (count, test) in counts.iter_mut().zip(tests) {
                    *count += i64::from(test);
                }
            }
            let names = [
                "moved",
                "known_win",
                "known_loss",
                "unknown_change",
                "common",
                "start1",
                "moved_common",
            ];
            let (lower, upper) = saved_outings(dates.into_values());
            let last = [
                lower,
                upper,
                plans.count_bad(&choices) as i64,
                full_dates.len() as i64,
            ];
            let is_same = numbers(row, names) == counts
                && numbers(row, ["lower", "upper", "final", "identical"]) == last;
            agreed += usize::from(is_same);
        }

        for row in details.iter().filter(|row| row["scope"] == scope) {
            let evening = &row["init"];
            let shares = plans.shares(evening);
            let place = choose_date(shares, MARGIN).unwrap();
            let truth = |place| match plans.truth(evening, place) {
                Some(is_bad) => f64::from(u8::from(is_bad)),
                None => -1.0,
            };
            let is_same = has(row, "which", place as f64 + 1.0)
                && row["complete"]
                    == if plans.is_full(evening) {
                        "True"
                    } else {
                        "False"
                    }
                && has(row, "base", truth(0))
                && has(row, "new", truth(place))
                && has(row, "q0", shares[0].unwrap())
                && has(row, "q1", shares[place].unwrap());
            partial += usize::from(is_same);
        }
    }
    assert_eq!((agreed, partial), (16, 256));
}

/// Factors that the chosen date has and the first one has not, and the other way.
fn change(first: Factors, chosen: Factors) -> [usize; 2] {
    let count = |one: Factors, other: Factors| {
        let pairs = one.into_iter().zip(other);
        pairs
            .filter(|pair| *pair == (Some(true), Some(false)))
            .count()
    };
    [count(chosen, first), count(first, chosen)]
}

/// Every rule on the same plans with all measurements. The numbers are those of
/// `trip/alternatives.csv` of the research.
#[test]
fn j16_rules_on_the_same_plans() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let plans = Plans::new(&archive, &forecasts, true);
    let evenings: Vec<_> = plans
        .evenings
        .iter()
        .filter(|one| plans.is_full(one))
        .collect();
    let count = |choose: &dyn Fn(&String) -> usize| {
        let mut counts = [0; 10];
        for evening in &evenings {
            let place = choose(evening);
            let factors = plans.day(evening, place).factors();
            let first = plans.day(evening, 0).factors();
            let met = |factors: Factors| factors.iter().filter(|one| **one == Some(true)).count();
            let [added, removed] = change(first, factors);
            let tests = [
                place > 0,
                met(factors) > 0,
                met(first) > 0 && met(factors) == 0,
                met(first) == 0 && met(factors) > 0,
                factors[0] == Some(true),
                factors[1] == Some(true),
                factors[2] == Some(true),
                met(factors) > 1,
                added > 0,
                added > 0 && added == removed,
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += usize::from(test);
            }
        }
        counts
    };
    let least = |score: &dyn Fn(&Key) -> f64| {
        count(&|evening| choose_by_score(plans.scores(evening, score), 0.0).unwrap())
    };
    let simple = |key: &Key| SimpleScores::of(&archive.outings[key]);
    let corrected = |key: &Key| forecasts[key].chances.any.unwrap().share();
    assert_eq!(evenings.len(), 86);
    let found = [
        count(&|_| 0),
        least(&|key| simple(key).gust.unwrap()),
        least(&|key| simple(key).cold.unwrap()),
        least(&|key| simple(key).water.unwrap()),
        least(&|key| {
            Chances::of(&archive.outings[key], LIMITS)
                .any
                .unwrap()
                .share()
        }),
        least(&corrected),
        least(&|key| plans.share(key)),
        count(&|evening| choose_date(plans.shares(evening), MARGIN).unwrap()),
    ];
    let expected = [
        [0, 31, 0, 0, 16, 9, 11, 5, 0],
        [51, 26, 12, 7, 6, 13, 12, 5, 13],
        [52, 34, 7, 10, 18, 5, 13, 2, 11],
        [57, 28, 9, 6, 16, 13, 3, 3, 12],
        [46, 24, 11, 4, 15, 8, 6, 5, 6],
        [54, 21, 14, 4, 10, 9, 6, 4, 10],
        [53, 19, 15, 3, 9, 8, 7, 5, 8],
        [39, 17, 14, 0, 8, 8, 6, 5, 5],
    ];
    assert_eq!(
        found.map(|counts| counts[..9].to_vec()),
        expected.map(|one| one.to_vec())
    );
    // As many factors, but other ones. These are not in the table of the research.
    assert_eq!(found.map(|counts| counts[9]), [0, 2, 1, 2, 1, 2, 2, 2]);

    // By the day of the year of the evening: phases of the calendar three days long.
    let phase = |evening: &String| {
        let start = archive::midnight("2026-01-01").unix();
        ((archive::midnight(evening).unix() - start) / 86_400 + 1).rem_euclid(3) as usize
    };
    let mut phases = [[0; 4]; 3];
    for evening in &evenings {
        let place = choose_date(plans.shares(evening), MARGIN).unwrap();
        let is_bad = |place| u32::from(plans.truth(evening, place).unwrap());
        let ours = &mut phases[phase(evening)];
        for (count, one) in ours
            .iter_mut()
            .zip([1, u32::from(place > 0), is_bad(0), is_bad(place)])
        {
            *count += one;
        }
    }
    assert_eq!(phases, [[29, 13, 11, 6], [29, 10, 9, 5], [28, 16, 11, 6]]);
}

/// The score with a weight of two factors, `penalty.csv`.
#[test]
fn several_factors_can_cost_more() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let plans = Plans::new(&archive, &forecasts, true);
    let evenings: Vec<_> = plans
        .evenings
        .iter()
        .filter(|one| plans.is_full(one))
        .collect();
    let expected = table("penalty.csv");
    let agreed = expected.iter().filter(|row| {
        let number = |name: &str| row[name].parse::<f64>().unwrap();
        let score = |key: &Key| {
            let forecast = &forecasts[key];
            forecast.any() + number("weight") * forecast.region.two.unwrap()
        };
        let (mut counts, mut several) = ([0; 6], std::collections::BTreeSet::new());
        for evening in &evenings {
            let place = choose_by_score(plans.scores(evening, score), number("margin")).unwrap();
            let factors = plans
                .day(evening, place)
                .factors()
                .map(|one| one == Some(true));
            let met = factors.iter().filter(|one| **one).count();
            if met > 1 {
                several.insert(date_after(evening, place as i64 + 1));
            }
            let tests = [
                place > 0,
                met > 0,
                met > 1,
                factors[0],
                factors[1],
                factors[2],
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += i64::from(test);
            }
        }
        numbers(row, ["moved", "events", "several", "W", "C", "R"]) == counts
            && numbers(row, ["n", "distinct_several"]) == [86, several.len() as i64]
    });
    assert_eq!((agreed.count(), expected.len()), (12, 12));
}

/// `trip/skip.csv` of the research: chosen, bad ones of them, refused, refused although a
/// date without any event was there.
#[test]
fn j16_refusals_of_the_archive() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let counts =
        [(true, 0.2), (false, 0.2), (true, 0.15), (true, 1.0)].map(|(is_region, limit)| {
            let plans = Plans::new(&archive, &forecasts, is_region);
            let mut counts = [0; 4];
            for evening in plans.evenings.iter().filter(|one| plans.is_full(one)) {
                let shares = plans.shares(evening);
                let place = choose_date(shares, 0.0).unwrap();
                let is_refused = is_refused(shares, limit).unwrap();
                let is_quiet = (0..3).any(|place| plans.truth(evening, place) == Some(false));
                let tests = [
                    !is_refused,
                    !is_refused && plans.truth(evening, place) == Some(true),
                    is_refused,
                    is_refused && is_quiet,
                ];
                for (count, test) in counts.iter_mut().zip(tests) {
                    *count += usize::from(test);
                }
            }
            counts
        });
    assert_eq!(
        counts,
        [
            [43, 2, 43, 32],
            [76, 11, 29, 10],
            [28, 1, 58, 47],
            [86, 19, 0, 0]
        ]
    );
}

/// `trip/update.csv` of the research: kept dates, the new least one, and the least one
/// with the margin.
#[test]
fn j16_second_evening_of_the_archive() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let found = [false, true].map(|is_region| {
        let plans = Plans::new(&archive, &forecasts, is_region);
        let first = |evening: &String| choose_date(plans.shares(evening), MARGIN).unwrap();
        let fresh = |evening: &str| {
            [1, 2].map(|days| Some(plans.share(&(date_after(evening, i64::from(days) + 1), days))))
        };
        let bad = |margin: Option<f64>| {
            let (mut later, mut changed) = (0, 0);
            let choose = |evening: &String| {
                let chosen = first(evening);
                let place = match margin.map(|margin| review(Some(chosen), fresh(evening), margin))
                {
                    Some(Review::Compared(place)) => place,
                    Some(Review::Unavailable(_)) => panic!("no shares on the second evening"),
                    None | Some(Review::NotNeeded) => chosen,
                };
                if plans.is_full(evening) {
                    later += usize::from(chosen > 0);
                    changed += usize::from(place != chosen);
                }
                place
            };
            let choices: Vec<_> = plans.evenings.iter().map(choose).collect();
            [later, changed, plans.count_bad(&choices)]
        };
        [bad(None), bad(Some(0.0)), bad(Some(MARGIN))]
    });
    let local = [[29, 0, 35], [29, 2, 35], [29, 0, 35]];
    assert_eq!(found, [local, [[39, 0, 17], [39, 3, 17], [39, 2, 17]]]);

    // The same two dates by the shares of the first evening and of the second one.
    let plans = Plans::new(&archive, &forecasts, false);
    let evening = "2026-10-23";
    let votes = |share: Option<f64>| (share.unwrap() * 51.0).round() as u32;
    assert_eq!(plans.shares(evening).map(votes), [51, 29, 16]);
    let fresh =
        [1, 2].map(|days| Some(plans.share(&(date_after(evening, i64::from(days) + 1), days))));
    assert_eq!(fresh.map(votes), [7, 10]);
    assert_eq!(review(Some(2), fresh, MARGIN), Review::Compared(2));
    assert_eq!(review(Some(2), fresh, 0.0), Review::Compared(1));
}

/// A date without cold, but with a gust.
#[test]
fn j16_cold_gives_way_to_a_gust() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let plans = Plans::new(&archive, &forecasts, true);
    let evening = "2026-11-16";
    let place = choose_date(plans.shares(evening), MARGIN).unwrap();
    assert_eq!(date_after(evening, place as i64 + 1), "2026-11-19");
    let of = |place| plans.day(evening, place).factors();
    assert_eq!(of(0), [Some(false), Some(true), Some(false)]);
    assert_eq!(of(place), [Some(true), Some(false), Some(false)]);
    assert_eq!(change(of(0), of(place)), [1, 1]);
}
