//! What is known about one station: the forecasts for it and its measurements, each with
//! the time since when it was known.

use std::collections::BTreeMap;

use super::relation::Hourly;
use crate::core::learned::{Learned, PastPair, learned};
use crate::domain::{Sha256Digest, UtcHour, UtcInstant};

/// The measurement of a fresh error is not older at the cutoff.
const FRESH_H: i64 = 2;
/// No error of a month is older, the exact bounds are those of the correction itself.
const MONTH_REACH_H: i64 = 1000;

/// Temperature that was told for one hour before it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Told {
    pub frozen_at: UtcInstant,
    pub value: f64,
    /// The same for all forecasts whose errors may be put together.
    pub series: Sha256Digest,
}

/// Measured temperature that stands for an hour.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measured {
    pub observed_at: UtcInstant,
    pub value: f64,
    /// Number of the instrument at the station, they are not one series.
    pub instrument: u32,
}

/// What was known about an hour from one cutoff on.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Version {
    pub since: UtcHour,
    /// Nothing also when the measurement was withdrawn or found to be bad.
    pub measured: Option<Measured>,
}

/// The last known measurement minus the forecast that was fixed before it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Fresh {
    pub valid: UtcHour,
    pub observed_at: UtcInstant,
    /// Zero is an error too, not a missing one.
    pub value: f64,
    pub instrument: u32,
}

/// Instrument and series of the forecasts that errors come from.
pub type Kind = (u32, Sha256Digest);

/// Forecasts of one composition for one station, and its measurements.
#[derive(Debug, Clone, Default)]
pub struct Site {
    told: BTreeMap<(u32, UtcHour), Told>,
    versions: BTreeMap<UtcHour, Vec<Version>>,
}

impl Site {
    /// Adds a forecast that was made in time.
    pub fn tell(&mut self, lead: u32, valid: UtcHour, told: Told) {
        self.told.insert((lead, valid), told);
    }

    /// Adds what became known about an hour.
    pub fn learn(&mut self, valid: UtcHour, version: Version) {
        let versions = self.versions.entry(valid).or_default();
        versions.push(version);
        versions.sort_by_key(|one| one.since);
    }

    pub fn told(&self, lead: u32, valid: UtcHour) -> Option<&Told> {
        self.told.get(&(lead, valid))
    }

    /// The last version of the measurement at a cutoff. An earlier one does not return
    /// when the last one has nothing.
    pub fn known(&self, valid: UtcHour, at: UtcHour) -> Option<&Measured> {
        let versions = self.versions.get(&valid)?.iter();
        let last = versions.rev().find(|one| one.since <= at)?;
        last.measured.as_ref()
    }

    /// All measurements as they are known at a cutoff.
    pub fn measured(&self, at: UtcHour) -> BTreeMap<UtcHour, f64> {
        let hours = self.versions.keys();
        hours
            .filter_map(|&hour| Some((hour, self.known(hour, at)?.value)))
            .collect()
    }

    /// Errors of one lead, the forecast minus the measurement, and the measurements of the
    /// same hours. Those of other instruments and series stay apart.
    pub fn errors(&self, lead: u32, at: UtcHour) -> BTreeMap<Kind, (Hourly, Hourly)> {
        let mut found = BTreeMap::<Kind, (Hourly, Hourly)>::new();
        for (&(of, valid), told) in &self.told {
            let Some(measured) = self.known(valid, at).filter(|_| of == lead) else {
                continue;
            };
            let kind = (measured.instrument, told.series);
            let (errors, temperatures) = found.entry(kind).or_default();
            errors.insert(valid, told.value - measured.value);
            temperatures.insert(valid, measured.value);
        }
        found
    }

    /// The fresh error at a cutoff out of what was known at `at`, which is earlier when
    /// the station was cut off.
    pub fn fresh(&self, cutoff: UtcHour, at: UtcHour) -> Option<Fresh> {
        let from = UtcInstant::from(cutoff.checked_add(-FRESH_H).ok()?.start());
        let until = UtcInstant::from(cutoff.start());
        (1..=FRESH_H).find_map(|back| {
            let valid = cutoff.checked_add(-back).ok()?;
            let measured = self.known(valid, at)?;
            let told = self.told(1, valid)?;
            let is_fresh = (from..=until).contains(&measured.observed_at);
            (is_fresh && told.frozen_at < measured.observed_at).then_some(Fresh {
                valid,
                observed_at: measured.observed_at,
                value: measured.value - told.value,
                instrument: measured.instrument,
            })
        })
    }

    /// Median error of a month for an hour told at a cutoff, out of what was known at
    /// `at`. It is to be taken from the forecast. Always calculated anew.
    pub fn month(&self, lead: u32, cutoff: UtcHour, at: UtcHour) -> Option<f64> {
        self.usual_error(Learned::Month, lead, cutoff, at)
    }

