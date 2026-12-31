//! Dates that the simple rules have chosen, against the first date. Nothing stands in for
//! an absent share or choice, and no refusal counts as a good day.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use ala::core::{Review, choose_date, is_second_better, review, saved_outings};
use ala::domain::UtcSecond;
use ala::store::{Chosen, OutingChoice, Phase};

use super::facts::{STEP, main_hours};
use super::scores::{Compared, METHODS, Series};
use super::{Absent, DAY_H, Decision, Findings, MAIN, Slot, cell, quoted};

/// Every third evening is a calendar of its own: their dates do not overlap.
const PHASES: i64 = 3;

pub fn rows(found: &Findings) -> String {
    let mut text = "candidate,policy,phase,cutoff,plan,code,reason,chosen,date,\
                    first_date,score_1,score_2,score_3,fixed_at\n"
        .to_owned();
    for one in &found.decisions {
        let choice = &one.choice;
        let (chosen, date) = match choice.chosen {
            Chosen::Date(start) => ("date", Some(start)),
            Chosen::Refused => ("refused", None),
            Chosen::Missing => ("missing", None),
            Chosen::NotReviewed(start) => ("not_reviewed", Some(start)),
        };
        let score = |place: usize| cell(choice.scores.get(place).and_then(|one| one.1));
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{},{chosen},{},{},{},{},{},{}",
            choice.candidate,
            choice.policy,
            match choice.phase {
                Phase::First => "first",
                Phase::Review => "review",
            },
            choice.cutoff,
            choice.plan,
            one.absent.as_ref().map_or("ok", Absent::code),
            quoted(one.absent.as_ref().map_or("", Absent::reason)),
            cell(date),
            cell(choice.scores.first().map(|one| one.0)),
            score(0),
            score(1),
            score(2),
            cell(one.fixed_at),
        );
    }
    text
}

impl Findings {
    /// Wind and cold of the outing that starts then, only of a full day.
    fn factors_of(&self, start: UtcSecond) -> Option<[bool; 2]> {
        self.facts(main_hours(start)?)?.factors()
    }

    /// Wind or cold, also of a day with gaps.
    fn is_bad(&self, start: UtcSecond) -> Option<bool> {
        let facts = self.facts(main_hours(start)?)?;
        facts.about("wind_or_cold", STEP).0
    }

    fn is_over(&self, start: UtcSecond) -> bool {
        main_hours(start).is_some_and(|hours| self.facts(hours).is_some())
    }
}

impl Decision {
    /// The three dates with their scores. Nothing when one has none.
    fn scores(&self) -> Option<[(UtcSecond, f64); 3]> {
        if self.absent.is_some() {
            return None;
        }
        let scores = self.choice.scores.iter();
        let scores: Vec<_> = scores
            .map(|(start, score)| Some((*start, (*score)?)))
            .collect::<Option<_>>()?;
        scores.try_into().ok()
    }
}

/// What the choices of a rule have come to.
#[derive(Default)]
struct Tally {
    planned: usize,
    /// Without the scores of all three dates.
    missing: usize,
    refused: usize,
    /// Refusals although one of the dates was good, on the full days only.
    refused_good: usize,
    refused_full: usize,
    /// Chosen, with everything measured on all three dates.
    full: usize,
    moved: usize,
    dates: BTreeSet<UtcSecond>,
    /// Outings with any factor, with both, with wind and with cold: those of the first
    /// date, of the chosen one and of the lowest score without any limit.
    first: [usize; 4],
    chosen: [usize; 4],
    lowest: [usize; 4],
    better: usize,
    worse: usize,
    new_factor: usize,
    /// As many factors as on the first date, but others.
    swapped: usize,
    /// How often the first date and the rule have taken a date, whatever is known of it.
    taken: BTreeMap<UtcSecond, [u32; 2]>,
}

fn add(counts: &mut [usize; 4], [wind, cold]: [bool; 2]) {
    for (count, is_so) in counts
        .iter_mut()
        .zip([wind || cold, wind && cold, wind, cold])
    {
        *count += usize::from(is_so);
    }
}

