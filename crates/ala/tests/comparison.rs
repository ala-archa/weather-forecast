//! J21: what a report may conclude about a candidate. The numbers of the archive were
//! counted by another program.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use ala::core::{
    Brier, Conclusion, DayCase, DayCases, Episode, EpisodeMisses, EpisodeScore, HitChange,
    MAIN_CUT, SampleKind, Shortage, Signals, Trial, Verdict, Violation, bins, day_pairs, episodes,
    found_at_quota, judge,
};
use ala::domain::{UtcHour, UtcOffset};

mod archive;

use archive::{Archive, is_near, midnight, table};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

/// The first of December and the days after it.
fn day(number: i64) -> UtcHour {
    let first: UtcHour = "2026-12-01T00:00:00Z".parse().unwrap();
    first.checked_add(number * 24).unwrap()
}

fn case(candidate: f64, control: f64, truth: Option<bool>) -> DayCase {
    DayCase {
        candidate: Some(candidate),
        control: Some(control),
        truth,
        is_full: truth.is_some(),
    }
}

/// Every second day is bad, and the candidate always knows it better.
fn good(days: i64) -> DayCases {
    let of = |number: i64| {
        let truth = number % 2 == 1;
        let (candidate, control) = if truth { (0.9, 0.7) } else { (0.1, 0.3) };
        (day(number), case(candidate, control, Some(truth)))
    };
    (0..days).map(of).collect()
}

struct Cases {
    is_registered: bool,
    main: DayCases,
    wind: DayCases,
    cold: DayCases,
    later: [DayCases; 2],
}

impl Cases {
    fn good(days: i64) -> Self {
        Self {
            is_registered: true,
            main: good(days),
            wind: good(days),
            cold: good(days),
            later: [good(days), good(days)],
        }
    }

    fn judge(&self) -> Verdict {
        let [second, third] = &self.later;
        judge(&Trial {
            is_registered: self.is_registered,
            main: &self.main,
            wind: &self.wind,
            cold: &self.cold,
            later: [second, third],
            local: BISHKEK,
        })
    }
}

