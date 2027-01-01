//! What a newer forecast changes: J18 of the addendum about weather windows.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;

use ala::core::{
    Chances, Change, NoShare, PairKey, Planned, Target, Transition, Withdrawal, first_signal,
    transitions,
};
use ala::domain::{Interval, Sha256Digest, UtcHour};

mod archive;

use archive::{Archive, Forecast, Key, LIMITS, date_after, midnight};

const CUT: f64 = 0.2;
/// The older forecast and the newer one, by the days before the outing.
const PAIRS: [(u32, u32); 3] = [(3, 2), (2, 1), (3, 1)];

#[test]
fn j18_change_of_two_shares() {
    for (old, new, expected) in [
        (Some(0.21), Some(0.2), Change::Held),
        (Some(0.2), Some(0.19), Change::Cleared),
        (Some(0.21), Some(0.199_999_999_999_999_93), Change::Held),
        (Some(0.19), Some(0.2), Change::Raised),
        (Some(0.0), Some(0.19), Change::Quiet),
        (Some(0.2), None, Change::Unknown),
        (None, Some(0.2), Change::Unknown),
        (None, None, Change::Unknown),
        (Some(0.21), Some(f64::NAN), Change::Unknown),
        (Some(1.1), Some(0.0), Change::Unknown),
    ] {
        assert_eq!(Change::of(old, new, CUT), expected, "{old:?} {new:?}");
    }
}

#[test]
fn hidden_withdrawal_waits_for_both_changes() {
    use Change::{Cleared, Held, Quiet, Raised, Unknown};
    for (common, factor, expected) in [
        (Held, Cleared, Some(true)),
        (Cleared, Cleared, Some(false)),
        (Held, Held, Some(false)),
        (Raised, Raised, Some(false)),
        (Unknown, Cleared, None),
        (Held, Unknown, None),
        (Unknown, Unknown, None),
        // Nothing was taken back, whatever the common signal has done.
        (Unknown, Held, Some(false)),
        (Quiet, Unknown, Some(false)),
        (Cleared, Unknown, Some(false)),
    ] {
        assert_eq!(common.hides(factor), expected, "{common:?} {factor:?}");
    }
}

#[test]
fn withdrawal_is_judged_apart_from_the_change() {
    for (change, fact, expected) in [
        (Change::Cleared, Some(true), Withdrawal::Wrong),
        (Change::Cleared, Some(false), Withdrawal::Right),
        (Change::Cleared, None, Withdrawal::Unproven),
        (Change::Unknown, Some(true), Withdrawal::Unknown),
        (Change::Held, Some(false), Withdrawal::No),
        (Change::Quiet, Some(true), Withdrawal::No),
        (Change::Raised, None, Withdrawal::No),
    ] {
        assert_eq!(Withdrawal::of(change, fact), expected);
    }
}

#[test]
fn gap_before_a_signal_hides_its_start() {
    assert_eq!(first_signal(&[Some(0.1), Some(0.2)], CUT), Some(Some(1)));
    assert_eq!(first_signal(&[Some(0.2), None], CUT), Some(Some(0)));
    assert_eq!(first_signal(&[None, Some(0.2)], CUT), None);
    assert_eq!(first_signal(&[Some(0.1), None], CUT), None);
    assert_eq!(first_signal(&[Some(0.1), Some(0.1)], CUT), Some(None));
}

fn target(date: &str) -> Target {
    let start = midnight(date);
    let window = Interval::new(start, start.checked_add(12 * 3600).unwrap()).unwrap();
    Target {
        trial: "joint-2026-v1/simulated_available".to_owned(),
        candidate: "wcr21".to_owned(),
        area: "regional".to_owned(),
        geometry: Sha256Digest::of(b"geometry"),
        window,
        part: window,
        event: "any-1".to_owned(),
    }
}