impl Tally {
    fn count(&mut self, found: &Findings, one: &Decision) {
        self.planned += 1;
        let Some(scores) = one.scores() else {
            self.missing += 1;
            return;
        };
        if !scores.iter().all(|(start, _)| found.is_over(*start)) {
            return;
        }
        let facts = scores.map(|(start, _)| found.factors_of(start));
        let [Some(first), Some(second), Some(third)] = facts else {
            if let Chosen::Date(chosen) = one.choice.chosen {
                self.take(scores[0].0, chosen);
            }
            self.refused += usize::from(one.choice.chosen == Chosen::Refused);
            return;
        };
        let facts = [first, second, third];
        match one.choice.chosen {
            Chosen::Refused => {
                self.refused += 1;
                self.refused_full += 1;
                self.refused_good += usize::from(facts.contains(&[false; 2]));
            }
            Chosen::Date(start) => {
                self.take(scores[0].0, start);
                let place = scores.iter().position(|one| one.0 == start);
                let Some(chosen) = place.and_then(|place| facts.get(place)) else {
                    return;
                };
                self.full += 1;
                self.moved += usize::from(place != Some(0));
                self.dates.insert(start);
                add(&mut self.first, first);
                add(&mut self.chosen, *chosen);
                let count = |one: [bool; 2]| one.iter().filter(|one| **one).count();
                let (old, new) = (count(first), count(*chosen));
                self.better += usize::from(old > 0 && new == 0);
                self.worse += usize::from(old == 0 && new > 0);
                let is_new = first.iter().zip(chosen).any(|(old, new)| *new && !*old);
                self.new_factor += usize::from(is_new);
                self.swapped += usize::from(old == new && first != *chosen);
            }
            Chosen::Missing | Chosen::NotReviewed(_) => return,
        }
        // Scores of the simple rules are not shares and have no refusal to compare with.
        let lowest = choose_date(scores.map(|one| Some(one.1)), 0.0);
        if let Some(facts) = lowest.and_then(|place| facts.get(place)) {
            add(&mut self.lowest, *facts);
        }
    }

    fn take(&mut self, first: UtcSecond, chosen: UtcSecond) {
        self.taken.entry(first).or_default()[0] += 1;
        self.taken.entry(chosen).or_default()[1] += 1;
    }
}

/// Every rule on all evenings and on every third one.
pub fn policies(found: &Findings) -> String {
    let mut tallies = BTreeMap::<_, Tally>::new();
    for one in &found.decisions {
        let OutingChoice {
            candidate,
            policy,
            cutoff,
            ..
        } = &one.choice;
        if one.choice.phase != Phase::First {
            continue;
        }
        let calendar = cutoff.start().unix() / 3600 / DAY_H % PHASES;
        for calendar in ["all".to_owned(), calendar.to_string()] {
            let key = (candidate, policy, calendar);
            tallies.entry(key).or_default().count(found, one);
        }
    }
    let four = |prefix: &str| {
        ["any", "both", "wind", "cold"]
            .map(|name| format!("{prefix}_{name}"))
            .join(",")
    };
    let mut text = format!(
        "candidate,policy,evenings,n_planned,n_missing,n_refused,n_refused_full,\
         n_refused_with_a_good_date,n_full,n_moved,n_dates,{},{},{},better,worse,new_factor,\
         swapped,n_all,saved_lower,saved_upper\n",
        four("first"),
        four("chosen"),
        four("lowest")
    );
    for ((candidate, policy, calendar), one) in tallies {
        let counts = |counts: [usize; 4]| counts.map(|count| count.to_string()).join(",");
        let taken = one.taken.iter();
        let (lower, upper) = saved_outings(taken.map(|(start, n)| (*n, found.is_bad(*start))));
        let _ = writeln!(
            text,
            "{candidate},{policy},{calendar},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},\
             {lower},{upper}",
            one.planned,
            one.missing,
            one.refused,
            one.refused_full,
            one.refused_good,
            one.full,
            one.moved,
            one.dates.len(),
            counts(one.first),
            counts(one.chosen),
            counts(one.lowest),
            one.better,
            one.worse,
            one.new_factor,
            one.swapped,
            one.taken.values().map(|one| one[0]).sum::<u32>(),
        );
    }
    text
}

