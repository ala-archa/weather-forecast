//! Shares of an event against those of the control, and what may be concluded from them.
//! The rules were written down in `reports/W23.md` before the first result.
//!
//! The best conclusion that is possible is a reason to look at the candidate separately.
//! Nothing is switched on by it.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::limits::{are_shares, exact_sum, exceeds, is_signal, reaches};
use super::score::{Period, SampleKind};
use super::stations::interval_of_spells;
use crate::domain::{UtcHour, UtcOffset};

/// Independent days and complete episodes that a conclusion needs.
const LEAST: usize = 30;
/// Share of the error of the control that a candidate has to save.
const LEAST_GAIN: f64 = 0.03;
/// Greatest share by which the error may grow in a part of the cases.
const MOST_LOSS: f64 = 0.05;
/// Shares from this one on are signals.
pub const MAIN_CUT: f64 = 0.20;
const BINS: usize = 10;
const DAY_H: i64 = 24;

/// One planned date of an event at one distance from the forecast. Shares are only those
/// that were there in time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DayCase {
    pub candidate: Option<f64>,
    pub control: Option<f64>,
    pub truth: Option<bool>,
    /// Nothing is absent among the measurements. An event is often known without that.
    pub is_full: bool,
}

/// By the start of the outing, so that a date never counts twice.
pub type DayCases = BTreeMap<UtcHour, DayCase>;

/// A date with both shares.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DayPair {
    pub start: UtcHour,
    pub candidate: f64,
    pub control: f64,
    /// The candidate has none of its own and got that of the control.
    pub is_returned: bool,
    pub truth: Option<bool>,
    pub is_full: bool,
}

/// The dates of a sample. What stands in for an absent share does not depend on the
/// measurements.
pub fn day_pairs(sample: SampleKind, cases: &DayCases) -> Vec<DayPair> {
    let sound = |share: Option<f64>| share.filter(|one| are_shares(&[*one]));
    let pair = |(start, case): (&UtcHour, &DayCase)| {
        let control = sound(case.control)?;
        let own = sound(case.candidate);
        let candidate = match sample {
            SampleKind::Service => own.unwrap_or(control),
            SampleKind::Paired => own?,
        };
        Some(DayPair {
            start: *start,
            candidate,
            control,
            is_returned: own.is_none(),
            truth: case.truth,
            is_full: case.is_full,
        })
    };
    cases.iter().filter_map(pair).collect()
}

/// Mean squares of the errors of the shares.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Brier {
    pub candidate: f64,
    pub control: f64,
}

impl Brier {
    /// Nothing without a single known outcome.
    pub fn of(pairs: &[DayPair]) -> Option<Self> {
        let known: Vec<_> = pairs
            .iter()
            .filter_map(|one| Some((one, one.truth?)))
            .collect();
        let mean = |share: fn(&DayPair) -> f64| {
            let errors = known.iter().map(|(one, truth)| error(share(one), *truth));
            exact_sum(errors) / known.len() as f64
        };
        (!known.is_empty()).then(|| Self {
            candidate: mean(|one| one.candidate),
            control: mean(|one| one.control),
        })
    }

    /// Candidate minus control.
    pub fn delta(&self) -> f64 {
        self.candidate - self.control
    }

    /// Share of the error of the control that is gone. Nothing when it had none.
    pub fn gain(&self) -> Option<f64> {
        (self.control > 0.0).then(|| 1.0 - self.candidate / self.control)
    }
}

fn error(share: f64, truth: bool) -> f64 {
    (share - f64::from(u8::from(truth))).powi(2)
}

/// Shares between two tenths.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Bin {
    pub count: usize,
    pub events: usize,
    sum: f64,
}

impl Bin {
    pub fn mean(&self) -> Option<f64> {
        (self.count > 0).then(|| self.sum / self.count as f64)
    }

    pub fn frequency(&self) -> Option<f64> {
        ratio(self.events, self.count)
    }
}

