//! Whether the fresh error of another station adds anything to what the hut itself knows,
//! and whether it helps while the hut is cut off.

use std::collections::BTreeSet;

use super::outage::Outages;
use super::site::{Fresh, Site};
use super::trial::Duel;
use super::{Split, is_enough};
use crate::domain::UtcHour;

/// A normal matrix is not solved when its determinant is so small a part of the product
/// of its diagonal.
const LEAST_DETERMINANT: f64 = 1e-6;

/// What the hut has at one cutoff for one lead.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Own {
    pub cutoff: UtcHour,
    pub target: UtcHour,
    /// With the correction of a month, or the uncorrected one when the month is too short.
    /// Without it there is no forecast at all.
    pub control: Option<f64>,
    pub fresh: Option<Fresh>,
}

/// Everything of the hut is found anew out of what was known there, so an outage cannot
/// see anything of the usual work.
pub fn own(hut: &Site, lead: u32, cutoffs: &[UtcHour], outages: &Outages) -> Vec<Own> {
    let row = |&cutoff: &UtcHour| {
        let target = cutoff.checked_add(i64::from(lead)).ok()?;
        let at = outages.known_at(cutoff);
        let control = hut.told(lead, target);
        let control = control.map(|told| told.value - hut.month(lead, cutoff, at).unwrap_or(0.0));
        Some(Own {
            cutoff,
            target,
            control,
            fresh: hut.fresh(cutoff, at),
        })
    };
    cutoffs.iter().filter_map(row).collect()
}

/// Factors of the fresh errors. Each is absent when it could not be found.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Factors {
    pub local: Option<f64>,
    pub remote: Option<f64>,
    /// Of the hut and of the other station.
    pub both: Option<(f64, f64)>,
    /// Cutoffs that all of them come from.
    pub taught: usize,
    /// The only instrument of the station that they are for.
    pub instrument: Option<u32>,
}

/// Finds the factors by least squares without a constant term. All of them come from the
/// same cutoffs, those where everything was known by the end of the training. When the
/// instrument of the station was replaced, only the last one counts.
pub fn learn(hut: &Site, near: &Site, usual: &[Own], split: Split) -> Factors {
    let row = |one: &Own| {
        let truth = hut.known(one.target, split.until)?.value;
        let near = near.fresh(one.cutoff, one.cutoff)?;
        let rest = truth - one.control?;
        Some((
            one.cutoff,
            near.instrument,
            [one.fresh?.value, near.value, rest],
        ))
    };
    let rows: Vec<_> = usual.iter().filter_map(row).collect();
    let instrument = rows.last().map(|(_, instrument, _)| *instrument);
    let rows = rows.iter().filter(|(_, one, _)| Some(*one) == instrument);
    let (mut own, mut other, mut cross) = (0.0, 0.0, 0.0);
    let (mut own_rest, mut other_rest) = (0.0, 0.0);
    let mut cutoffs = BTreeSet::new();
    for (cutoff, _, [x, y, rest]) in rows {
        own += x * x;
        other += y * y;
        cross += x * y;
        own_rest += x * rest;
        other_rest += y * rest;
        cutoffs.insert(*cutoff);
    }
    let found = Factors {
        taught: cutoffs.len(),
        instrument,
        ..Factors::default()
    };
    if !is_enough(&cutoffs) {
        return found;
    }
    let determinant = own * other - cross * cross;
    let is_solvable = determinant > LEAST_DETERMINANT * own * other;
    Factors {
        local: (own > 0.0).then(|| own_rest / own),
        remote: (other > 0.0).then(|| other_rest / other),
        both: is_solvable.then(|| {
            (
                (own_rest * other - other_rest * cross) / determinant,
                (other_rest * own - own_rest * cross) / determinant,
            )
        }),
        ..found
    }
}

/// All forecasts for one hour, absent where the way has nothing to work with.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ways {
    pub own: Own,
    pub near: Option<Fresh>,
    pub local: Option<f64>,
    pub remote: Option<f64>,
    pub both: Option<f64>,
    /// The first that is there of both, local, remote and the control.
    pub best_known: Option<f64>,
    /// As it is known after the trial.
    pub truth: Option<f64>,
}

