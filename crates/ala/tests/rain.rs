//! Three factors with the calibrated mark of rain: J10, J12 and J15 of the addendum
//! about weather windows.

#![allow(clippy::unwrap_used)]

use ala::core::{
    Chances, DriftWay, Loss, MEMBERS, Outing, RainFit, RegionChances, Votes, Window, is_signal,
    mark_weight,
};
use ala::domain::{Sha256Digest, UtcHour, UtcOffset, UtcSecond};
use ala::ingest::wis2::MARK_VERSION;
use ala::ingest::{EnsembleId, FitKey, FitSet, FitSetError, NoFit, RunChoice};

mod archive;

use archive::{Archive, Factors, LIMITS, has, table};

const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

const CUT: f64 = 0.2;

fn cutoff() -> UtcHour {
    "2026-11-16T12:00:00Z".parse().unwrap()
}

/// 51 dry and warm members without any wind.
fn quiet() -> Outing {
    let row = |value: f64, count| vec![vec![value; count]; usize::from(MEMBERS)];
    Outing {
        window: Window::after(cutoff(), BISHKEK, 1, 6, 12).unwrap(),
        temperature: Ok(row(0.0, 5)),
        gust: Ok(row(0.0, 4)),
        water: Ok(row(0.0, 4)),
    }
}

fn set<T: std::fmt::Debug>(
    rows: &mut Result<Vec<Vec<f64>>, T>,
    (member, place): (usize, usize),
    value: f64,
) {
    rows.as_mut().unwrap()[member][place] = value;
}

fn count(votes: Option<Votes>) -> u8 {
    votes.unwrap().count()
}

/// A fit that gives the same probability to any water.
fn always(probability: f64) -> RainFit {
    RainFit {
        bias: (probability / (1.0 - probability)).ln(),
        slope: 0.0,
    }
}

fn assert_near(one: f64, other: f64) {
    assert!((one - other).abs() < 1e-12, "{one} {other}");
}

#[test]
fn j12_events_meet_inside_of_a_member() {
    let mut outing = quiet();
    set(&mut outing.gust, (0, 0), 15.0);
    set(&mut outing.temperature, (0, 4), -10.0);
    outing.water.as_mut().unwrap()[0] = vec![0.25; 4];
    set(&mut outing.gust, (1, 3), 15.0);
    let counts = |outing: &Outing| {
        let found = Chances::of(outing, LIMITS);
        [
            found.any,
            found.two,
            found.three,
            found.wind_and_cold,
            found.wind_and_cold_in_a_block,
        ]
        .map(count)
    };
    assert_eq!(counts(&outing), [2, 1, 1, 1, 0]);
    set(&mut outing.gust, (0, 3), 15.0);
    assert_eq!(counts(&outing), [2, 1, 1, 1, 1]);

    let mut apart = quiet();
    set(&mut apart.gust, (0, 0), 15.0);
    set(&mut apart.temperature, (1, 4), -10.0);
    assert_eq!(counts(&apart), [2, 0, 0, 0, 0]);
    let found = Chances::of(&apart, LIMITS);
    assert_eq!((count(found.wind), count(found.cold)), (1, 1));
}

#[test]
fn j15_weights_keep_the_probability_and_the_order() {
    for wet in [0.0, 1.0] {
        for is_wet in [false, true] {
            assert_eq!(mark_weight(is_wet, wet, 0.3), 0.3);
        }
    }
    assert_near(mark_weight(true, 0.25, 0.10), 0.4);
    assert_near(mark_weight(false, 0.25, 0.10), 0.0);
    assert_near(mark_weight(true, 0.25, 0.625), 1.0);
    assert_near(mark_weight(false, 0.25, 0.625), 0.5);
}

