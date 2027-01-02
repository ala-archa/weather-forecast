//! What the candidates miss: dates, starts of the bad weather, factors and parts of a day.

use std::fmt::Write as _;

use ala::core::{
    DayPair, EpisodeMisses, EpisodeScore, HitChange, MAIN_CUT, Onset, SampleKind, Signals,
    day_pairs, first_signal, is_signal,
};
use ala::domain::UtcHour;

use super::facts::{STEP, STEPS};
use super::scores::{CONTROL, Compared, METHODS, Series, methods};
use super::{Findings, MAIN, Slot, dates};

const NAMES: &str = "method,control,event,days,outing_h,from_h,to_h,cold,sample";

/// A row for every distance by itself: the same date at another one is not a new event.
pub fn losses(found: &Findings) -> String {
    let compared = Compared::new(found);
    let mut text = format!(
        "{NAMES},n_dates,n_without_control,n_full,n_event_with_gaps,n_unknown,\
         change_full,change_event_with_gaps,change_known,lower,upper,withdrawn,added\n"
    );
    for series in compared.series() {
        for method in methods(series.event) {
            for (step, definition) in STEPS {
                let cases = compared.cases(&method, series, step);
                for sample in SampleKind::ALL {
                    let pairs = day_pairs(sample, &cases);
                    let part = |is_in: fn(&DayPair) -> bool| {
                        let pairs = pairs.iter().filter(|one| is_in(one)).copied();
                        let pairs: Vec<_> = pairs.collect();
                        (pairs.len(), HitChange::of(&pairs, MAIN_CUT).known)
                    };
                    let (full, of_full) = part(|one| one.is_full);
                    let (gaps, of_gaps) = part(|one| !one.is_full && one.truth == Some(true));
                    let (unknown, _) = part(|one| one.truth.is_none());
                    let all = HitChange::of(&pairs, MAIN_CUT);
                    let _ = writeln!(
                        text,
                        "{method},{CONTROL},{},{},{definition},{},{},{},{full},{gaps},{unknown},\
                         {of_full},{of_gaps},{},{},{},{},{}",
                        series.event,
                        series.slot.cells(),
                        sample.name(),
                        cases.len(),
                        cases.values().filter(|one| one.control.is_none()).count(),
                        all.known,
                        all.lower,
                        all.upper,
                        dates(&all.withdrawn, found.offset),
                        dates(&all.added, found.offset),
                    );
                }
            }
        }
    }
    text
}

/// Only of the whole outings of twelve hours, for the others a day has no single event.
pub fn episodes(found: &Findings) -> String {
    let compared = Compared::new(found);
    let mut text = format!(
        "{NAMES},n_compared,n_incomplete,n_uncovered,missed_starts,missed_starts_control,\
         missed_episodes,missed_episodes_control,worst_starts,worst_starts_control,\
         worst_episodes,worst_episodes_control\n"
    );
    let series = compared.series().into_iter();
    for series in series.filter(|one| one.slot.on(MAIN.days) == MAIN) {
        for method in methods(series.event) {
            for (step, definition) in STEPS {
                let cases = compared.cases(&method, series, step);
                for sample in SampleKind::ALL {
                    let one = EpisodeScore::of(sample, &cases, MAIN_CUT);
                    let both = |method: EpisodeMisses, control: EpisodeMisses| {
                        format!(
                            "{},{},{},{}",
                            method.start, control.start, method.whole, control.whole
                        )
                    };
                    let _ = writeln!(
                        text,
                        "{method},{CONTROL},{},{},{definition},{},{},{},{},{},{}",
                        series.event,
                        series.slot.cells(),
                        sample.name(),
                        one.compared,
                        one.incomplete,
                        one.uncovered,
                        both(one.candidate, one.control),
                        both(one.worst_candidate, one.worst_control),
                    );
                }
            }
        }
    }
    text
}

/// Starts of the outings with their facts, for one slot.
fn starts(compared: &Compared<'_>, slot: Slot) -> Vec<UtcHour> {
    let series = Series {
        slot,
        event: "wind_or_cold",
    };
    let cases = compared.cases(CONTROL, series, STEP);
    cases.into_keys().collect()
}

