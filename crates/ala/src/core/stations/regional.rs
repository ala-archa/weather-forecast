//! Correction of a place without a sensor by the fresh errors of the stations around it.

use std::collections::{BTreeMap, BTreeSet};

use super::site::Site;
use super::trial::Duel;
use super::{Split, is_enough};
use crate::domain::UtcHour;

/// Distances at which a station counts half as much as one on the spot.
const FAR_KM: f64 = 10.0;
const FAR_M: f64 = 500.0;
const KM_PER_DEG: f64 = 111.2;

/// Station with what is known about it.
#[derive(Debug, Clone, Copy)]
pub struct Place<'a> {
    pub id: &'a str,
    pub lat: f64,
    pub lon: f64,
    pub height_m: f64,
    /// Name of the river that the place belongs to, if anybody knows.
    pub valley: Option<&'a str>,
    pub site: &'a Site,
}

impl Place<'_> {
    /// From 1 on the spot to 0 far away.
    fn weight_of(&self, other: &Self) -> f64 {
        let north = (other.lat - self.lat) * KM_PER_DEG;
        let middle = self.lat.midpoint(other.lat).to_radians();
        let east = (other.lon - self.lon) * KM_PER_DEG * middle.cos();
        let up = (other.height_m - self.height_m) / FAR_M;
        1.0 / (1.0 + (north * north + east * east) / (FAR_KM * FAR_KM) + up * up)
    }
}

/// What the trial must not know: all measurements of these places.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Withheld<'a> {
    Station(&'a str),
    Valley(&'a str),
}

impl Withheld<'_> {
    fn has(self, place: &Place<'_>) -> bool {
        match self {
            Self::Station(id) => place.id == id,
            Self::Valley(name) => place.valley == Some(name),
        }
    }
}

/// What the regional correction has done at one withheld place.
#[derive(Debug, Clone, PartialEq)]
pub struct Regional {
    pub place: String,
    /// Absent when there was too little to learn from.
    pub factor: Option<f64>,
    /// Cutoffs that the factor comes from.
    pub taught: usize,
    /// Judged cutoffs that have a forecast.
    pub planned: usize,
    /// Against the forecast of the place without any correction.
    pub duels: Vec<Duel>,
}

/// Withholds places, learns the factor of the others and tries it on the withheld ones.
/// Only `as_of` tells what was measured there.
pub fn regional(
    places: &[Place<'_>],
    withheld: Withheld<'_>,
    lead: u32,
    split: Split,
    cutoffs: &[UtcHour],
    as_of: UtcHour,
) -> Vec<Regional> {
    let (hidden, open): (Vec<_>, Vec<_>) = places.iter().partition(|one| withheld.has(one));
    let lesson = Lesson::learn(&open, lead, split, cutoffs);
    let try_at = |place: &&Place<'_>| {
        let mut planned = 0;
        let mut duels = Vec::new();
        for &cutoff in cutoffs.iter().filter(|cutoff| **cutoff >= split.from) {
            let Ok(target) = cutoff.checked_add(i64::from(lead)) else {
                continue;
            };
            let Some(told) = place.site.told(lead, target) else {
                continue;
            };
            planned += 1;
            let error = mean_error(place, &open, cutoff, Some(&lesson.instruments));
            let truth = place.site.known(target, as_of);
            if let (Some(factor), Some(error), Some(truth)) = (lesson.factor, error, truth) {
                duels.push(Duel {
                    target,
                    method: told.value + factor * error,
                    control: told.value,
                    truth: truth.value,
                });
            }
        }
        Regional {
            place: place.id.to_owned(),
            factor: lesson.factor,
            taught: lesson.taught,
            planned,
            duels,
        }
    };
    hidden.iter().map(try_at).collect()
}

/// Instruments that a factor was learned with, by the station.
type Instruments = BTreeMap<String, BTreeSet<u32>>;

struct Lesson {
    factor: Option<f64>,
    taught: usize,
    instruments: Instruments,
}