/// The lower edge belongs to a bin, 1 belongs to the last one.
pub fn bins(told: impl IntoIterator<Item = (f64, bool)>) -> [Bin; BINS] {
    let mut found = [Bin::default(); BINS];
    for (share, truth) in told {
        // A tenth such as 0.3 is a little less than itself times ten.
        let place = ((share * BINS as f64 + 1e-9) as usize).min(BINS - 1);
        if let Some(bin) = found.get_mut(place) {
            bin.count += 1;
            bin.events += usize::from(truth);
            bin.sum += share;
        }
    }
    found
}

fn ratio(part: usize, whole: usize) -> Option<f64> {
    (whole > 0).then(|| part as f64 / whole as f64)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Signals {
    pub hits: usize,
    pub false_alarms: usize,
    pub misses: usize,
    pub quiet: usize,
}

impl Signals {
    pub fn of(told: impl IntoIterator<Item = (f64, bool)>, cut: f64) -> Self {
        let mut found = Self::default();
        for (share, truth) in told {
            let Some(is_signal) = is_signal(share, cut) else {
                continue;
            };
            *match (is_signal, truth) {
                (true, true) => &mut found.hits,
                (true, false) => &mut found.false_alarms,
                (false, true) => &mut found.misses,
                (false, false) => &mut found.quiet,
            } += 1;
        }
        found
    }

    /// Among the events.
    pub fn missed_share(&self) -> Option<f64> {
        ratio(self.misses, self.hits + self.misses)
    }

    /// Among the signals.
    pub fn false_share(&self) -> Option<f64> {
        ratio(self.false_alarms, self.hits + self.false_alarms)
    }
}

/// Events among so many dates with the highest shares, the earlier of two equal ones
/// first. Only for looking back: nobody knows the whole period ahead.
pub fn found_at_quota(told: &[(UtcHour, f64, bool)], quota: usize) -> usize {
    let mut order: Vec<_> = told.iter().collect();
    order.sort_by(|one, other| other.1.total_cmp(&one.1).then(one.0.cmp(&other.0)));
    order.iter().take(quota).filter(|one| one.2).count()
}

/// How many more events the candidate has found than the control, when not every outcome
/// is known. The bounds are of what is possible, not a confidence interval.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct HitChange {
    /// Among the events that are known, also on the days with gaps.
    pub known: i64,
    pub lower: i64,
    pub upper: i64,
    /// Dates that the control has a signal for and the candidate has none.
    pub withdrawn: Vec<UtcHour>,
    pub added: Vec<UtcHour>,
}

impl HitChange {
    pub fn of(pairs: &[DayPair], cut: f64) -> Self {
        let mut found = Self::default();
        for one in pairs {
            let signals = (is_signal(one.candidate, cut), is_signal(one.control, cut));
            let change = match signals {
                (Some(false), Some(true)) => {
                    found.withdrawn.push(one.start);
                    -1
                }
                (Some(true), Some(false)) => {
                    found.added.push(one.start);
                    1
                }
                _ => continue,
            };
            let (known, lower, upper) = match one.truth {
                Some(true) => (change, change, change),
                Some(false) => (0, 0, 0),
                None => (0, change.min(0), change.max(0)),
            };
            found.known += known;
            found.lower += lower;
            found.upper += upper;
        }
        found
    }
}

/// Dates in a row with the event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Episode {
    pub first: UtcHour,
    pub last: UtcHour,
    /// It is known that there was no event on the days around it.
    pub is_complete: bool,
}

