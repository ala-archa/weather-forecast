//! The simple method that a learned model has to beat. It is chosen out of the training
//! alone and kept with the model, so nothing that came later can make it weaker.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::site::Site;
use super::trial::{Duel, misses_no_more};
use super::{is_enough, trial};
use crate::core::learned::Learned;
use crate::domain::UtcHour;

/// Methods with nothing to learn in advance, from the simplest one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Simple {
    /// The forecast itself.
    Raw,
    /// Without the median of its errors in a month.
    Month,
    /// The same by the hour of the day.
    Hour30d,
}

impl Simple {
    pub const ALL: [Self; 3] = [Self::Raw, Self::Month, Self::Hour30d];

    pub fn name(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Month => Learned::Month.id(),
            Self::Hour30d => Learned::Hour30d.id(),
        }
    }

    /// What the method tells at a cutoff. Without enough of the past it is the forecast.
    pub fn told(self, site: &Site, lead: u32, cutoff: UtcHour) -> Option<f64> {
        let target = cutoff.checked_add(i64::from(lead)).ok()?;
        let raw = site.told(lead, target)?.value;
        let way = match self {
            Self::Raw => return Some(raw),
            Self::Month => Learned::Month,
            Self::Hour30d => Learned::Hour30d,
        };
        let error = site.usual_error(way, lead, cutoff, cutoff);
        Some(raw - error.unwrap_or(0.0))
    }
}

/// How a method did in the training.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Tried {
    pub method: Simple,
    pub mae: f64,
    /// It misses no more of the cold than the forecast itself.
    pub is_allowed: bool,
}

/// The control of one lead with everything that it was chosen among.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Control {
    pub method: Simple,
    pub hours: usize,
    pub tried: Vec<Tried>,
}

impl Control {
    /// The least mean absolute error among the allowed methods, all in the same hours
    /// whose measurements were known by the end. Of equal ones the simpler.
    pub fn choose(site: &Site, lead: u32, cutoffs: &[UtcHour], until: UtcHour) -> Option<Self> {
        let duels = |method: Simple| -> Vec<Duel> {
            let duel = |&cutoff: &UtcHour| duel(site, lead, cutoff, until, method, Simple::Raw);
            cutoffs.iter().filter_map(duel).collect()
        };
        let raw = duels(Simple::Raw);
        let known: BTreeSet<UtcHour> = raw.iter().map(|one| one.target).collect();
        if !is_enough(&known) {
            return None;
        }
        let measured = site.measured(until);
        let tried: Option<Vec<Tried>> = Simple::ALL
            .into_iter()
            .map(|method| {
                let duels = duels(method);
                Some(Tried {
                    method,
                    mae: trial::errors(&duels, f64::abs)?.0,
                    is_allowed: misses_no_more(&duels, &measured),
                })
            })
            .collect();
        let tried = tried?;
        let allowed = tried.iter().filter(|one| one.is_allowed);
        // The first of equal ones stays.
        let best = allowed.min_by(|one, other| one.mae.total_cmp(&other.mae))?;
        Some(Self {
            method: best.method,
            hours: raw.len(),
            tried,
        })
    }
}

/// Two methods in one hour, if it was told and its measurement is known at `at`.
fn duel(
    site: &Site,
    lead: u32,
    cutoff: UtcHour,
    at: UtcHour,
    method: Simple,
    control: Simple,
) -> Option<Duel> {
    let target = cutoff.checked_add(i64::from(lead)).ok()?;
    Some(Duel {
        target,
        method: method.told(site, lead, cutoff)?,
        control: control.told(site, lead, cutoff)?,
        truth: site.known(target, at)?.value,
    })
}

/// Controls of all leads that have one.
pub fn controls(site: &Site, cutoffs: &[UtcHour], until: UtcHour) -> BTreeMap<u32, Control> {
    let of = |lead| Some((lead, Control::choose(site, lead, cutoffs, until)?));
    super::LEADS.into_iter().filter_map(of).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::stations::{Measured, Told, Version};
    use crate::domain::{Sha256Digest, UtcInstant};

    const LEAD: u32 = 3;
    const HOURS: i64 = 60 * 24;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-10-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    /// Different at the same hour of every day, so it only spoils the medians by the hour.
    fn noise(valid: i64) -> f64 {
        let wild = (valid as f64 * 12.9898).sin() * 43_758.545;
        6.0 * wild.rem_euclid(1.0) - 3.0
    }

    /// Every hour is measured, known an hour later and told with an error.
    fn site(truth: impl Fn(i64) -> f64, error: impl Fn(i64) -> f64) -> Site {
        let mut site = Site::default();
        for valid in 0..HOURS {
            let told = Told {
                frozen_at: UtcInstant::from(hour(valid - i64::from(LEAD)).start()),
                value: truth(valid) + error(valid),
                series: Sha256Digest::of(b"one"),
            };
            site.tell(LEAD, hour(valid), told);
            let measured = Some(Measured {
                observed_at: hour(valid).start().into(),
                value: truth(valid),
                instrument: 1,
            });
            let since = hour(valid + 1);
            site.learn(hour(valid), Version { since, measured });
        }
        site
    }

    fn choose(site: &Site, until: i64) -> Option<Control> {
        let cutoffs: Vec<UtcHour> = (0..until).map(hour).collect();
        Control::choose(site, LEAD, &cutoffs, hour(until))
    }

    #[test]
    fn control_is_the_simple_method_with_the_least_error() {
        let chosen = |error: fn(i64) -> f64| {
            let control = choose(&site(|_| 5.0, error), HOURS).unwrap();
            assert_eq!(control.tried.len(), 3);
            assert!(control.tried.iter().all(|one| one.is_allowed));
            control.method
        };
        // Equal ones: the simpler stays.
        assert_eq!(chosen(|_| 0.0), Simple::Raw);
        assert_eq!(chosen(|valid| 1.0 + noise(valid)), Simple::Month);
        let by_hour = |valid: i64| (valid % 24) as f64 / 4.0;
        assert_eq!(chosen(by_hour), Simple::Hour30d);
    }

    #[test]
    fn method_that_misses_more_of_the_cold_is_not_allowed() {
        // Too cold in the mean, and right only in the short frost of every fourth day.
        let is_frost = |valid: i64| valid % 96 < 6;
        let truth = move |valid| if is_frost(valid) { -10.5 } else { -5.0 };
        let error = move |valid| if is_frost(valid) { 0.0 } else { -2.0 };
        let control = choose(&site(truth, error), HOURS).unwrap();
        let of = |method| control.tried.iter().find(|one| one.method == method);
        let (raw, month) = (of(Simple::Raw).unwrap(), of(Simple::Month).unwrap());
        assert!(month.mae < raw.mae && !month.is_allowed);
        assert_eq!(control.method, Simple::Raw);
    }

    #[test]
    fn t16_later_hours_do_not_choose_the_control() {
        let until = 40 * 24;
        let early = |valid: i64| {
            if valid < until {
                1.0 + noise(valid)
            } else {
                0.0
            }
        };
        let same = site(|_| 5.0, |valid| 1.0 + noise(valid));
        let other = site(|_| 5.0, early);
        let control = choose(&same, until).unwrap();
        assert_eq!(control.method, Simple::Month);
        // The last target has to be known at the end.
        assert_eq!(control.hours as i64, until - i64::from(LEAD));
        assert_eq!(choose(&other, until).unwrap(), control);
        // The error came to an end, so the whole time would choose another one.
        assert_ne!(choose(&other, HOURS).unwrap(), control);
        assert_eq!(choose(&same, 239), None);
    }
}