/// The cutoff so many days before the outing.
fn cutoff(date: &str, days: u32) -> UtcHour {
    let time = midnight(&date_after(date, -i64::from(days)));
    UtcHour::try_from(time.checked_add(12 * 3600).unwrap()).unwrap()
}

/// Shares of the third, the second and the first day before the outing.
fn planned(date: &str, shares: [Planned; 3]) -> BTreeMap<UtcHour, Planned> {
    let days = [3, 2, 1].map(|days| cutoff(date, days));
    days.into_iter().zip(shares).collect()
}

/// Changes of one target and limit in the order of `PAIRS`.
fn in_order(
    found: &BTreeMap<PairKey, Transition>,
    (target, date): (&Target, &str),
    cut_percent: u8,
) -> [Transition; 3] {
    PAIRS.map(|(old, new)| {
        found[&PairKey {
            target: target.clone(),
            old: cutoff(date, old),
            new: cutoff(date, new),
            method: "cut-1".to_owned(),
            cut_percent,
        }]
    })
}

#[test]
fn j18_every_pair_has_its_own_key() {
    let date = "2026-08-29";
    let day = target(date);
    let fixed = [0.208, 0.18, 0.176].map(Planned::Fixed);
    let with = |second| planned(date, [fixed[0], second, fixed[2]]);
    let mut other_trial = target(date);
    other_trial.trial = "gap".to_owned();
    let mut morning = target(date);
    let start = morning.window.start();
    morning.part = Interval::new(start, start.checked_add(6 * 3600).unwrap()).unwrap();

    let gap = with(Planned::Lost(NoShare::Missing));
    let mut found = BTreeMap::new();
    for percent in [20, 30] {
        for (target, shares) in [
            (&day, &planned(date, fixed)),
            (&other_trial, &gap),
            (&morning, &planned(date, fixed)),
        ] {
            // A repeat brings nothing new.
            for _ in 0..2 {
                found.extend(transitions(target, shares, "cut-1", percent));
            }
        }
    }
    assert_eq!(found.len(), 18);
    let changes = |target, percent| in_order(&found, (target, date), percent).map(|one| one.change);
    use Change::{Cleared, Quiet, Unknown};
    assert_eq!(changes(&day, 20), [Cleared, Quiet, Cleared]);
    assert_eq!(changes(&day, 30), [Quiet; 3]);
    assert_eq!(changes(&other_trial, 20), [Unknown, Unknown, Cleared]);

    for (second, reason) in [
        (Planned::Lost(NoShare::Missing), NoShare::Missing),
        (Planned::Lost(NoShare::Incompatible), NoShare::Incompatible),
        (Planned::Fixed(f64::NAN), NoShare::Damaged),
    ] {
        let found = transitions(&day, &with(second), "cut-1", 20);
        let absent = in_order(&found, (&day, date), 20).map(|one| one.absent);
        assert_eq!(
            absent,
            [[None, Some(reason)], [Some(reason), None], [None; 2]]
        );
    }

    // The last forecast can still come: there is one pair only.
    let shares = planned(date, [fixed[0], fixed[1], Planned::Open]);
    let open = transitions(&day, &shares, "cut-1", 20);
    let days: Vec<_> = open.keys().map(|key| (key.old, key.new)).collect();
    assert_eq!(days, [(cutoff(date, 3), cutoff(date, 2))]);
}

struct Series {
    archive: Archive,
    forecasts: BTreeMap<Key, Forecast>,
}

impl Series {
    fn read() -> Self {
        let archive = Archive::read();
        Self {
            forecasts: archive.forecasts(),
            archive,
        }
    }

    fn share(&self, date: &str, days: u32, is_region: bool) -> f64 {
        let forecast = &self.forecasts[&(date.to_owned(), days)];
        if is_region {
            forecast.any()
        } else {
            forecast.local()
        }
    }

    fn change(&self, date: &str, (old, new): (u32, u32), is_region: bool, cut: f64) -> Change {
        let share = |days| Some(self.share(date, days, is_region));
        Change::of(share(old), share(new), cut)
    }