/// Any number of wet members with wind and cold in some of them.
#[test]
fn j12_shares_stay_in_order_for_any_water() {
    for wet in 0..=usize::from(MEMBERS) {
        let mut outing = quiet();
        for member in 0..usize::from(MEMBERS) {
            if member < wet {
                set(&mut outing.water, (member, 0), 1.0);
            }
            if member % 3 == 0 {
                set(&mut outing.gust, (member, 1), 15.0);
            }
            if member % 4 == 0 {
                set(&mut outing.temperature, (member, 1), -10.0);
            }
        }
        let chances = Chances::of(&outing, LIMITS);
        let share = |votes: Option<Votes>| votes.unwrap().share();
        for bias in [-1000.0, -(4.0_f64.ln()), 0.0, 1000.0] {
            let fit = RainFit { bias, slope: 0.0 };
            let found = RegionChances::of(&outing, &fit, LIMITS).unwrap();
            assert_near(found.mark, 1.0 / (1.0 + (-bias).exp()));
            let [any, two, three] = [found.any, found.two, found.three].map(Option::unwrap);
            let [with_wind, with_cold] = [found.with_wind, found.with_cold].map(Option::unwrap);
            let allowed = 1e-12;
            assert!(three <= two + allowed && two <= any + allowed && any <= 1.0 + allowed);
            assert!(three <= with_wind + allowed && with_cold <= found.mark + allowed);
            let sum = share(chances.wind) + share(chances.cold) + found.mark;
            assert_near(any + two + three, sum);
            // With one of the pairs left out twice: |A| + |B| + |C| - pairs + all.
            let pairs = share(chances.wind_and_cold) + with_wind + with_cold;
            assert_near(any, sum - pairs + three);
            assert_eq!(is_signal(found.mark, CUT), Some(bias >= -(4.0_f64.ln())));
        }
    }
}

#[test]
fn limit_of_a_share_is_a_signal_and_rounding_does_not_decide() {
    for (share, expected) in [
        (0.2, true),
        (0.199_999_999_999_999_93, true),
        (0.2 - 1e-8, false),
        (0.2 + 1e-8, true),
        (0.0, false),
        (1.0, true),
    ] {
        assert_eq!(is_signal(share, CUT), Some(expected), "{share}");
    }
    // Eleven members out of 51 are the first that reach a fifth.
    assert_eq!(is_signal(10.0 / 51.0, CUT), Some(false));
    assert_eq!(is_signal(11.0 / 51.0, CUT), Some(true));
    for wrong in [
        (f64::NAN, CUT),
        (-0.1, CUT),
        (1.1, CUT),
        (0.5, f64::INFINITY),
    ] {
        assert_eq!(is_signal(wrong.0, wrong.1), None);
    }
    // In dry and in wet weather the probability of the mark comes out as it was.
    for water in [0.0, 0.25] {
        for (probability, expected) in [(0.2, true), (0.2 - 1e-8, false), (0.2 + 1e-8, true)] {
            let mut outing = quiet();
            outing.water = Ok(vec![vec![water; 4]; usize::from(MEMBERS)]);
            let found = RegionChances::of(&outing, &always(probability), LIMITS).unwrap();
            assert_near(found.any.unwrap(), probability);
            assert_eq!(is_signal(found.any.unwrap(), CUT), Some(expected));
        }
    }
}

#[test]
fn j15_mark_waits_for_the_water_only() {
    let time: UtcSecond = "2026-11-17T00:00:00Z".parse().unwrap();
    let mut outing = quiet();
    set(&mut outing.gust, (0, 0), 15.0);
    outing.temperature = Err(vec![Loss::Absent(3, time)]);
    let found = RegionChances::of(&outing, &always(0.3), LIMITS).unwrap();
    assert_near(found.mark, 0.3);
    assert_near(found.with_wind.unwrap(), 0.3 / 51.0);
    let others = [found.with_cold, found.any, found.two, found.three];
    assert_eq!(others, [None; 4]);

    let mut dry = quiet();
    set(&mut dry.gust, (0, 0), 15.0);
    dry.water = Err(Vec::new());
    assert_eq!(RegionChances::of(&dry, &always(0.3), LIMITS), None);
    // Wind and cold do not need any calibration.
    assert_eq!(count(Chances::of(&dry, LIMITS).wind_or_cold), 1);
    let broken = RainFit {
        bias: f64::NAN,
        slope: 1.0,
    };
    assert_eq!(RegionChances::of(&quiet(), &broken, LIMITS), None);
}

/// Water of the members is added up first, then comes the mean and then the logarithm.
#[test]
fn mark_follows_the_mean_of_whole_sums() {
    let mut outing = quiet();
    outing.water.as_mut().unwrap()[0] = vec![12.75; 4];
    let fit = RainFit {
        bias: -1.0,
        slope: 2.0,
    };
    let found = RegionChances::of(&outing, &fit, LIMITS).unwrap();
    let odds = -1.0 + 2.0 * 2.0_f64.ln();
    assert_near(found.mark, 1.0 / (1.0 + (-odds).exp()));
    assert_eq!(fit.probability(-0.1), None);
    assert_eq!(fit.probability(f64::NAN), None);
}