impl Lesson {
    /// Every open station plays the place without a sensor in turn.
    fn learn(open: &[&Place<'_>], lead: u32, split: Split, cutoffs: &[UtcHour]) -> Self {
        let (mut squares, mut products) = (0.0, 0.0);
        let mut taught = BTreeSet::new();
        let mut instruments = Instruments::new();
        for &cutoff in cutoffs.iter().filter(|cutoff| **cutoff < split.until) {
            let Ok(target) = cutoff.checked_add(i64::from(lead)) else {
                continue;
            };
            for place in open {
                let told = place.site.told(lead, target);
                let truth = place.site.known(target, split.until);
                let (Some(told), Some(truth)) = (told, truth) else {
                    continue;
                };
                let Some(error) = mean_error(place, open, cutoff, None) else {
                    continue;
                };
                squares += error * error;
                products += error * (truth.value - told.value);
                taught.insert(cutoff);
            }
            for place in open {
                if let Some(fresh) = place.site.fresh(cutoff, cutoff) {
                    let known = instruments.entry(place.id.to_owned()).or_default();
                    known.insert(fresh.instrument);
                }
            }
        }
        let is_known = is_enough(&taught) && squares > 0.0;
        Self {
            factor: is_known.then(|| products / squares),
            taught: taught.len(),
            instruments,
        }
    }
}

/// Fresh errors of the other stations, the nearer ones count more. Those of instruments
/// that nothing was learned with stay out.
fn mean_error(
    place: &Place<'_>,
    open: &[&Place<'_>],
    cutoff: UtcHour,
    instruments: Option<&Instruments>,
) -> Option<f64> {
    let (mut sum, mut weights) = (0.0, 0.0);
    for other in open.iter().filter(|other| other.id != place.id) {
        let Some(fresh) = other.site.fresh(cutoff, cutoff) else {
            continue;
        };
        let is_known = |known: &Instruments| {
            let known = known.get(other.id);
            known.is_some_and(|known| known.contains(&fresh.instrument))
        };
        if instruments.is_none_or(is_known) {
            let weight = place.weight_of(other);
            sum += weight * fresh.value;
            weights += weight;
        }
    }
    (weights > 0.0).then(|| sum / weights)
}

#[cfg(test)]
mod tests {
    use super::super::site::{Measured, Told, Version};
    use super::*;
    use crate::domain::{Sha256Digest, UtcInstant};

    const DAYS: i64 = 40;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-11-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    /// The forecast is always 0, so the measurement is the error. The other instrument
    /// stands there since the given hour.
    fn site(measured: impl Fn(i64) -> f64, replaced: i64) -> Site {
        let mut site = Site::default();
        for valid in 0..DAYS * 24 {
            for lead in [1, 3] {
                let told = Told {
                    frozen_at: UtcInstant::from(hour(valid - i64::from(lead)).start()),
                    value: 0.0,
                    series: Sha256Digest::of(b"one"),
                };
                site.tell(lead, hour(valid), told);
            }
            let version = Version {
                since: hour(valid + 1),
                measured: Some(Measured {
                    observed_at: hour(valid).start().into(),
                    value: measured(valid),
                    instrument: if valid < replaced { 1 } else { 2 },
                }),
            };
            site.learn(hour(valid), version);
        }
        site
    }

    fn place<'a>(id: &'a str, valley: &'a str, lat: f64, site: &'a Site) -> Place<'a> {
        Place {
            id,
            lat,
            lon: 74.5,
            height_m: 3000.0,
            valley: Some(valley),
            site,
        }
    }