    /// Changes of wind, cold and the mark.
    fn factors(&self, date: &str, (old, new): (u32, u32), cut: f64) -> [Change; 3] {
        let of = |days| self.forecasts[&(date.to_owned(), days)].factors();
        let (old, new) = (of(old), of(new));
        [0, 1, 2].map(|place| Change::of(Some(old[place]), Some(new[place]), cut))
    }
}

/// `series/revision.csv` of the research: days, signals taken back, wrongly, changes at
/// all, days with a factor taken back, wrongly, under a common signal, wrongly under it.
#[test]
fn j18_changes_on_the_days_with_all_measurements() {
    let series = Series::read();
    let count = |is_region: bool, pair, cut| {
        let mut counts = [0; 8];
        for (date, day) in &series.archive.days {
            let is_full = if is_region {
                day.is_region_full()
            } else {
                day.is_local_full()
            };
            if !is_full {
                continue;
            }
            let change = series.change(date, pair, is_region, cut);
            let fact = if is_region { day.region() } else { day.local() };
            let number = if is_region { 3 } else { 2 };
            let factors = series.factors(date, pair, cut);
            let cleared: Vec<_> = factors[..number]
                .iter()
                .zip(day.factors())
                .filter(|(factor, _)| **factor == Change::Cleared)
                .map(|(factor, fact)| Withdrawal::of(*factor, fact))
                .collect();
            // The research counts a common signal that has just come too.
            let is_under = matches!(change, Change::Held | Change::Raised);
            let is_wrong = cleared.contains(&Withdrawal::Wrong);
            let tests = [
                true,
                change == Change::Cleared,
                Withdrawal::of(change, fact) == Withdrawal::Wrong,
                matches!(change, Change::Cleared | Change::Raised),
                !cleared.is_empty(),
                is_wrong,
                is_under && !cleared.is_empty(),
                is_under && is_wrong,
            ];
            for (count, test) in counts.iter_mut().zip(tests) {
                *count += usize::from(test);
            }
        }
        counts
    };
    for (is_region, pair, cut, counts) in [
        (false, (2, 1), 0.2, [122, 2, 1, 5, 5, 1, 3, 0]),
        (false, (3, 2), 0.2, [122, 3, 0, 6, 3, 0, 0, 0]),
        (false, (3, 1), 0.2, [122, 4, 1, 9, 5, 1, 1, 0]),
        (true, (2, 1), 0.1, [101, 0, 0, 0, 4, 0, 4, 0]),
        (true, (2, 1), 0.2, [101, 5, 0, 8, 11, 1, 8, 1]),
        (true, (2, 1), 0.3, [101, 5, 1, 6, 5, 2, 2, 1]),
        (true, (2, 1), 0.5, [101, 4, 1, 8, 8, 2, 4, 1]),
        (true, (3, 2), 0.2, [101, 3, 0, 8, 6, 0, 3, 0]),
        (true, (3, 1), 0.2, [101, 7, 0, 14, 12, 1, 7, 1]),
    ] {
        assert_eq!(
            count(is_region, pair, cut),
            counts,
            "{is_region} {pair:?} {cut}"
        );
    }
}

