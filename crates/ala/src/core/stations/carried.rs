//! The usual error of the hut taken over to a place that has no history of its own.

use super::Split;
use super::regional::Place;
use super::site::Site;
use super::trial::{Decision, Duel};
use crate::domain::UtcHour;

/// Parts of the error that are taken over. The control takes nothing.
pub const PARTS: [f64; 2] = [0.5, 1.0];

/// What the error of the hut has done at one place, for one part of it.
#[derive(Debug, Clone, PartialEq)]
pub struct Carried {
    /// Judged cutoffs that have a forecast.
    pub planned: usize,
    /// Against the forecast of the place without any correction.
    pub duels: Vec<Duel>,
}

/// Tries every part in the same hours, those where the error of the hut was known. The
/// measurements of the place serve only the comparison, so nothing of it is learned.
pub fn carried(
    hut: &Site,
    place: &Site,
    lead: u32,
    split: Split,
    cutoffs: &[UtcHour],
    as_of: UtcHour,
) -> [Carried; 2] {
    let mut planned = 0;
    let mut cases = Vec::new();
    for &cutoff in cutoffs.iter().filter(|cutoff| **cutoff >= split.from) {
        let Ok(target) = cutoff.checked_add(i64::from(lead)) else {
            continue;
        };
        let Some(told) = place.told(lead, target) else {
            continue;
        };
        planned += 1;
        let error = hut.month(lead, cutoff, cutoff);
        if let (Some(error), Some(truth)) = (error, place.known(target, as_of)) {
            cases.push((target, told.value, error, truth.value));
        }
    }
    PARTS.map(|part| {
        let duel = |&(target, control, error, truth): &(UtcHour, f64, f64, f64)| Duel {
            target,
            method: control - part * error,
            control,
            truth,
        };
        Carried {
            planned,
            duels: cases.iter().map(duel).collect(),
        }
    })
}

/// Decision about a way that is meant for places without a sensor. One valley has one
/// weather and one error of the models, so at least two of them have to be withheld, and
/// every place has to pass.
pub fn conclude(judged: &[(&Place<'_>, Decision)]) -> Decision {
    let has = |decision: Decision| judged.iter().any(|(_, one)| *one == decision);
    let mut valleys: Vec<&str> = judged
        .iter()
        .filter_map(|(place, _)| place.valley)
        .collect();
    valleys.sort_unstable();
    valleys.dedup();
    if has(Decision::Worse) {
        Decision::Worse
    } else if valleys.len() < 2 || has(Decision::Insufficient) {
        Decision::Insufficient
    } else if has(Decision::Refused) {
        Decision::Refused
    } else {
        Decision::Passed
    }
}

#[cfg(test)]
mod tests {
    use super::super::site::{Measured, Told, Version};
    use super::*;
    use crate::domain::Sha256Digest;

    const DAYS: i64 = 40;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-11-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    /// Forecasts that are too warm by the given error at every hour.
    fn site(error: impl Fn(i64) -> f64) -> Site {
        let mut site = Site::default();
        for valid in 0..DAYS * 24 {
            let told = Told {
                frozen_at: hour(valid - 3).start().into(),
                value: error(valid) - 5.0,
                series: Sha256Digest::of(b"one"),
            };
            site.tell(3, hour(valid), told);
            let measured = Some(Measured {
                observed_at: hour(valid).start().into(),
                value: -5.0,
                instrument: 1,
            });
            let since = hour(valid + 1);
            site.learn(hour(valid), Version { since, measured });
        }
        site
    }

    fn run(hut: &Site, place: &Site, until: i64) -> [Carried; 2] {
        let cutoffs: Vec<_> = (0..DAYS * 24 - 3).map(hour).collect();
        let split = Split::at(hour(until)).unwrap();
        carried(hut, place, 3, split, &cutoffs, hour(DAYS * 24))
    }

    #[test]
    fn t15_error_of_the_hut_is_taken_off_in_parts() {
        let [half, whole] = run(&site(|_| 2.0), &site(|_| 1.0), 480);
        assert_eq!((half.planned, whole.planned), (16 * 24 - 3, 16 * 24 - 3));
        assert_eq!(half.duels.len(), half.planned);
        let of = |carried: &Carried| {
            let one = carried.duels[7];
            (one.target, one.method, one.control, one.truth)
        };
        let target = hour(480 + 96 + 7 + 3);
        assert_eq!(of(&half), (target, -5.0, -4.0, -5.0));
        assert_eq!(of(&whole), (target, -6.0, -4.0, -5.0));
    }

    #[test]
    fn t15_withheld_place_teaches_nothing() {
        let hut = site(|_| 2.0);
        let told = |place: &Site| {
            let of = |one: &Carried| {
                let shift = |duel: &Duel| duel.method - duel.control;
                one.duels.iter().map(shift).collect::<Vec<_>>()
            };
            run(&hut, place, 480).each_ref().map(of)
        };
        assert_eq!(
            told(&site(|_| 1.0)),
            told(&site(|valid| (valid % 9) as f64))
        );
        // Without a month of the hut there is no hour for any part, not even the control.
        let [half, whole] = run(&hut, &site(|_| 1.0), 100);
        // The first 240 errors that are old enough are there at the cutoff 332.
        assert_eq!(half.duels.first().unwrap().target, hour(335));
        assert_eq!(half.duels.len(), whole.duels.len());
        assert_eq!(half.planned - half.duels.len(), 332 - 196);
    }

    #[test]
    fn t15_one_valley_proves_nothing() {
        let site = Site::default();
        let place = |valley| Place {
            id: "x",
            lat: 42.5,
            lon: 74.5,
            height_m: 3000.0,
            valley,
            site: &site,
        };
        let (a, b, unknown) = (place(Some("a")), place(Some("b")), place(None));
        use Decision::{Insufficient, Passed, Refused, Worse};
        let of = |judged: &[(&Place<'_>, Decision)]| conclude(judged);
        assert_eq!(of(&[(&a, Passed), (&a, Passed)]), Insufficient);
        assert_eq!(of(&[(&a, Passed), (&unknown, Passed)]), Insufficient);
        assert_eq!(of(&[(&a, Passed), (&b, Passed)]), Passed);
        assert_eq!(of(&[(&a, Passed), (&b, Refused)]), Refused);
        assert_eq!(of(&[(&a, Refused), (&b, Insufficient)]), Insufficient);
        assert_eq!(of(&[(&a, Worse), (&a, Passed)]), Worse);
        assert_eq!(of(&[]), Insufficient);
    }
}