fn id() -> EnsembleId {
    EnsembleId {
        run: "2026-11-16T00:00:00Z".parse().unwrap(),
        geometry: Sha256Digest::of(b"geometry"),
        node: 2,
    }
}

fn key(days: u32, hours: u32) -> FitKey {
    let window = Window::after(cutoff(), BISHKEK, days, 6, hours).unwrap();
    FitKey::new(&id(), RunChoice::Fixed, days, window, MARK_VERSION)
}

/// The slope tells the fits apart.
fn manifest(fits: &[(FitKey, f64)]) -> String {
    let entry = |(key, slope): &(FitKey, f64)| {
        serde_json::json!({
            "key": key,
            "bias": -2.0,
            "slope": slope,
            "trained_to": "2026-08-15T12:00:00Z",
            "ready_at": "2026-11-16T12:00:00Z",
        })
    };
    let fits: Vec<_> = fits.iter().map(entry).collect();
    serde_json::json!({"format": "ala-rain-fits-1", "id": "one", "fits": fits}).to_string()
}

fn all() -> Vec<(FitKey, f64)> {
    let windows = [(1, 12), (2, 12), (3, 12), (1, 18), (2, 18)];
    let named = |(days, hours): (u32, u32)| (key(days, hours), f64::from(days * 100 + hours));
    windows.map(named).to_vec()
}

#[test]
fn j15_fit_serves_only_its_own_window() {
    let parse = |fits: &[_]| FitSet::parse("one", manifest(fits).as_bytes()).unwrap();
    let set = parse(&all());
    for (key, slope) in all() {
        let found = set.choose(&key, cutoff()).unwrap();
        assert_eq!((found.fit.slope, found.set), (slope, set.sha256));
    }
    let good = key(1, 12);
    let own = set.choose(&good, cutoff()).unwrap().sha256;
    assert_ne!(own, set.choose(&key(2, 12), cutoff()).unwrap().sha256);

    type Change = fn(&mut FitKey);
    let changes: [Change; 8] = [
        |key| key.days = 4,
        |key| key.hours = 6,
        |key| key.start_utc_hour = 6,
        |key| key.mark = "ala-archa-mark-2".to_owned(),
        |key| key.run = RunChoice::Latest,
        |key| key.node = 1,
        |key| key.geometry = Sha256Digest::of(b"other"),
        |key| key.step_hours = 6,
    ];
    for change in changes {
        let mut other = good.clone();
        change(&mut other);
        assert_eq!(set.choose(&other, cutoff()), Err(NoFit::Absent));
    }
    let earlier = "2026-11-16T11:00:00Z".parse().unwrap();
    assert_eq!(set.choose(&good, earlier), Err(NoFit::NotReady));

    // Without the second long window the others stay.
    let mut fewer = all();
    fewer.pop();
    let fewer = parse(&fewer);
    assert_eq!(fewer.choose(&key(2, 18), cutoff()), Err(NoFit::Absent));
    assert!(fewer.choose(&key(2, 12), cutoff()).is_ok());
    assert!(fewer.choose(&key(1, 18), cutoff()).is_ok());
    // Two of the same are a conflict even when they are equal.
    let mut twice = all();
    twice.push(twice[0].clone());
    let twice = parse(&twice);
    assert_eq!(twice.choose(&good, cutoff()), Err(NoFit::Ambiguous));
    assert!(twice.choose(&key(2, 12), cutoff()).is_ok());
}

#[test]
fn j15_damaged_sets_are_refused() {
    let good = manifest(&all());
    assert!(FitSet::parse("one", good.as_bytes()).is_ok());
    let other = FitSet::parse("two", good.as_bytes());
    assert!(matches!(other, Err(FitSetError::OtherName(name)) if name == "one"));
    for (old, new) in [
        ("ala-rain-fits-1", "ala-rain-fits-2"),
        ("\"unit\":\"mm\"", "\"unit\":\"m\""),
        ("\"slope\":", "\"scale\":"),
        ("\"bias\":-2.0", "\"bias\":\"-2.0\""),
    ] {
        assert!(good.contains(old));
        let broken = FitSet::parse("one", good.replace(old, new).as_bytes());
        assert!(matches!(broken, Err(FitSetError::Unreadable(_))), "{new}");
    }
    let early = good.replace("2026-08-15T12", "2026-11-16T12");
    let early = FitSet::parse("one", early.as_bytes());
    assert!(matches!(early, Err(FitSetError::ReadyTooEarly)));
}