/// `truths` has every planned date, those with an unknown outcome too.
pub fn episodes(truths: &BTreeMap<UtcHour, Option<bool>>) -> Vec<Episode> {
    let near = |day: UtcHour, days: i64| {
        let other = day.checked_add(days * DAY_H).ok()?;
        truths.get(&other).copied().flatten()
    };
    let mut found: Vec<Episode> = Vec::new();
    for (&day, truth) in truths {
        if *truth != Some(true) {
            continue;
        }
        let is_closed = near(day, 1) == Some(false);
        match found.last_mut() {
            Some(one) if near(day, -1) == Some(true) => {
                one.last = day;
                one.is_complete = is_closed && near(one.first, -1) == Some(false);
            }
            _ => found.push(Episode {
                first: day,
                last: day,
                is_complete: is_closed && near(day, -1) == Some(false),
            }),
        }
    }
    found
}

/// What the signals of one method have done with the complete episodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EpisodeMisses {
    /// No signal for the first date.
    pub start: usize,
    /// No signal for any date.
    pub whole: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EpisodeScore {
    /// Complete and with both shares for every date.
    pub compared: usize,
    pub incomplete: usize,
    /// Complete, but some date has no pair.
    pub uncovered: usize,
    pub candidate: EpisodeMisses,
    pub control: EpisodeMisses,
    /// The same with the uncovered ones, whose dates without a pair have no signal.
    pub worst_candidate: EpisodeMisses,
    pub worst_control: EpisodeMisses,
}

impl EpisodeScore {
    pub fn of(sample: SampleKind, cases: &DayCases, cut: f64) -> Self {
        let truths = cases.iter().map(|(start, one)| (*start, one.truth));
        let pairs = day_pairs(sample, cases).into_iter();
        let pairs: BTreeMap<_, _> = pairs.map(|one| (one.start, one)).collect();
        let mut found = Self::default();
        for episode in episodes(&truths.collect()) {
            if !episode.is_complete {
                found.incomplete += 1;
                continue;
            }
            let dates = cases.range(episode.first..=episode.last);
            let dates: Vec<_> = dates.map(|(start, _)| pairs.get(start)).collect();
            let misses = |share: fn(&DayPair) -> f64| {
                let has_signal = |one: &Option<&DayPair>| {
                    one.and_then(|one| is_signal(share(one), cut)) == Some(true)
                };
                EpisodeMisses {
                    start: usize::from(!dates.first().is_some_and(has_signal)),
                    whole: usize::from(!dates.iter().any(has_signal)),
                }
            };
            let candidate = misses(|one| one.candidate);
            let control = misses(|one| one.control);
            found.worst_candidate.add(candidate);
            found.worst_control.add(control);
            if dates.iter().all(Option::is_some) {
                found.compared += 1;
                found.candidate.add(candidate);
                found.control.add(control);
            } else {
                found.uncovered += 1;
            }
        }
        found
    }
}

impl EpisodeMisses {
    fn add(&mut self, other: Self) {
        self.start += other.start;
        self.whole += other.whole;
    }
}

/// Everything that a conclusion about one candidate looks at. No event and no distance
/// can be left out.
#[derive(Debug, Clone, Copy)]
pub struct Trial<'a> {
    /// The code, the settings, the period and the rules were fixed before it began.
    pub is_registered: bool,
    /// Wind or cold of the next day.
    pub main: &'a DayCases,
    pub wind: &'a DayCases,
    pub cold: &'a DayCases,
    /// Wind or cold of the second and of the third day.
    pub later: [&'a DayCases; 2],
    /// Tells which season a case belongs to.
    pub local: UtcOffset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortage {
    NotRegistered,
    /// Independent days with all measurements.
    Days(usize),
    Episodes(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Violation {
    /// There is nothing to improve.
    FaultlessControl,
    SmallGain,
    /// The difference may be a chance.
    NotProven,
    GreaterError,
    MoreMisses,
    /// More may have been missed on the days with gaps.
    LossPossible,
    MoreMissedStarts,
    MoreMissedEpisodes,
}

impl fmt::Display for Shortage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRegistered => f.write_str("the period was not registered before it began"),
            Self::Days(count) => write!(f, "{count} independent days of {LEAST}"),
            Self::Episodes(count) => write!(f, "{count} complete episodes of {LEAST}"),
        }
    }
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::FaultlessControl => "the control has no error",
            Self::SmallGain => "the error is not smaller by 3 %",
            Self::NotProven => "the interval of the difference is not below zero",
            Self::GreaterError => "the error is greater by more than 5 %",
            Self::MoreMisses => "more events are missed",
            Self::LossPossible => "a loss on the days with gaps is not excluded",
            Self::MoreMissedStarts => "more episodes have no signal at their start",
            Self::MoreMissedEpisodes => "more whole episodes are missed",
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conclusion {
    NotEnough,
    KeepControl,
    /// The candidate stays in the shadow or off all the same.
    LookSeparately,
}

impl Conclusion {
    pub fn name(self) -> &'static str {
        match self {
            Self::NotEnough => "not_enough_data",
            Self::KeepControl => "keep_control",
            Self::LookSeparately => "reason_for_a_separate_look",
        }
    }
}