/// Changes do not need any measurement, so all 130 days count.
#[test]
fn j18_all_planned_pairs() {
    let series = Series::read();
    let mut all = BTreeMap::new();
    for date in series.archive.days.keys() {
        let shares = [3, 2, 1].map(|days| Planned::Fixed(series.share(date, days, true)));
        all.extend(transitions(
            &target(date),
            &planned(date, shares),
            "cut-1",
            20,
        ));
    }
    assert_eq!(all.len(), 390);
    let changes = |date: &str| in_order(&all, (&target(date), date), 20).map(|one| one.change);
    let (mut other, mut cleared, mut hidden) = (Vec::new(), Vec::new(), Vec::new());
    let mut came_back = 0;
    for (date, day) in &series.archive.days {
        let [first, last, whole] = changes(date);
        came_back += usize::from(first == Change::Cleared && last == Change::Raised);
        if last != whole {
            other.push(day.is_region_full());
        }
        if last == Change::Cleared {
            cleared.push(Withdrawal::of(last, day.region()));
        }
        let factors = series
            .factors(date, (2, 1), CUT)
            .into_iter()
            .zip(day.factors());
        let judged: Vec<_> = factors
            .filter(|(factor, _)| last.hides(*factor) == Some(true))
            .map(|(factor, fact)| Withdrawal::of(factor, fact))
            .collect();
        if !judged.is_empty() {
            hidden.push((date.clone(), day.is_region_full(), judged));
        }
    }
    let of_full = other.iter().filter(|is_full| **is_full).count();
    assert_eq!((other.len(), of_full), (9, 8));
    let count = |wanted| cleared.iter().filter(|one| **one == wanted).count();
    let judged = [Withdrawal::Right, Withdrawal::Unproven, Withdrawal::Wrong].map(count);
    assert_eq!((cleared.len(), judged), (6, [5, 1, 0]));
    assert_eq!(came_back, 0);
    // The truth of a factor alone is enough: two of the ten days have a gap elsewhere.
    let of_full = hidden.iter().filter(|(_, is_full, _)| *is_full).count();
    assert_eq!((hidden.len(), of_full), (10, 8));
    let with = |wanted: Withdrawal| {
        let days = hidden
            .iter()
            .filter(move |(_, _, all)| all.contains(&wanted));
        days.map(|(date, ..)| date[..10].to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(with(Withdrawal::Unproven), Vec::<String>::new());
    assert_eq!(with(Withdrawal::Wrong), ["2026-10-25"]);

    use Change::{Cleared, Quiet};
    assert_eq!(changes("2026-10-22")[1..], [Cleared, Quiet]);
    assert_eq!(series.archive.days["2026-10-22"].region(), None);
    assert_eq!(changes("2026-08-29"), [Cleared, Quiet, Cleared]);
}

/// The cold is taken back wrongly and the common signal does not show it.
#[test]
fn j18_common_signal_hides_the_cold() {
    let series = Series::read();
    let date = "2026-10-25";
    let cold = [2, 1].map(|days| series.forecasts[&(date.to_owned(), days)].factors()[1]);
    assert!((cold[0] - 0.5686).abs() < 5e-5 && (cold[1] - 0.1373).abs() < 5e-5);
    let common = series.change(date, (2, 1), true, CUT);
    let factor = series.factors(date, (2, 1), CUT)[1];
    assert_eq!((common, common.hides(factor)), (Change::Held, Some(true)));
    let fact = series.archive.days[date].factors()[1];
    assert_eq!(Withdrawal::of(factor, fact), Withdrawal::Wrong);
}

/// The whole day has more votes and its morning has lost the signal.
#[test]
fn j18_signal_moves_into_the_afternoon() {
    let archive = Archive::read();
    let votes = |days: u32, part: (usize, usize)| {
        let outing = &archive.outings[&("2026-11-26".to_owned(), days)];
        Chances::of(&outing.part(part.0, part.1).unwrap(), LIMITS)
            .wind
            .unwrap()
    };
    let count = |part| [2, 1].map(|days| votes(days, part).count());
    assert_eq!((count((0, 4)), count((0, 2))), ([21, 34], [11, 7]));
    let change = |part| {
        let [old, new] = [2, 1].map(|days| Some(votes(days, part).share()));
        Change::of(old, new, CUT)
    };
    assert_eq!(
        (change((0, 4)), change((0, 2))),
        (Change::Held, Change::Cleared)
    );
    let first = |days| {
        let parts = [(0, 2), (2, 2)].map(|part| Some(votes(days, part).share()));
        first_signal(&parts, CUT)
    };
    assert_eq!([2, 1].map(first), [Some(Some(0)), Some(Some(1))]);
}