#[test]
fn part_of_a_day_has_its_own_events() {
    let mut outing = quiet();
    set(&mut outing.temperature, (0, 2), -10.0);
    set(&mut outing.gust, (1, 1), 15.0);
    outing.water.as_mut().unwrap()[2] = vec![0.5; 4];
    set(&mut outing.water, (3, 3), 0.9);
    set(&mut outing.water, (3, 0), 0.9);
    let halves = [0, 2].map(|first| outing.part(first, 2).unwrap());
    let day = outing.window.interval();
    let bounds = halves.each_ref().map(|half| half.window.interval());
    assert_eq!(
        (bounds[0].start(), bounds[1].end()),
        (day.start(), day.end())
    );
    assert_eq!(bounds[0].end(), bounds[1].start());
    let counts = |outing: &Outing| {
        let found = Chances::of(outing, LIMITS);
        [found.wind, found.cold, found.wet].map(count)
    };
    assert_eq!(counts(&outing), [1, 1, 2]);
    // The cold of noon belongs to both, the water of a half has its own limit.
    assert_eq!(halves.each_ref().map(counts), [[1, 1, 1], [0, 1, 1]]);
    assert_eq!(outing.part(0, 4).as_ref(), Some(&outing));
    for (first, count) in [(3, 2), (0, 0), (5, 1), (1, usize::MAX)] {
        assert_eq!(outing.part(first, count), None);
    }
    outing.gust = Err(Vec::new());
    let half = outing.part(0, 2).unwrap();
    assert!(half.gust.is_err() && half.temperature.is_ok());
}

/// Letters of the events that are known to have happened.
fn letters(factors: Factors) -> String {
    let met = ["W", "C", "R"].iter().zip(factors);
    let met: String = met
        .filter(|(_, met)| *met == Some(true))
        .map(|(letter, _)| *letter)
        .collect();
    if met.is_empty() { "-".to_owned() } else { met }
}

#[test]
fn j10_archive_gives_the_same_shares_of_all_factors() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let expected = table("probabilities.csv");
    let share = |votes: Option<Votes>| votes.unwrap().share();
    let agreed = expected.iter().filter(|row| {
        let key = (row["t"].clone(), row["d"].parse().unwrap());
        let day = &archive.days[&key.0];
        let raw = Chances::of(&archive.outings[&key], LIMITS);
        let ours = &forecasts[&key];
        let told = |name: &str, answer: Option<bool>, is_full: bool| {
            let answer = answer.filter(|_| is_full);
            answer.map_or(row[name].is_empty(), |met| {
                has(row, name, f64::from(u8::from(met)))
            })
        };
        let wet = day.rain.iter().all(Option::is_some);
        let halves = [("ampW", "amyW"), ("pmpW", "pmyW")].iter().enumerate();
        let mut halves = halves.map(|(number, (forecast, truth))| {
            let half = archive.outings[&key].part(2 * number, 2).unwrap();
            has(row, forecast, share(Chances::of(&half, LIMITS).wind))
                && told(truth, day.half(number)[0], day.is_local_full())
        });
        halves.all(|one| one)
            && has(row, "pWC", share(raw.wind_or_cold))
            && has(row, "pW", share(raw.wind))
            && has(row, "pC", share(raw.cold))
            && has(row, "pR", share(raw.wet))
            && has(row, "pall", share(raw.any))
            && has(row, "aWC", ours.local())
            && has(row, "aC", share(ours.chances.cold))
            && has(row, "aall", share(ours.chances.any))
            && has(row, "bR", ours.region.mark)
            && has(row, "bAll", ours.any())
            && (row["regional"] == "True") == day.is_region_full()
            && told("yR", day.factors()[2], wet)
            && told("yall", day.region(), day.is_region_full())
    });
    assert_eq!((agreed.count(), expected.len()), (390, 390));

    let expected = table("pairs.csv");
    let agreed = expected.iter().filter(|row| {
        let key = (row["t"].clone(), row["d"].parse().unwrap());
        let (day, ours) = (&archive.days[&key.0], &forecasts[&key]);
        let [wind, cold, mark] = ours.factors();
        let region = &ours.region;
        let met = day
            .factors()
            .iter()
            .filter(|one| **one == Some(true))
            .count();
        day.is_region_full()
            && row["am"] == letters(day.half(0))
            && row["pm"] == letters(day.half(1))
            && row["observed"] == letters(day.factors())
            && row["count"] == met.to_string()
            && has(row, "any", ours.any())
            && has(row, "two", region.two.unwrap())
            && has(row, "three", region.three.unwrap())
            && [("W", wind), ("C", cold), ("R", mark)]
                .iter()
                .all(|(name, value)| has(row, name, *value))
            && has(row, "WC", share(ours.chances.wind_and_cold))
            && has(row, "WR", region.with_wind.unwrap())
            && has(row, "CR", region.with_cold.unwrap())
    });
    assert_eq!((agreed.count(), expected.len()), (303, 303));
}