/// The second look at a later date. A date that stays because nothing could be compared
/// is not a reviewed one.
pub fn reviews(found: &Findings) -> String {
    #[derive(Default)]
    struct Count {
        planned: usize,
        waiting: usize,
        unavailable: usize,
        reviewed: usize,
        changed: usize,
        full: usize,
        bad: [usize; 3],
    }
    let reviews: BTreeMap<_, _> = found
        .decisions
        .iter()
        .filter(|one| one.choice.phase == Phase::Review)
        .map(|one| {
            let choice = &one.choice;
            ((&choice.candidate, &choice.policy, choice.plan), one)
        })
        .collect();
    // Only this rule has a second evening.
    let reviewed = |one: &&Decision| {
        one.choice.phase == Phase::First && one.choice.policy.starts_with("move_by_")
    };
    let mut counts = BTreeMap::<_, Count>::new();
    for one in found.decisions.iter().filter(reviewed) {
        let choice = &one.choice;
        let count = counts
            .entry((&choice.candidate, &choice.policy))
            .or_default();
        let (Some(scores), Chosen::Date(kept)) = (one.scores(), choice.chosen) else {
            continue;
        };
        let place = scores.iter().position(|one| one.0 == kept);
        if place.is_none_or(|place| place == 0) {
            continue;
        }
        count.planned += 1;
        let next = found
            .evenings
            .iter()
            .find(|evening| evening.cutoff.hours_since(choice.cutoff) == DAY_H);
        if next.is_none_or(|evening| evening.state == Err(Absent::NotReady)) {
            count.waiting += 1;
            continue;
        }
        let second = reviews.get(&(&choice.candidate, &choice.policy, choice.plan));
        let second = second.filter(|one| one.absent.is_none());
        let Some((second, Chosen::Date(changed))) = second.map(|one| (one, one.choice.chosen))
        else {
            count.unavailable += 1;
            continue;
        };
        count.reviewed += 1;
        count.changed += usize::from(changed != kept);
        // The later two dates of the first evening are the first two of the second one.
        let fresh = |place: usize| second.choice.scores.get(place).and_then(|one| one.1);
        let lowest = match review(place, [fresh(0), fresh(1)], 0.0) {
            Review::Compared(place) => scores.get(place).map(|one| one.0),
            Review::NotNeeded | Review::Unavailable(_) => None,
        };
        let later = [scores[1].0, scores[2].0];
        if later.iter().any(|one| found.factors_of(*one).is_none()) {
            continue;
        }
        count.full += 1;
        for (bad, start) in count
            .bad
            .iter_mut()
            .zip([Some(kept), lowest, Some(changed)])
        {
            let is_bad = start.and_then(|start| found.is_bad(start));
            *bad += usize::from(is_bad == Some(true));
        }
    }
    let mut text = "candidate,policy,n_planned,n_waiting,n_unavailable,n_reviewed,n_changed,\
                    n_full,bad_kept,bad_lowest,bad_reviewed\n"
        .to_owned();
    for ((candidate, policy), one) in counts {
        let _ = writeln!(
            text,
            "{candidate},{policy},{},{},{},{},{},{},{},{},{}",
            one.planned,
            one.waiting,
            one.unavailable,
            one.reviewed,
            one.changed,
            one.full,
            one.bad[0],
            one.bad[1],
            one.bad[2],
        );
    }
    text
}

/// The first date or the second one, told by the planned hours and by those until
/// midnight, both judged by the weather until midnight.
pub fn returns(found: &Findings) -> String {
    let compared = Compared::new(found);
    let long = Slot {
        outing_h: 18,
        to_h: 24,
        ..MAIN
    };
    let event = "wind_or_cold";
    let mut text = "method,told_by_h,margin,n_full,n_moved,bad_first,bad_chosen\n".to_owned();
    for method in METHODS {
        for told_by in [MAIN, long] {
            for margin in [0.0, 0.10] {
                let [mut full, mut moved, mut first_bad, mut chosen_bad] = [0_usize; 4];
                for evening in &found.evenings {
                    let of = |days: u32| {
                        let ahead = i64::from(days) * DAY_H - DAY_H / 2;
                        let start = evening.cutoff.checked_add(ahead).ok()?;
                        let row = |slot: Slot| {
                            let slot = slot.on(days);
                            compared.row(method, Series { slot, event }, start)
                        };
                        let share = *row(told_by)?.share.as_ref().ok()?;
                        let facts = found.facts(row(long)?.forecast.target.part)?;
                        Some((share, facts.factors()?.contains(&true)))
                    };
                    let (Some(first), Some(second)) = (of(1), of(2)) else {
                        continue;
                    };
                    let shares = [Some(first.0), Some(second.0)];
                    let Some(is_moved) = is_second_better(shares, margin) else {
                        continue;
                    };
                    full += 1;
                    moved += usize::from(is_moved);
                    first_bad += usize::from(first.1);
                    chosen_bad += usize::from(if is_moved { second.1 } else { first.1 });
                }
                let _ = writeln!(
                    text,
                    "{method},{},{margin:.2},{full},{moved},{first_bad},{chosen_bad}",
                    told_by.outing_h
                );
            }
        }
    }
    text
}