fn names<T: Copy>(found: &[(&'static str, T)]) -> Vec<&'static str> {
    found.iter().map(|(name, _)| *name).collect()
}

#[test]
fn j21_only_a_complete_trial_gives_a_reason_to_look() {
    let verdict = Cases::good(61).judge();
    assert_eq!(
        (verdict.shortages(), verdict.violations()),
        (&[][..], &[][..])
    );
    assert_eq!(verdict.conclusion(), Conclusion::LookSeparately);
    // Always 0.01 instead of 0.09.
    let (low, high) = verdict.interval().unwrap();
    assert!((low + 0.08).abs() < 1e-12 && (high + 0.08).abs() < 1e-12);
    // The day after the twelfth block joins it.
    assert_eq!(verdict.blocks(), 12);

    // Without the registration the same numbers say nothing.
    let verdict = Cases {
        is_registered: false,
        ..Cases::good(61)
    };
    let verdict = verdict.judge();
    assert_eq!(verdict.shortages(), [("trial", Shortage::NotRegistered)]);
    assert_eq!(verdict.conclusion(), Conclusion::NotEnough);

    // One day less leaves the last episode without its end.
    let verdict = Cases::good(60).judge();
    let expected = ["main", "wind", "cold", "second_day", "third_day", "winter"];
    let expected = expected.map(|name| (name, Shortage::Episodes(29)));
    assert_eq!(verdict.shortages(), expected);
    assert_eq!(verdict.conclusion(), Conclusion::NotEnough);
}

#[test]
fn j21_any_part_that_is_too_short_is_enough_to_wait() {
    let short = good(59);
    let mut cases = Cases::good(61);
    cases.later[1] = short.clone();
    let verdict = cases.judge();
    assert_eq!(names(verdict.shortages()), ["third_day"]);
    let cases = Cases {
        cold: short,
        ..Cases::good(61)
    };
    assert_eq!(names(cases.judge().shortages()), ["cold"]);
    // Winter ends on the ninetieth day. Ten days of spring are not a season, and the
    // winter does not lend it its episodes.
    let verdict = Cases {
        main: good(100),
        ..Cases::good(61)
    };
    let expected = [
        ("spring", Shortage::Days(10)),
        ("spring", Shortage::Episodes(4)),
    ];
    assert_eq!(verdict.judge().shortages(), expected);
    // Thirty days are enough, but three of them in a row are one weather.
    let days = |main: &DayCases| {
        let cases = Cases {
            main: main.clone(),
            ..Cases::good(61)
        };
        let verdict = cases.judge();
        let shortages = verdict.shortages().iter();
        let of_main = shortages.filter(|one| one.0 == "main").map(|one| one.1);
        of_main.collect::<Vec<_>>()
    };
    let mut main = good(30);
    assert_eq!(days(&main), [Shortage::Episodes(14)]);
    main.insert(day(2), case(0.9, 0.7, Some(true)));
    let expected = [Shortage::Days(28), Shortage::Episodes(13)];
    assert_eq!(days(&main), expected);
    // Nothing at all is not a success.
    let verdict = Cases::good(0).judge();
    assert_eq!(verdict.conclusion(), Conclusion::NotEnough);
    assert_eq!((verdict.blocks(), verdict.interval()), (0, None));
}

/// The error is much smaller, but an event has no signal any more.
#[test]
fn j21_smaller_error_does_not_pay_for_a_missed_event() {
    let mut cases = Cases::good(61);
    cases.main.insert(day(7), case(0.1, 0.7, Some(true)));
    let verdict = cases.judge();
    let brier = Brier::of(&day_pairs(SampleKind::Service, &cases.main)).unwrap();
    assert!(brier.gain().unwrap() > 0.7);
    assert_eq!(verdict.conclusion(), Conclusion::KeepControl);
    let of_main = verdict.violations().iter().filter(|one| one.0 == "main");
    let expected = [
        Violation::MoreMisses,
        Violation::LossPossible,
        Violation::MoreMissedStarts,
        Violation::MoreMissedEpisodes,
    ];
    assert_eq!(of_main.map(|one| one.1).collect::<Vec<_>>(), expected);

    // The same for a factor alone, and for the start of an episode that is found later.
    let mut cases = Cases::good(63);
    cases.wind.insert(day(8), case(0.9, 0.9, Some(true)));
    cases.wind.insert(day(7), case(0.1, 0.7, Some(true)));
    let verdict = cases.judge();
    assert_eq!(verdict.conclusion(), Conclusion::KeepControl);
    let expected = [
        ("wind", Violation::MoreMisses),
        ("wind", Violation::LossPossible),
        ("wind", Violation::MoreMissedStarts),
    ];
    assert_eq!(verdict.violations(), expected);
}

#[test]
fn j21_loss_on_a_day_with_gaps_has_to_be_excluded() {
    let mut cases = Cases::good(67);
    cases.main.insert(day(66), case(0.1, 0.7, None));
    let verdict = cases.judge();
    assert_eq!(verdict.shortages(), []);
    let expected = [
        ("main", Violation::LossPossible),
        ("winter", Violation::LossPossible),
    ];
    assert_eq!(verdict.violations(), expected);
    assert_eq!(verdict.conclusion(), Conclusion::KeepControl);
    // A signal more on such a day loses nothing.
    cases.main.insert(day(66), case(0.7, 0.1, None));
    assert_eq!(cases.judge().conclusion(), Conclusion::LookSeparately);
}

#[test]
fn j21_gain_has_to_be_large_and_proven() {
    // Errors of 0.09 and 0.0889: 1.2 % less on every day.
    let share = |miss: f64, truth: bool| if truth { 1.0 - miss } else { miss };
    let of = |miss: fn(i64) -> f64, control: f64| -> Cases {
        let main = (0..61).map(|number| {
            let truth = number % 2 == 1;
            let shares = (share(miss(number), truth), share(control, truth));
            (day(number), case(shares.0, shares.1, Some(truth)))
        });
        Cases {
            main: main.collect(),
            ..Cases::good(61)
        }
    };
    let violations = |cases: Cases| {
        let verdict = cases.judge();
        assert_eq!(verdict.conclusion(), Conclusion::KeepControl);
        verdict.violations().to_vec()
    };
    let small = violations(of(|_| 0.2982, 0.3));
    assert_eq!(small, [("main", Violation::SmallGain)]);
    // A third of the blocks is worse than the control: better only on the average.
    let mixed = violations(of(|day| if day / 5 % 3 == 0 { 0.39 } else { 0.2 }, 0.3));
    assert_eq!(mixed, [("main", Violation::NotProven)]);
    let faultless = violations(of(|_| 0.0, 0.0));
    let expected = [
        ("main", Violation::FaultlessControl),
        ("main", Violation::NotProven),
    ];
    assert_eq!(faultless, expected);

    // By 5 % it may be worse in a part of the cases, by more it may not. 0.3 squared
    // and 0.3074 squared are 0.09 and 0.0945.
    let third = |miss: f64| {
        let mut cases = Cases::good(61);
        for (start, one) in &mut cases.later[1] {
            let truth = one.truth.unwrap();
            assert_eq!(truth, start.hours_since(day(0)) % 48 == 24);
            one.candidate = Some(share(miss, truth));
        }
        cases.judge()
    };
    assert_eq!(third(0.307).conclusion(), Conclusion::LookSeparately);
    let expected = [("third_day", Violation::GreaterError)];
    assert_eq!(third(0.308).violations(), expected);
}

/// Without its own share the candidate gets that of the control, late or damaged ones
/// too. The common cases flatter it.
#[test]
fn j21_absent_candidate_is_paid_for_by_the_control() {
    let none = |control| DayCase {
        candidate: None,
        ..case(0.0, control, Some(true))
    };
    let cases = DayCases::from([
        (day(0), case(0.9, 0.5, Some(true))),
        (day(1), none(0.5)),
        (day(2), case(f64::NAN, 0.5, Some(true))),
        (
            day(3),
            DayCase {
                control: None,
                ..case(0.9, 0.0, Some(true))
            },
        ),
        (day(4), case(0.9, 0.5, None)),
    ]);
    let of = |sample| {
        let pairs = day_pairs(sample, &cases);
        let returned = pairs.iter().filter(|one| one.is_returned).count();
        let brier = Brier::of(&pairs).unwrap();
        (pairs.len(), returned, brier.candidate, brier.control)
    };
    let near = |found: (usize, usize, f64, f64), expected: (usize, usize, f64, f64)| {
        assert_eq!((found.0, found.1), (expected.0, expected.1));
        assert!((found.2 - expected.2).abs() < 1e-12 && (found.3 - expected.3).abs() < 1e-12);
    };
    // The unknown outcome is among the pairs, but not in the errors.
    near(of(SampleKind::Service), (4, 2, 0.51 / 3.0, 0.25));
    near(of(SampleKind::Paired), (2, 0, 0.01, 0.25));
    assert_eq!(
        Brier::of(&day_pairs(SampleKind::Service, &DayCases::new())),
        None
    );
}

#[test]
fn j21_nothing_is_divided_by_zero() {
    let quiet = Signals::of([(0.1, false), (0.0, false)], MAIN_CUT);
    assert_eq!(
        (quiet.quiet, quiet.missed_share(), quiet.false_share()),
        (2, None, None)
    );
    let some = Signals::of([(0.2, true), (0.19, true), (0.5, false)], MAIN_CUT);
    assert_eq!(
        (some.missed_share(), some.false_share()),
        (Some(0.5), Some(0.5))
    );
    // The lower edge belongs to a bin, 1 to the last one. 0.3 is not a whole tenth in
    // binary numbers.
    let found = bins([
        (0.0, false),
        (0.1, true),
        (0.3, true),
        (0.95, false),
        (1.0, true),
    ]);
    let counts = found.map(|one| (one.count, one.events));
    let mut expected = [(0, 0); 10];
    expected[0] = (1, 0);
    expected[1] = (1, 1);
    expected[3] = (1, 1);
    expected[9] = (2, 1);
    assert_eq!(counts, expected);
    assert_eq!((found[5].mean(), found[5].frequency()), (None, None));
    assert!((found[9].mean().unwrap() - 0.975).abs() < 1e-12);
    assert_eq!(found[9].frequency(), Some(0.5));
    // Of two equal shares the earlier date comes first.
    let told = [
        (day(1), 0.5, false),
        (day(0), 0.5, true),
        (day(2), 0.9, true),
    ];
    assert_eq!(
        [0, 1, 2, 3, 9].map(|quota| found_at_quota(&told, quota)),
        [0, 1, 2, 2, 2]
    );
}

#[test]
fn j21_days_in_a_row_are_one_episode() {
    let of = |text: &str| -> BTreeMap<UtcHour, Option<bool>> {
        let known = |one| match one {
            '+' => Some(true),
            '-' => Some(false),
            _ => None,
        };
        let dates = (0..).map(day).zip(text.chars());
        // A space is a date that is not there at all.
        let dates = dates.filter(|(_, one)| *one != ' ');
        dates.map(|(day, one)| (day, known(one))).collect()
    };
    let found = |text| {
        let all = episodes(&of(text)).into_iter();
        let number = |time: UtcHour| time.hours_since(day(0)) / 24;
        all.map(|one: Episode| (number(one.first), number(one.last), one.is_complete))
            .collect::<Vec<_>>()
    };
    assert_eq!(found("-+++-+-"), [(1, 3, true), (5, 5, true)]);
    assert_eq!(
        found("+-+?+-+"),
        [(0, 0, false), (2, 2, false), (4, 4, false), (6, 6, false)]
    );
    assert_eq!(found("-++ +-"), [(1, 2, false), (4, 4, false)]);
    assert_eq!(found("-?-"), []);

    // The second day alone has a signal of the candidate, the control has none. A date
    // without a pair takes the episode out and shows the worst that may have been.
    let mut cases: DayCases = of("-++-+-")
        .into_iter()
        .map(|(start, truth)| (start, case(0.0, 0.0, truth)))
        .collect();
    cases.get_mut(&day(2)).unwrap().candidate = Some(0.2);
    cases.get_mut(&day(4)).unwrap().control = None;
    let score = EpisodeScore::of(SampleKind::Service, &cases, MAIN_CUT);
    let misses = |start, whole| EpisodeMisses { start, whole };
    let expected = EpisodeScore {
        compared: 1,
        incomplete: 0,
        uncovered: 1,
        candidate: misses(1, 0),
        control: misses(1, 1),
        worst_candidate: misses(2, 1),
        worst_control: misses(2, 2),
    };
    assert_eq!(score, expected);
}

/// The columns of the shares before and after the correction.
fn of_archive(days: &str, event: usize, columns: [&str; 2]) -> DayCases {
    let archive = Archive::read();
    let rows = table("probabilities.csv").into_iter();
    rows.filter(|row| row["d"] == days)
        .map(|row| {
            let measured = &archive.days[&row["t"]];
            let [wind, cold, _] = measured.factors();
            let full = [
                measured.gust.iter().all(Option::is_some),
                measured.temperature.iter().all(Option::is_some),
            ];
            let (truth, is_full) = match event {
                0 => (measured.local(), measured.is_local_full()),
                1 => (wind, full[0]),
                _ => (cold, full[1]),
            };
            let start = UtcHour::try_from(midnight(&row["t"])).unwrap();
            let [control, candidate] = columns.map(|name| row[name].parse().ok());
            let case = DayCase {
                candidate,
                control,
                truth,
                is_full,
            };
            (start, case)
        })
        .collect()
}

/// The correction halves the error of the archive and misses three events more.
#[test]
fn j21_archive_does_not_accept_the_correction() {
    let either = ["pWC", "aWC"];
    let [main, second, third] = ["1", "2", "3"].map(|days| of_archive(days, 0, either));
    let wind = of_archive("1", 1, ["pW", "pW"]);
    let cold = of_archive("1", 2, ["pC", "aC"]);

    let signals = |cases: &DayCases, share: fn(&ala::core::DayPair) -> f64| {
        let mut pairs = day_pairs(SampleKind::Service, cases);
        pairs.retain(|one| one.is_full);
        let told = pairs.iter().map(|one| (share(one), one.truth.unwrap()));
        let found = Signals::of(told, MAIN_CUT);
        [found.hits, found.false_alarms, found.misses, found.quiet]
    };
    assert_eq!(signals(&main, |one| one.control), [43, 36, 2, 41]);
    assert_eq!(signals(&main, |one| one.candidate), [40, 18, 5, 59]);
    assert_eq!(signals(&cold, |one| one.control), [33, 36, 0, 61]);
    assert_eq!(signals(&cold, |one| one.candidate), [30, 9, 3, 88]);
    let mut full = day_pairs(SampleKind::Service, &main);
    full.retain(|one| one.is_full);
    let brier = Brier::of(&full).unwrap();
    assert!(is_near(brier.control, 0.213_886_84) && is_near(brier.candidate, 0.119_459_10));

    let changes = |cases| {
        let found = HitChange::of(&day_pairs(SampleKind::Service, cases), MAIN_CUT);
        let dates = (found.withdrawn.len(), found.added.len());
        ([found.known, found.lower, found.upper], dates)
    };
    assert_eq!(changes(&main), ([-3, -5, -3], (23, 0)));
    assert_eq!(changes(&second), ([-2, -3, -2], (21, 0)));
    assert_eq!(changes(&third), ([-3, -5, -3], (19, 0)));
    assert_eq!(changes(&wind), ([0, 0, 0], (0, 0)));
    assert_eq!(changes(&cold), ([-3, -3, -3], (30, 0)));

    let score = EpisodeScore::of(SampleKind::Service, &main, MAIN_CUT);
    let misses = |start, whole| EpisodeMisses { start, whole };
    assert_eq!(
        (score.compared, score.incomplete, score.uncovered),
        (15, 2, 0)
    );
    assert_eq!(
        (score.candidate, score.control),
        (misses(5, 3), misses(2, 2))
    );

    let verdict = judge(&Trial {
        is_registered: false,
        main: &main,
        wind: &wind,
        cold: &cold,
        later: [&second, &third],
        local: BISHKEK,
    });
    assert_eq!(verdict.conclusion(), Conclusion::NotEnough);
    let of = |name| {
        let all = verdict.violations().iter();
        let of_it = all.filter(move |one| one.0 == name).map(|one| one.1);
        of_it.collect::<Vec<_>>()
    };
    let expected = [
        Violation::MoreMisses,
        Violation::LossPossible,
        Violation::MoreMissedStarts,
        Violation::MoreMissedEpisodes,
    ];
    assert_eq!(of("main"), expected);
    assert_eq!(of("cold"), expected);
    assert_eq!(of("wind"), []);
    let shortages: Vec<_> = verdict.shortages().iter().take(4).copied().collect();
    let expected = [
        ("trial", Shortage::NotRegistered),
        ("main", Shortage::Episodes(15)),
        ("wind", Shortage::Episodes(15)),
        ("cold", Shortage::Episodes(6)),
    ];
    assert_eq!(shortages, expected);
}