/// Signals of the whole day and of its factors on the days with all measurements.
#[test]
fn j10_factors_are_named_as_in_the_archive() {
    let archive = Archive::read();
    let forecasts = archive.forecasts();
    let full = |days: u32| {
        let days = forecasts.iter().filter(move |(key, _)| key.1 == days);
        let days = days.map(|(key, ours)| (&archive.days[&key.0], ours));
        days.filter(|(day, _)| day.is_region_full())
    };
    let is_alert = |share: f64, cut: f64| is_signal(share, cut).unwrap();
    let expected = table("identity.csv");
    let agreed = expected.iter().filter(|row| {
        let cut: f64 = row["cut"].parse().unwrap();
        let mut counts = [0; 11];
        for (day, ours) in full(row["d"].parse().unwrap()) {
            let truth = day.factors().map(Option::unwrap);
            let named = ours.factors().map(|share| is_alert(share, cut));
            let pairs = || truth.iter().zip(&named);
            let is_any = is_alert(ours.any(), cut);
            let met = truth.iter().filter(|one| **one).count();
            let right_pair = {
                let [with_wind, with_cold] = [ours.region.with_wind, ours.region.with_cold];
                let both = ours.chances.wind_and_cold.unwrap().share();
                truth[0] && truth[1] && is_alert(both, cut)
                    || truth[0] && truth[2] && is_alert(with_wind.unwrap(), cut)
                    || truth[1] && truth[2] && is_alert(with_cold.unwrap(), cut)
            };
            let tests = [
                true,
                met > 0,
                met > 0 && is_any,
                met == 0 && is_any,
                met > 0 && is_any && !pairs().any(|(truth, named)| *truth && *named),
                is_any && pairs().any(|(truth, named)| *truth && !*named),
                met > 1,
                met > 1 && is_any,
                met > 1 && pairs().all(|(truth, named)| !*truth || *named),
                met > 1 && truth == named,
                right_pair,
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += usize::from(test);
            }
        }
        let names = [
            "n",
            "events",
            "hit",
            "false",
            "none_correct",
            "incomplete",
            "multi",
            "multi_any",
            "multi_full",
            "multi_exact",
            "right_pair",
        ];
        names
            .iter()
            .zip(counts)
            .all(|(name, count)| row[*name] == count.to_string())
    });
    assert_eq!((agreed.count(), expected.len()), (12, 12));

    // Two factors on the next day, by the members and by two signals of their own.
    let mut counts = [[0; 2]; 2];
    for (day, ours) in full(1) {
        let truth = day.factors();
        let met = truth.iter().filter(|one| **one == Some(true)).count();
        let is_false = usize::from(met < 2);
        let own = ours.factors().map(|share| is_alert(share, CUT));
        let ways = [
            is_alert(ours.region.two.unwrap(), CUT),
            own.iter().filter(|one| **one).count() >= 2,
        ];
        for (way, is_named) in ways.into_iter().enumerate() {
            counts[way][is_false] += usize::from(is_named);
        }
    }
    assert_eq!(counts, [[5, 7], [5, 14]]);
}

/// The mark is a part of the regional answer only: its calibration does not move the
/// votes for wind and cold.
#[test]
fn calibration_leaves_the_local_answer_alone() {
    let archive = Archive::read();
    let drifts = archive.drifts();
    let same = archive.forecasts().into_iter().filter(|(key, ours)| {
        let raw = archive.outings[key].with_drift(0.0, &drifts[key], DriftWay::T21);
        Chances::of(&raw.unwrap(), LIMITS) == ours.chances
    });
    assert_eq!(same.count(), 390);
}