    fn run(places: &[Place<'_>], withheld: Withheld<'_>) -> Vec<Regional> {
        let cutoffs: Vec<_> = (0..DAYS * 24 - 3).map(hour).collect();
        let split = Split::at(hour(20 * 24)).unwrap();
        regional(places, withheld, 3, split, &cutoffs, hour(DAYS * 24))
    }

    /// Changes with the days, so that the past errors tell something.
    fn wave(valid: i64) -> f64 {
        if valid / 120 % 2 == 0 { 2.0 } else { -2.0 }
    }

    #[test]
    fn t15_withheld_station_teaches_nothing() {
        let (one, two) = (site(wave, 9999), site(|valid| wave(valid) / 2.0, 9999));
        let (far, wild) = (site(wave, 9999), site(|valid| 1000.0 + valid as f64, 9999));
        let of = |last: &Site| {
            let places = [
                place("one", "a", 42.50, &one),
                place("two", "a", 42.55, &two),
                place("three", "b", 42.60, last),
            ];
            let found = run(&places, Withheld::Station("three"));
            assert_eq!(found.len(), 1);
            found.into_iter().next().unwrap()
        };
        let (found, other) = (of(&far), of(&wild));
        assert!(found.factor.is_some());
        assert_eq!((found.factor, found.taught), (other.factor, other.taught));
        assert_eq!(found.planned, 16 * 24 - 3);
        assert_eq!(found.duels.len(), found.planned);
        // The same is told whatever was measured there.
        let told = |found: &Regional| found.duels.iter().map(|one| one.method).collect::<Vec<_>>();
        assert_eq!(told(&found), told(&other));
        assert!(told(&found).iter().any(|one| *one != 0.0));
    }

    #[test]
    fn withheld_valley_takes_all_its_stations_away() {
        let (one, two) = (site(wave, 9999), site(wave, 9999));
        let places = [
            place("one", "a", 42.50, &one),
            place("two", "a", 42.55, &two),
            place("three", "b", 42.60, &one),
            place("four", "b", 42.65, &two),
        ];
        let found = run(&places, Withheld::Valley("a"));
        let names: Vec<_> = found.iter().map(|one| one.place.as_str()).collect();
        assert_eq!(names, ["one", "two"]);
        assert!(found.iter().all(|one| one.factor.is_some()));
        // A single station has nobody to learn from.
        let found = run(&places[..3], Withheld::Valley("a"));
        assert!(
            found
                .iter()
                .all(|one| one.factor.is_none() && one.duels.is_empty())
        );
        assert!(run(&places, Withheld::Valley("c")).is_empty());
    }

    #[test]
    fn t15_factor_comes_only_from_what_was_known_at_the_end_of_the_training() {
        let until = 20 * 24;
        let late = site(|valid| if valid < until { wave(valid) } else { 77.0 }, 9999);
        let usual = site(wave, 9999);
        let third = site(wave, 9999);
        let of = |site: &Site| {
            let places = [
                place("one", "a", 42.50, site),
                place("two", "a", 42.55, site),
                place("three", "b", 42.60, &third),
            ];
            run(&places, Withheld::Station("three")).remove(0).factor
        };
        assert_eq!(of(&usual), of(&late));
        // One hour less than the least number of dates.
        let few = Split::at(hour(until)).unwrap();
        assert_eq!(few.from, hour(until + 96));
        let places = [
            place("one", "a", 42.50, &usual),
            place("two", "a", 42.55, &usual),
        ];
        let open: Vec<_> = places.iter().collect();
        let cutoffs: Vec<_> = (0..DAYS * 24).map(hour).collect();
        // The first cutoff without a fresh error and three targets after the end are lost.
        let taught = |until: i64| {
            let lesson = Lesson::learn(&open, 3, Split::at(hour(until)).unwrap(), &cutoffs);
            (lesson.taught, lesson.factor.is_some())
        };
        assert_eq!(taught(243), (239, false));
        assert_eq!(taught(244), (240, true));
    }

    #[test]
    fn t15_replaced_instrument_was_not_learned() {
        let (old, new) = (site(wave, 9999), site(wave, 25 * 24));
        let third = site(wave, 9999);
        let places = [
            place("one", "a", 42.50, &new),
            place("two", "a", 42.55, &new),
            place("three", "b", 42.60, &third),
        ];
        let found = run(&places, Withheld::Station("three")).remove(0);
        // One more hour: the last error of the old one is still fresh.
        assert_eq!(found.duels.len(), 24 + 1);
        let places = [places[0], place("two", "a", 42.55, &old), places[2]];
        let found = run(&places, Withheld::Station("three")).remove(0);
        assert_eq!(found.duels.len(), found.planned);
    }

    #[test]
    fn nearer_stations_count_more() {
        let site = Site::default();
        let at = |lat: f64, height_m: f64| Place {
            height_m,
            ..place("x", "a", lat, &site)
        };
        let here = at(42.5, 3000.0);
        assert_eq!(here.weight_of(&here), 1.0);
        let near = |found: f64, expected: f64| assert!((found - expected).abs() < 1e-9);
        near(here.weight_of(&at(42.5 + 10.0 / KM_PER_DEG, 3000.0)), 0.5);
        near(here.weight_of(&at(42.5, 2500.0)), 0.5);
        let east = Place {
            lon: 74.5 + 10.0 / KM_PER_DEG / 42.5_f64.to_radians().cos(),
            ..here
        };
        near(here.weight_of(&east), 0.5);
    }
}