    /// Like `month`, but found in any of the ways.
    pub fn usual_error(
        &self,
        way: Learned,
        lead: u32,
        cutoff: UtcHour,
        at: UtcHour,
    ) -> Option<f64> {
        let target = cutoff.checked_add(i64::from(lead)).ok()?;
        let series = self.told(lead, target)?.series;
        let oldest = target.checked_add(-MONTH_REACH_H).ok()?;
        let pairs = self.told.range((lead, oldest)..(lead, target));
        let pairs: Vec<PastPair> = pairs
            .filter(|(_, told)| told.series == series)
            .filter_map(|(&(_, valid), told)| {
                Some(PastPair {
                    valid,
                    ready_at: told.frozen_at,
                    forecast: told.value,
                    measured: self.known(valid, at)?.value,
                })
            })
            .collect();
        learned(way, target, cutoff, &pairs).bias
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cutoff(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn instant(number: i64, seconds: i64) -> UtcInstant {
        let hour = UtcInstant::from(cutoff(number).start());
        hour.shifted(seconds).unwrap()
    }

    fn told(number: i64, value: f64) -> Told {
        Told {
            frozen_at: instant(number, 60),
            value,
            series: Sha256Digest::of(b"one"),
        }
    }

    fn version(since: i64, observed: Option<(i64, i64, f64)>) -> Version {
        Version {
            since: cutoff(since),
            measured: observed.map(|(hour, seconds, value)| Measured {
                observed_at: instant(hour, seconds),
                value,
                instrument: 1,
            }),
        }
    }

    #[test]
    fn t15_fresh_error_is_the_last_one_that_was_known() {
        let mut site = Site::default();
        for valid in 7..=10 {
            site.tell(1, cutoff(valid), told(valid - 1, -5.0));
            let value = -5.0 + valid as f64;
            site.learn(cutoff(valid), version(valid + 1, Some((valid, 30, value))));
        }
        let fresh = |now, at| site.fresh(cutoff(now), cutoff(at));
        let found = fresh(10, 10).unwrap();
        assert_eq!((found.valid, found.value), (cutoff(9), 9.0));
        // The window of the hour itself is still open, whatever is known later.
        assert_eq!(fresh(10, 12).unwrap().valid, cutoff(9));
        // An hour before is as good within two hours, but not an older one.
        assert_eq!(fresh(10, 9).unwrap().valid, cutoff(8));
        assert_eq!(fresh(10, 8), None);

        // Measured a moment more than two hours before the cutoff.
        let mut old = site.clone();
        old.learn(cutoff(8), version(9, Some((8, -1, 1.0))));
        assert_eq!(old.fresh(cutoff(10), cutoff(9)), None);
        old.learn(cutoff(8), version(9, Some((8, 0, 1.0))));
        assert_eq!(old.fresh(cutoff(10), cutoff(9)).unwrap().value, 6.0);

        // No error is not an error of zero.
        site.learn(cutoff(9), version(10, Some((9, 30, -5.0))));
        assert_eq!(site.fresh(cutoff(10), cutoff(10)).unwrap().value, 0.0);
        site.told.clear();
        assert_eq!(site.fresh(cutoff(10), cutoff(10)), None);
    }

    #[test]
    fn t15_forecast_after_the_measurement_has_no_fresh_error() {
        let mut site = Site::default();
        let measured = Some((9, -600, 3.0));
        site.learn(cutoff(9), version(10, measured));
        let mut late = told(8, 0.0);
        late.frozen_at = instant(9, -600);
        site.tell(1, cutoff(9), late);
        assert_eq!(site.fresh(cutoff(10), cutoff(10)), None);
        late.frozen_at = instant(9, -601);
        site.tell(1, cutoff(9), late);
        assert_eq!(site.fresh(cutoff(10), cutoff(10)).unwrap().value, 3.0);
    }

    #[test]
    fn t15_withdrawn_measurement_does_not_return() {
        let mut site = Site::default();
        site.learn(cutoff(5), version(20, None));
        site.learn(cutoff(5), version(6, Some((5, 0, 1.0))));
        site.learn(cutoff(5), version(9, Some((5, 0, 2.0))));
        let known = |at| site.known(cutoff(5), cutoff(at)).map(|one| one.value);
        assert_eq!([5, 6, 8].map(known), [None, Some(1.0), Some(1.0)]);
        assert_eq!([9, 19, 20].map(known), [Some(2.0), Some(2.0), None]);
        assert_eq!(site.measured(cutoff(9)).len(), 1);
        assert!(site.measured(cutoff(20)).is_empty());
    }

    #[test]
    fn t15_month_knows_only_what_had_come_by_then() {
        let mut site = Site::default();
        for valid in 0..=600 {
            site.tell(3, cutoff(valid), told(valid - 3, 2.0));
            // From the hour 300 on the errors are other ones.
            let measured = if valid < 300 { 1.0 } else { -3.0 };
            site.learn(
                cutoff(valid),
                version(valid + 1, Some((valid, 0, measured))),
            );
        }
        let month = |at| site.month(3, cutoff(597), cutoff(at));
        // The hours up to 504 are old enough, 300 of them and 205 more.
        assert_eq!(month(597), Some(1.0));
        assert_eq!(site.month(6, cutoff(594), cutoff(594)), None);
        // Cut off since the hour 239 there are 239 hours, one less than needed.
        assert_eq!((month(239), month(240)), (None, Some(1.0)));

        // A forecast of another series has no part in it.
        let mut other = told(0, 9.0);
        other.series = Sha256Digest::of(b"other");
        for valid in 0..=265 {
            site.tell(3, cutoff(valid), other);
        }
        assert_eq!(site.month(3, cutoff(597), cutoff(597)), None);
        site.tell(3, cutoff(265), told(262, 2.0));
        assert_eq!(site.month(3, cutoff(597), cutoff(597)), Some(5.0));
    }
}