/// Only [`judge`] makes it, and the conclusion follows from what was found.
#[derive(Debug, Clone, PartialEq)]
pub struct Verdict {
    shortages: Vec<(&'static str, Shortage)>,
    violations: Vec<(&'static str, Violation)>,
    blocks: usize,
    interval: Option<(f64, f64)>,
}

impl Verdict {
    pub fn conclusion(&self) -> Conclusion {
        if !self.shortages.is_empty() {
            Conclusion::NotEnough
        } else if !self.violations.is_empty() {
            Conclusion::KeepControl
        } else {
            Conclusion::LookSeparately
        }
    }

    /// With the names of the parts of the cases.
    pub fn shortages(&self) -> &[(&'static str, Shortage)] {
        &self.shortages
    }

    /// Known even when there is not enough to conclude.
    pub fn violations(&self) -> &[(&'static str, Violation)] {
        &self.violations
    }

    /// Blocks of five days, those of one episode together.
    pub fn blocks(&self) -> usize {
        self.blocks
    }

    /// Of the difference of the errors of the main cases, 95 %.
    pub fn interval(&self) -> Option<(f64, f64)> {
        self.interval
    }
}

/// Everything is asked of the service. The cases that both methods have decide nothing.
pub fn judge(trial: &Trial<'_>) -> Verdict {
    let mut verdict = Verdict {
        shortages: Vec::new(),
        violations: Vec::new(),
        blocks: 0,
        interval: None,
    };
    if !trial.is_registered {
        let shortage = ("trial", Shortage::NotRegistered);
        verdict.shortages.push(shortage);
    }
    let [second, third] = trial.later;
    let seasons = by_season(trial.main, trial.local);
    let parts = [
        ("main", trial.main),
        ("wind", trial.wind),
        ("cold", trial.cold),
        ("second_day", second),
        ("third_day", third),
    ];
    let seasons = seasons.iter().map(|(season, cases)| (season.name(), cases));
    for (name, cases) in parts.into_iter().chain(seasons) {
        verdict.look_at(name, cases);
    }
    verdict.look_at_gain(trial.main);
    verdict
}

/// Seasons are never put together: an event that one of them lacks would be hidden.
fn by_season(cases: &DayCases, local: UtcOffset) -> BTreeMap<Period, DayCases> {
    let mut found = BTreeMap::<_, DayCases>::new();
    for (start, case) in cases {
        let [_, _, season] = Period::of(*start, local);
        found.entry(season).or_default().insert(*start, *case);
    }
    found
}

fn full_pairs(cases: &DayCases) -> Vec<DayPair> {
    let mut pairs = day_pairs(SampleKind::Service, cases);
    pairs.retain(|one| one.is_full && one.truth.is_some());
    pairs
}

/// Days of one episode are one weather and count once.
fn independent_days(pairs: &[DayPair]) -> usize {
    let bad: BTreeSet<_> = pairs
        .iter()
        .filter(|one| one.truth == Some(true))
        .map(|one| one.start)
        .collect();
    let goes_on = |one: &&DayPair| {
        let before = one.start.checked_add(-DAY_H);
        bad.contains(&one.start) && before.is_ok_and(|before| bad.contains(&before))
    };
    pairs.len() - pairs.iter().filter(goes_on).count()
}

/// What the cases of one event lack for a conclusion, as a whole and in every season.
pub fn data_shortages(cases: &DayCases, local: UtcOffset) -> Vec<(&'static str, Shortage)> {
    let seasons = by_season(cases, local);
    let seasons = seasons.iter().map(|(season, cases)| (season.name(), cases));
    let parts = [("main", cases)].into_iter().chain(seasons);
    let lacks = |(name, cases)| shortages(cases).into_iter().map(move |one| (name, one));
    parts.flat_map(lacks).collect()
}

fn shortages(cases: &DayCases) -> Vec<Shortage> {
    let days = independent_days(&full_pairs(cases));
    let episodes = EpisodeScore::of(SampleKind::Service, cases, MAIN_CUT).compared;
    let lacks = [
        (days, Shortage::Days(days)),
        (episodes, Shortage::Episodes(episodes)),
    ];
    let lacks = lacks.into_iter().filter(|(count, _)| *count < LEAST);
    lacks.map(|(_, one)| one).collect()
}

impl Verdict {
    /// What is asked of every part of the cases.
    fn look_at(&mut self, name: &'static str, cases: &DayCases) {
        let full = full_pairs(cases);
        let lacks = shortages(cases).into_iter().map(|one| (name, one));
        self.shortages.extend(lacks);
        let episodes = EpisodeScore::of(SampleKind::Service, cases, MAIN_CUT);
        let is_greater = |brier: Brier| exceeds(brier.candidate, brier.control * (1.0 + MOST_LOSS));
        let hits = HitChange::of(&day_pairs(SampleKind::Service, cases), MAIN_CUT);
        let (candidate, control) = (episodes.worst_candidate, episodes.worst_control);
        let found = [
            (
                Brier::of(&full).is_some_and(is_greater),
                Violation::GreaterError,
            ),
            (hits.known < 0, Violation::MoreMisses),
            (hits.lower < 0, Violation::LossPossible),
            (candidate.start > control.start, Violation::MoreMissedStarts),
            (
                candidate.whole > control.whole,
                Violation::MoreMissedEpisodes,
            ),
        ];
        let found = found.into_iter().filter(|(is_so, _)| *is_so);
        self.violations.extend(found.map(|(_, one)| (name, one)));
    }

    fn look_at_gain(&mut self, cases: &DayCases) {
        let full = full_pairs(cases);
        let truths = cases.iter().map(|(start, one)| (*start, one.truth));
        let spells: Vec<_> = episodes(&truths.collect())
            .iter()
            .map(|one| (one.first, one.last))
            .collect();
        if let Some((from, _)) = cases.first_key_value() {
            let dated: Vec<_> = full.iter().map(|one| (one.start, *one)).collect();
            (self.blocks, self.interval) =
                interval_of_spells(*from, &dated, &spells, |drawn: &[&DayPair]| {
                    let drawn: Vec<_> = drawn.iter().map(|one| **one).collect();
                    Brier::of(&drawn).map(|one| one.delta())
                });
        }
        let gain = Brier::of(&full).map(|brier| brier.gain());
        let mut add = |violation| self.violations.push(("main", violation));
        match gain {
            None => {}
            Some(None) => add(Violation::FaultlessControl),
            Some(Some(gain)) if !reaches(gain, LEAST_GAIN) => add(Violation::SmallGain),
            Some(Some(_)) => {}
        }
        if self.interval.is_none_or(|(_, upper)| upper >= 0.0) {
            self.violations.push(("main", Violation::NotProven));
        }
    }
}