/// Tries the factors at the cutoffs of the trial.
pub fn ways(
    (hut, near): (&Site, &Site),
    rows: &[Own],
    factors: &Factors,
    split: Split,
    as_of: UtcHour,
) -> Vec<Ways> {
    let ways = |own: &Own| {
        let near = near.fresh(own.cutoff, own.cutoff);
        let near = near.filter(|one| Some(one.instrument) == factors.instrument);
        let x = own.fresh.map(|one| one.value);
        let y = near.map(|one| one.value);
        let of = |add: Option<f64>| Some(own.control? + add?);
        let local = of(factors.local.zip(x).map(|(factor, x)| factor * x));
        let remote = of(factors.remote.zip(y).map(|(factor, y)| factor * y));
        let both = factors.both.zip(x).zip(y);
        let both = of(both.map(|(((of_own, of_near), x), y)| of_own * x + of_near * y));
        Ways {
            own: *own,
            near,
            local,
            remote,
            both,
            best_known: both.or(local).or(remote).or(own.control),
            truth: hut.known(own.target, as_of).map(|one| one.value),
        }
    };
    let judged = rows.iter().filter(|one| one.cutoff >= split.from);
    judged.map(ways).collect()
}

/// Comparisons that were chosen before the trial.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Question {
    /// Where the hut has a fresh error.
    LocalOverControl,
    /// Only where it has none.
    RemoteOverControl,
    /// Where both are there: what the other station adds.
    BothOverLocal,
    /// Everywhere the control is.
    BestKnownOverControl,
    /// The same hours for all ways.
    CommonLocal,
    CommonRemote,
    CommonBoth,
}

impl Question {
    pub const ALL: [Self; 7] = [
        Self::LocalOverControl,
        Self::RemoteOverControl,
        Self::BothOverLocal,
        Self::BestKnownOverControl,
        Self::CommonLocal,
        Self::CommonRemote,
        Self::CommonBoth,
    ];

    /// The way, its control and the hours.
    pub fn names(self) -> [&'static str; 3] {
        match self {
            Self::LocalOverControl => ["local", "control", "hut_known"],
            Self::RemoteOverControl => ["remote", "control", "hut_unknown"],
            Self::BothOverLocal => ["both", "local", "both_known"],
            Self::BestKnownOverControl => ["best_known", "control", "all"],
            Self::CommonLocal => ["local", "control", "common"],
            Self::CommonRemote => ["remote", "control", "common"],
            Self::CommonBoth => ["both", "control", "common"],
        }
    }

    /// Hours that the question is about, whether they were measured or not.
    pub fn is_about(self, ways: &Ways) -> bool {
        self.pair(ways).is_some()
    }

    pub fn duels(self, ways: &[Ways]) -> Vec<Duel> {
        let duel = |one: &Ways| {
            let (method, control) = self.pair(one)?;
            Some(Duel {
                target: one.own.target,
                method,
                control,
                truth: one.truth?,
            })
        };
        ways.iter().filter_map(duel).collect()
    }