/// Which factors the right alarms have named, and three ways to tell that both come.
/// Nothing stands in for an absent share here.
pub fn factors(found: &Findings) -> String {
    let compared = Compared::new(found);
    let mut text = "method,days,n_full,right_alarms,missed_some,named_none,named_exactly,\
                    n_both,way,hits,false_alarms,misses,quiet\n"
        .to_owned();
    for method in METHODS {
        for days in 1..=3 {
            let slot = MAIN.on(days);
            let [mut full, mut right, mut missed, mut none, mut exact] = [0_usize; 5];
            let mut both = [Vec::new(), Vec::new(), Vec::new()];
            for start in starts(&compared, slot) {
                let row = |event| compared.row(method, Series { slot, event }, start);
                let share = |event| row(event)?.share.as_ref().ok().copied();
                let facts = row("wind").and_then(|row| found.facts(row.forecast.target.part));
                let known = facts.and_then(|facts| facts.factors());
                let shares = ["wind", "cold", "wind_or_cold", "wind_and_cold"].map(share);
                let ([Some(wind), Some(cold), Some(either), Some(together)], Some(known)) =
                    (shares, known)
                else {
                    continue;
                };
                full += 1;
                let told = [wind, cold].map(|one| is_signal(one, MAIN_CUT) == Some(true));
                let is_event = known.contains(&true);
                if is_event && is_signal(either, MAIN_CUT) == Some(true) {
                    right += 1;
                    let named = known.iter().zip(told).map(|(fact, told)| (*fact, told));
                    let named: Vec<_> = named.collect();
                    missed += usize::from(named.contains(&(true, false)));
                    none += usize::from(!named.contains(&(true, true)));
                    exact += usize::from(known == told);
                }
                let truth = known == [true; 2];
                let two = f64::from(u8::from(told == [true; 2]));
                for (way, share) in both.iter_mut().zip([together, wind * cold, two]) {
                    way.push((share, truth));
                }
            }
            for (way, told) in ["members", "independent", "two_signals"].iter().zip(both) {
                let one = Signals::of(told, MAIN_CUT);
                let _ = writeln!(
                    text,
                    "{method},{days},{full},{right},{missed},{none},{exact},{},{way},{},{},{},{}",
                    one.hits + one.misses,
                    one.hits,
                    one.false_alarms,
                    one.misses,
                    one.quiet,
                );
            }
        }
    }
    text
}

/// Outings, their last part and what is before it.
const LAST_PARTS: [(Slot, Slot); 2] = [
    (Slot { to_h: 12, ..MAIN }, Slot { from_h: 12, ..MAIN }),
    (
        MAIN,
        Slot {
            outing_h: 18,
            from_h: 18,
            to_h: 24,
            ..MAIN
        },
    ),
];

/// What begins only in the last part, among the outings without anything before it, and
/// whether the first part with an event was told. A right day with a wrong part is not a
/// right time.
pub fn onsets(found: &Findings) -> String {
    let compared = Compared::new(found);
    let mut text = "method,days,outing_h,from_h,to_h,n_full,n_quiet_before,n_began,\
                    n_new_factor,hits,false_alarms,misses,quiet,first_part_right,\
                    first_part_earlier,first_part_later,first_part_untold\n"
        .to_owned();
    for method in METHODS {
        for (before, last) in LAST_PARTS {
            for days in 1..=3 {
                let (before, last) = (before.on(days), last.on(days));
                let [mut full, mut quiet_before, mut began, mut new_factor] = [0_usize; 4];
                let [mut right, mut earlier, mut later, mut untold] = [0_usize; 4];
                let mut told = Vec::new();
                for start in starts(&compared, last) {
                    let row = |slot| {
                        let event = "wind_or_cold";
                        compared.row(method, Series { slot, event }, start)
                    };
                    let factors = |slot| {
                        let facts = found.facts(row(slot)?.forecast.target.part)?;
                        facts.factors()
                    };
                    let share = |slot| row(slot)?.share.as_ref().ok().copied();
                    let (Some(passed), Some(now)) = (factors(before), factors(last)) else {
                        continue;
                    };
                    full += 1;
                    let is_bad = [passed, now].map(|one| one.contains(&true));
                    match Onset::of(Some(is_bad[0]), Some(is_bad[1])) {
                        Onset::Before => {
                            let is_new = passed.iter().zip(now).any(|(old, new)| new && !old);
                            new_factor += usize::from(is_new);
                        }
                        Onset::Began | Onset::Quiet => {
                            quiet_before += 1;
                            began += usize::from(is_bad[1]);
                            told.extend(share(last).map(|share| (share, is_bad[1])));
                        }
                        Onset::Unknown => {}
                    }
                    let shares = [share(before), share(last)];
                    let Some(first) = is_bad.iter().position(|one| *one) else {
                        continue;
                    };
                    match first_signal(&shares, MAIN_CUT) {
                        Some(Some(place)) if place == first => right += 1,
                        Some(Some(place)) if place < first => earlier += 1,
                        Some(Some(_)) => later += 1,
                        Some(None) => untold += 1,
                        None => {}
                    }
                }
                if full == 0 && days == 3 && last.outing_h > MAIN.outing_h {
                    // The evening of the third day is beyond the horizon.
                    continue;
                }
                let one = Signals::of(told, MAIN_CUT);
                let _ = writeln!(
                    text,
                    "{method},{},{full},{quiet_before},{began},{new_factor},{},{},{},{},{right},\
                     {earlier},{later},{untold}",
                    last.cells(),
                    one.hits,
                    one.false_alarms,
                    one.misses,
                    one.quiet,
                );
            }
        }
    }
    text
}