    fn pair(self, ways: &Ways) -> Option<(f64, f64)> {
        let control = ways.own.control?;
        let common = |way: Option<f64>| {
            let is_common = [ways.local, ways.remote, ways.both]
                .iter()
                .all(Option::is_some);
            Some((way.filter(|_| is_common)?, control))
        };
        match self {
            Self::LocalOverControl => Some((ways.local?, control)),
            Self::RemoteOverControl if ways.own.fresh.is_some() => None,
            Self::RemoteOverControl => Some((ways.remote?, control)),
            Self::BothOverLocal => Some((ways.both?, ways.local?)),
            Self::BestKnownOverControl => Some((ways.best_known?, control)),
            Self::CommonLocal => common(ways.local),
            Self::CommonRemote => common(ways.remote),
            Self::CommonBoth => common(ways.both),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::site::{Measured, Told, Version};
    use super::*;
    use crate::domain::{Sha256Digest, UtcInstant};

    const DAYS: i64 = 40;
    const LEAD: u32 = 3;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-11-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    /// Numbers without any order.
    fn noise(valid: i64, salt: i64) -> f64 {
        let mixed = (valid * 7919 + salt * 104_729).rem_euclid(1009);
        mixed as f64 / 504.0 - 1.0
    }

    /// The forecasts are 0, so the measurements are the errors. The month stays empty:
    /// every fourth hour alone has a forecast of the series.
    fn site(measured: impl Fn(i64) -> Option<f64>, instrument: impl Fn(i64) -> u32) -> Site {
        let mut site = Site::default();
        for valid in 0..DAYS * 24 {
            for lead in [1, LEAD] {
                let told = Told {
                    frozen_at: UtcInstant::from(hour(valid - i64::from(lead)).start()),
                    value: 0.0,
                    series: Sha256Digest::of((valid % 4).to_string().as_bytes()),
                };
                site.tell(lead, hour(valid), told);
            }
            let measured = measured(valid).map(|value| Measured {
                observed_at: hour(valid).start().into(),
                value,
                instrument: instrument(valid),
            });
            let since = hour(valid + 1);
            site.learn(hour(valid), Version { since, measured });
        }
        site
    }

    /// In the hut the error is 0.5 of its own one 4 h ago and 0.3 of the other station.
    fn measured_at_hut(valid: i64) -> f64 {
        let mut value = 0.0;
        for back in (0..10).rev() {
            let at = valid - back * 4;
            value = 0.5 * value + 0.3 * noise(at - 4, 1);
        }
        value
    }

    fn cutoffs() -> Vec<UtcHour> {
        (0..DAYS * 24 - i64::from(LEAD)).map(hour).collect()
    }

    fn split() -> Split {
        Split::at(hour(20 * 24)).unwrap()
    }

    fn stand() -> (Site, Site) {
        let hut = site(|valid| Some(measured_at_hut(valid)), |_| 1);
        (hut, site(|valid| Some(noise(valid, 1)), |_| 1))
    }

    #[test]
    fn t15_factors_are_those_that_have_made_the_errors() {
        let (hut, near) = stand();
        let rows = own(&hut, LEAD, &cutoffs(), &Outages::default());
        let found = learn(&hut, &near, &rows, split());
        assert_eq!((found.taught, found.instrument), (476, Some(1)));
        let (of_own, of_near) = found.both.unwrap();
        assert!((of_own - 0.5).abs() < 0.01, "{of_own}");
        assert!((of_near - 0.3).abs() < 0.01, "{of_near}");

        let tried = ways((&hut, &near), &rows, &found, split(), hour(DAYS * 24));
        assert_eq!(tried.len(), 16 * 24 - 3);
        assert_eq!(tried[0].own.cutoff, split().from);
        let duels = Question::BothOverLocal.duels(&tried);
        assert_eq!(duels.len(), tried.len());
        assert!(
            duels
                .iter()
                .all(|one| (one.method - one.truth).abs() < 0.03)
        );
        assert!(Question::RemoteOverControl.duels(&tried).is_empty());
        assert!(tried.iter().all(|one| one.best_known == one.both));
    }

    #[test]
    fn t15_trial_does_not_change_the_factors() {
        let (hut, near) = stand();
        let other = |valid: i64| {
            if valid < 20 * 24 {
                measured_at_hut(valid)
            } else {
                9.0
            }
        };
        let changed = site(|valid| Some(other(valid)), |_| 1);
        let of = |hut: &Site| {
            let rows = own(hut, LEAD, &cutoffs(), &Outages::default());
            learn(hut, &near, &rows, split())
        };
        assert_eq!(of(&hut), of(&changed));
    }

    #[test]
    fn t15_same_errors_have_no_common_answer() {
        let (hut, _) = stand();
        let rows = own(&hut, LEAD, &cutoffs(), &Outages::default());
        let found = learn(&hut, &hut, &rows, split());
        assert_eq!(found.both, None);
        assert_eq!(found.local, found.remote);
        assert!(found.local.is_some());
        // The next one that is there stands in the strategy, but not in the diagnosis.
        let tried = ways((&hut, &hut), &rows, &found, split(), hour(DAYS * 24));
        assert!(tried.iter().all(|one| one.best_known == one.local));
        assert!(Question::BothOverLocal.duels(&tried).is_empty());
        assert!(Question::CommonLocal.duels(&tried).is_empty());
        // Errors that are always zero teach nothing.
        let calm = site(|_| Some(0.0), |_| 1);
        let found = learn(&hut, &calm, &rows, split());
        assert_eq!((found.remote, found.both), (None, None));
    }

    #[test]
    fn t15_way_goes_on_with_what_is_left() {
        let (hut, _) = stand();
        // The other station is silent in the last days, and then the hut is cut off too.
        let near = site(|valid| (valid < 28 * 24).then(|| noise(valid, 1)), |_| 1);
        let usual = own(&hut, LEAD, &cutoffs(), &Outages::default());
        let factors = learn(&hut, &near, &usual, split());
        let outages = Outages::planned(168, split().from, hour(DAYS * 24));
        assert_eq!(outages.starts().next(), Some(hour(25 * 24)));
        let rows = own(&hut, LEAD, &cutoffs(), &outages);
        let tried = ways((&hut, &near), &rows, &factors, split(), hour(DAYS * 24));
        let at = |cutoff: i64| {
            let found = tried.iter().find(|one| one.own.cutoff == hour(cutoff));
            *found.unwrap()
        };
        let before = at(25 * 24);
        assert_eq!(
            (before.best_known, before.local.is_some()),
            (before.both, true)
        );
        let cut_off = at(26 * 24);
        assert_eq!((cut_off.local, cut_off.both), (None, None));
        assert!(cut_off.remote.is_some());
        assert_eq!(cut_off.best_known, cut_off.remote);
        assert!(Question::RemoteOverControl.is_about(&cut_off));
        let alone = at(29 * 24);
        assert_eq!((alone.remote, alone.best_known), (None, Some(0.0)));
        let again = at(33 * 24);
        assert_eq!(again.best_known, again.local);
        assert!(again.local.is_some());
        // Measured in the meantime, but only for the comparison.
        assert!(tried.iter().all(|one| one.truth.is_some()));
    }

    #[test]
    fn t15_outage_does_not_reach_the_month() {
        let mut hut = site(|valid| Some(if valid < 600 { 1.0 } else { 5.0 }), |_| 1);
        for valid in 0..DAYS * 24 {
            let mut told = *hut.told(LEAD, hour(valid)).unwrap();
            told.series = Sha256Digest::of(b"one");
            hut.tell(LEAD, hour(valid), told);
        }
        let outages = Outages::planned(168, hour(24 * 24), hour(DAYS * 24));
        let of = |outages: &Outages| own(&hut, LEAD, &cutoffs(), outages);
        let (usual, cut_off) = (of(&Outages::default()), of(&outages));
        let control = |rows: &[Own], cutoff: usize| rows[cutoff].control;
        // The errors of the outage are not old enough to matter within it.
        assert_eq!(control(&usual, 700), control(&cut_off, 700));
        assert_eq!(control(&usual, 700), Some(1.0));
        assert_eq!(
            (usual[650].fresh.is_some(), cut_off[650].fresh),
            (true, None)
        );
        assert_eq!(usual[..600], cut_off[..600]);
        assert_eq!(usual[776..], cut_off[776..]);

        // What was corrected in the meantime waits too, however old the hours are.
        for valid in 0..500 {
            let measured = Some(Measured {
                observed_at: hour(valid).start().into(),
                value: 2.0,
                instrument: 1,
            });
            let since = hour(650);
            hut.learn(hour(valid), Version { since, measured });
        }
        let of = |outages: &Outages| own(&hut, LEAD, &cutoffs(), outages)[700].control;
        assert_eq!(of(&Outages::default()), Some(2.0));
        assert_eq!(of(&outages), Some(1.0));
    }

    #[test]
    fn t15_replaced_instrument_of_the_neighbour_stays_apart() {
        let (hut, _) = stand();
        let rows = own(&hut, LEAD, &cutoffs(), &Outages::default());
        let of = |replaced: i64| {
            let near = site(
                |valid| Some(noise(valid, 1)),
                |valid| if valid < replaced { 1 } else { 2 },
            );
            let found = learn(&hut, &near, &rows, split());
            let tried = ways((&hut, &near), &rows, &found, split(), hour(DAYS * 24));
            let known = tried.iter().filter(|one| one.near.is_some()).count();
            (
                found.instrument,
                found.taught,
                found.remote.is_some(),
                known,
            )
        };
        assert_eq!(of(25 * 24), (Some(1), 476, true, 25));
        assert_eq!(of(4 * 24), (Some(2), 380, true, 16 * 24 - 3));
        // The new one is there only for a few days of the training.
        assert_eq!(of(15 * 24), (Some(2), 116, false, 16 * 24 - 3));
    }
}
