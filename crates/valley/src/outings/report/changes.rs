//! What the newer forecasts have changed, and what is left when the last ones or the
//! connection to the hut are lost.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt::Write as _;

use ala::config::{Loaded, NodeSettings, ValleySettings};
use ala::core::{
    Change, MAIN_CUT, NoShare, PairKey, Planned, Remembered, Signals, Target, Transition,
    Withdrawal, first_signal, transitions,
};
use ala::domain::{Interval, StreamId, UtcHour, UtcInstant};
use ala::store::{Event, Hut, OutageError, ReleaseError, ReleaseReader};
use ala::wire::Freshness;

use super::super::evening::area;
use super::facts::STEP;
use super::{Absent, DAY_H, Findings, MAIN, Period, Row, Slot, cell, event_name, number, outcome};
use crate::outbox_of;

/// Version of the comparison.
const METHOD: &str = "signals-1";
const CUT_PERCENT: u8 = 20;
const EITHER: &str = "wind_or_cold";
const FACTORS: [&str; 2] = ["wind", "cold"];
/// Hours without the last forecasts, and without the connection.
const HIDDEN: [usize; 3] = [0, 1, 2];

type ByCutoff<'a> = BTreeMap<UtcHour, &'a Row>;

/// Forecasts for the same hours, by the evening.
fn by_target(found: &Findings) -> BTreeMap<&Target, ByCutoff<'_>> {
    let mut rows = BTreeMap::<_, ByCutoff<'_>>::new();
    for row in found.local() {
        let of_target = rows.entry(&row.forecast.target).or_default();
        of_target.insert(row.forecast.cutoff, row);
    }
    rows
}

fn planned(row: &Row) -> Planned {
    match &row.share {
        Ok(share) => Planned::Fixed(*share),
        Err(Absent::NotReady) => Planned::Open,
        Err(Absent::OtherSettings) => Planned::Lost(NoShare::Incompatible),
        Err(_) => Planned::Lost(NoShare::Missing),
    }
}

/// One change with everything that is known about it.
struct Told {
    key: PairKey,
    /// Days from the old evening and from the new one.
    days: (u32, u32),
    outing_h: i64,
    from_h: i64,
    to_h: i64,
    transition: Transition,
    /// Only for a factor: whether the common signal hides that it is gone.
    is_hidden: Option<Option<bool>>,
    /// Of the very same event.
    truth: Option<bool>,
}

fn changes(found: &Findings) -> Vec<Told> {
    let rows = by_target(found);
    let all: BTreeMap<PairKey, Transition> = rows
        .iter()
        .flat_map(|(target, rows)| {
            let rows = rows.iter().map(|(cutoff, row)| (*cutoff, planned(row)));
            transitions(target, &rows.collect(), METHOD, CUT_PERCENT)
        })
        .collect();
    let told = |(key, transition): (&PairKey, &Transition)| {
        let of_target = rows.get(&key.target)?;
        let (old, new) = (of_target.get(&key.old)?, of_target.get(&key.new)?);
        let event = event_name(&key.target);
        let is_hidden = FACTORS.contains(&event).then(|| {
            let version = key.target.event.strip_prefix(event).unwrap_or_default();
            let mut common = key.clone();
            common.target.event = format!("{EITHER}{version}");
            common.target.area = area(EITHER);
            all.get(&common)?.change.hides(transition.change)
        });
        let facts = found.facts(key.target.part);
        Some(Told {
            key: key.clone(),
            days: (old.slot.days, new.slot.days),
            outing_h: new.slot.outing_h,
            from_h: new.slot.from_h,
            to_h: new.slot.to_h,
            transition: *transition,
            is_hidden,
            truth: facts.and_then(|facts| facts.about(event, STEP).0),
        })
    };
    all.iter().filter_map(told).collect()
}

fn change_name(change: Change) -> &'static str {
    match change {
        Change::Raised => "raised",
        Change::Held => "held",
        Change::Cleared => "cleared",
        Change::Quiet => "quiet",
        Change::Unknown => "unknown",
    }
}

fn reason(absent: Option<NoShare>) -> &'static str {
    match absent {
        None => "",
        Some(NoShare::Missing) => "missing",
        Some(NoShare::Incompatible) => "incompatible",
        Some(NoShare::Damaged) => "damaged",
    }
}

fn withdrawal_name(one: Withdrawal) -> &'static str {
    match one {
        Withdrawal::No => "no",
        Withdrawal::Unknown => "unknown",
        Withdrawal::Unproven => "unproven",
        Withdrawal::Right => "right",
        Withdrawal::Wrong => "wrong",
    }
}

pub fn transitions_table(found: &Findings) -> String {
    let mut text = "candidate,event,outing_h,from_h,to_h,part_start,old,new,old_days,new_days,\
                    method,cut,change,old_absent,new_absent,hidden,truth,withdrawal\n"
        .to_owned();
    for one in changes(found) {
        let PairKey {
            target,
            old,
            new,
            method,
            cut_percent,
        } = &one.key;
        let Transition { change, absent } = one.transition;
        let _ = writeln!(
            text,
            "{},{},{},{},{},{},{old},{new},{},{},{method},0.{cut_percent},{},{},{},{},{},{}",
            target.candidate,
            event_name(target),
            one.outing_h,
            one.from_h,
            one.to_h,
            target.part.start(),
            one.days.0,
            one.days.1,
            change_name(change),
            reason(absent[0]),
            reason(absent[1]),
            one.is_hidden.map_or("", outcome),
            outcome(one.truth),
            withdrawal_name(Withdrawal::of(change, one.truth)),
        );
    }
    text
}

/// The three pairs of distances are never added up: they are about the same weather.
pub fn revisions(found: &Findings) -> String {
    #[derive(Default)]
    struct Count {
        planned: usize,
        unknown: usize,
        by_change: [usize; 4],
        withdrawn: [usize; 3],
        hidden: usize,
        hidden_unknown: usize,
        hidden_wrong: usize,
    }
    let mut counts = BTreeMap::<_, Count>::new();
    for one in changes(found) {
        let target = &one.key.target;
        let hours = (one.outing_h, one.from_h, one.to_h);
        let event = event_name(target).to_owned();
        let key = (target.candidate.clone(), event, hours, one.days);
        let count = counts.entry(key).or_default();
        count.planned += 1;
        let [raised, held, cleared, quiet] = &mut count.by_change;
        *match one.transition.change {
            Change::Raised => raised,
            Change::Held => held,
            Change::Cleared => cleared,
            Change::Quiet => quiet,
            Change::Unknown => &mut count.unknown,
        } += 1;
        let withdrawal = Withdrawal::of(one.transition.change, one.truth);
        let [right, wrong, unproven] = &mut count.withdrawn;
        match withdrawal {
            Withdrawal::Right => *right += 1,
            Withdrawal::Wrong => *wrong += 1,
            Withdrawal::Unproven => *unproven += 1,
            Withdrawal::No | Withdrawal::Unknown => {}
        }
        match one.is_hidden {
            Some(Some(true)) => {
                count.hidden += 1;
                count.hidden_wrong += usize::from(withdrawal == Withdrawal::Wrong);
            }
            Some(None) => count.hidden_unknown += 1,
            Some(Some(false)) | None => {}
        }
    }
    let mut text = "candidate,event,outing_h,from_h,to_h,old_days,new_days,n_planned,n_unknown,\
                    raised,held,cleared,quiet,right,wrong,unproven,wrong_share,hidden,\
                    hidden_unknown,hidden_wrong,returned,moved_between_parts\n"
        .to_owned();
    let (returned, moved) = (returned(found), moved(found));
    for ((candidate, event, (outing_h, from_h, to_h), (old, new)), one) in counts {
        let [raised, held, cleared, quiet] = one.by_change;
        let [right, wrong, unproven] = one.withdrawn;
        let known = right + wrong;
        let is_whole = to_h - from_h == outing_h;
        // Both need more than one pair or one part, so they stand where they belong.
        let hours = (outing_h, from_h, to_h);
        let returned = returned.get(&(candidate.clone(), event.clone(), hours));
        let returned = ((old, new) == (3, 1)).then(|| returned.copied().unwrap_or(0));
        let moved = moved.get(&(candidate.clone(), event.clone(), (old, new)));
        let moved = (is_whole && outing_h == MAIN.outing_h).then(|| moved.copied().unwrap_or(0));
        let _ = writeln!(
            text,
            "{candidate},{event},{outing_h},{from_h},{to_h},{old},{new},{},{},{raised},{held},\
             {cleared},{quiet},{right},{wrong},{unproven},{},{},{},{},{},{}",
            one.planned,
            one.unknown,
            number((known > 0).then(|| wrong as f64 / known as f64)),
            one.hidden,
            one.hidden_unknown,
            one.hidden_wrong,
            cell(returned),
            cell(moved),
        );
    }
    text
}

type Hours = (i64, i64, i64);

/// Signals of the third day that were gone on the second one and came back on the first.
fn returned(found: &Findings) -> BTreeMap<(String, String, Hours), usize> {
    let mut counts = BTreeMap::new();
    for (target, rows) in by_target(found) {
        let slot = rows.values().next().map(|row| row.slot);
        let shares = rows.values().map(|row| row.share.as_ref().ok().copied());
        let shares: Vec<_> = shares.collect();
        let (Some(slot), [third, second, first]) = (slot, shares.as_slice()) else {
            continue;
        };
        let changes =
            [(third, second), (second, first)].map(|(old, new)| Change::of(*old, *new, MAIN_CUT));
        if changes == [Change::Cleared, Change::Raised] {
            let hours = (slot.outing_h, slot.from_h, slot.to_h);
            let key = (
                target.candidate.clone(),
                event_name(target).to_owned(),
                hours,
            );
            *counts.entry(key).or_default() += 1;
        }
    }
    counts
}

/// Pairs whose first part with a signal is another one, out of the main outings.
fn moved(found: &Findings) -> BTreeMap<(String, String, (u32, u32)), usize> {
    let mut parts = BTreeMap::<_, BTreeMap<u32, BTreeMap<i64, Option<f64>>>>::new();
    for row in found.local() {
        if row.slot.outing_h == MAIN.outing_h && !row.slot.is_whole() {
            let target = &row.forecast.target;
            let key = (&target.candidate, row.event(), target.window.start());
            let of_days = parts.entry(key).or_default().entry(row.slot.days);
            let share = row.share.as_ref().ok().copied();
            of_days.or_default().insert(row.slot.from_h, share);
        }
    }
    let mut counts = BTreeMap::new();
    for ((candidate, event, _), by_days) in parts {
        let first = |days: &u32| {
            let shares: Vec<_> = by_days.get(days)?.values().copied().collect();
            first_signal(&shares, MAIN_CUT)?
        };
        for (old, new) in [(3, 2), (2, 1), (3, 1)] {
            if let (Some(before), Some(after)) = (first(&old), first(&new))
                && before != after
            {
                let key = (candidate.clone(), event.to_owned(), (old, new));
                *counts.entry(key).or_default() += 1;
            }
        }
    }
    counts
}

/// Ways to use what is left of the three forecasts of a date, each next to the last of
/// them on the same dates. Every share is that of its own evening.
pub fn gaps(found: &Findings) -> String {
    const WAYS: [&str; 4] = ["last", "previous", "mean", "highest"];
    let mut series = BTreeMap::<_, Vec<_>>::new();
    for (target, rows) in by_target(found) {
        let rows: Vec<_> = rows.values().rev().collect();
        let is_main = rows.first().is_some_and(|row| row.slot == MAIN);
        let is_closed = rows.iter().all(|row| planned(row) != Planned::Open);
        let Some(facts) = found.facts(target.part) else {
            continue;
        };
        if is_main && is_closed && rows.len() == 3 {
            let shares = rows.iter().map(|row| row.share.as_ref().ok().copied());
            let event = event_name(target);
            let (truth, is_full) = facts.about(event, STEP);
            let date = (shares.collect::<Vec<_>>(), truth.filter(|_| is_full));
            let key = (&target.candidate, event);
            series.entry(key).or_default().push(date);
        }
    }
    let mut text = "candidate,event,hidden_h,way,n_dates,n_lost,lost_share,n_compared,brier,\
                    brier_last,hits,false_alarms,misses,quiet\n"
        .to_owned();
    for ((candidate, event), dates) in series {
        for hidden in HIDDEN {
            let left: Vec<_> = dates
                .iter()
                .map(|(shares, truth)| (Remembered::of(shares, hidden), *truth))
                .collect();
            let lost = left.iter().filter(|one| one.0.is_none()).count();
            for (place, way) in WAYS.iter().enumerate() {
                let told: Vec<_> = left
                    .iter()
                    .filter_map(|(left, truth)| {
                        let left = (*left)?;
                        let ways = [Some(left.last), left.previous, left.mean, left.highest];
                        Some((ways.get(place).copied()??, left.last, (*truth)?))
                    })
                    .collect();
                let brier = |share: fn(&(f64, f64, bool)) -> f64| {
                    let errors = told
                        .iter()
                        .map(|one| (share(one) - f64::from(u8::from(one.2))).powi(2));
                    let sum: f64 = errors.sum();
                    number((!told.is_empty()).then(|| sum / told.len() as f64))
                };
                let signals = Signals::of(told.iter().map(|one| (one.0, one.2)), MAIN_CUT);
                let _ = writeln!(
                    text,
                    "{candidate},{event},{},{way},{},{lost},{},{},{},{},{},{},{},{}",
                    hidden as i64 * DAY_H,
                    dates.len(),
                    number(Some(lost as f64 / dates.len() as f64)),
                    told.len(),
                    brier(|one| one.0),
                    brier(|one| one.1),
                    signals.hits,
                    signals.false_alarms,
                    signals.misses,
                    signals.quiet,
                );
            }
        }
    }
    text
}

/// What the hut would show at the start of every outing after a loss of the connection:
/// the releases of the map, never a forecast of this experiment.
pub fn hut(
    config: &Loaded<ValleySettings>,
    period: Period,
    found: &Findings,
) -> Result<String, Box<dyn Error>> {
    let stream = &config.node.stream;
    // The manifests of an earlier grid cannot be read any more, their releases have none.
    let outbox = ReleaseReader::new(outbox_of(&config.node));
    let mut manifests = Vec::new();
    for one in &found.events {
        if let Event::Released {
            stream: of, seq, ..
        } = &one.event
            && of == stream
        {
            match outbox.release(*seq) {
                Ok(release) => manifests.extend(release.map(|one| one.manifest().clone())),
                // The server keeps only the last ones.
                Err(ReleaseError::Gone(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    let clock = &config.project.clock;
    let link = &config.node.link.url;
    let recipient = link.host_str().unwrap_or_default();
    let hut = |stream| Hut {
        stream,
        recipient,
        freshness: Freshness {
            aging_after_h: clock.aging_after_h,
            stale_after_h: clock.stale_after_h,
            clock_error_s: clock.clock_error_s,
        },
    };
    let mut text = "cutoff,outing_start,without_connection_h,release_seq,state,\
                    shows_the_whole_outing\n"
        .to_owned();
    for evening in &found.evenings {
        let start = evening.cutoff.checked_add(DAY_H / 2)?.start();
        if start > period.as_of.start() {
            continue;
        }
        let hours = MAIN.hours(start)?;
        for hidden in HIDDEN {
            let hidden_h = hidden as i64 * DAY_H;
            let outage = match hidden_h {
                0 => None,
                _ => Some(Interval::new(start.checked_add(-hidden_h * 3600)?, start)?),
            };
            // The map shows the stream that the hut had confirmed last.
            let last = |stream: &&StreamId| {
                let of_it = found.events.iter().filter(|one| {
                    matches!(&one.event, Event::Confirmed { stream: of, recipient: by, .. }
                        if of == *stream && by == recipient)
                });
                of_it
                    .map(|one| one.happened_at)
                    .filter(|time| {
                        *time <= start.into() && outage.is_none_or(|one| !holds(one, *time))
                    })
                    .max()
            };
            // Of equal ones the last is taken, that has to be the present stream.
            let streams = config.node.streams().into_iter().rev();
            let current = streams.max_by_key(last).unwrap_or(stream);
            let shown = hut(current).shown(&found.events, &manifests, outage, (start.into(), true));
            let told = match shown {
                Ok(shown) => format!(
                    "{},{},{}",
                    cell(shown.seq),
                    serde_json::to_value(shown.state)?
                        .as_str()
                        .unwrap_or_default(),
                    shown.covers(hours)
                ),
                Err(OutageError::NoManifest(seq)) => format!("{seq},no_manifest,"),
                Err(error) => return Err(error.into()),
            };
            let _ = writeln!(text, "{},{start},{hidden_h},{told}", evening.cutoff);
        }
    }
    Ok(text)
}

fn holds(span: Interval, time: UtcInstant) -> bool {
    (UtcInstant::from(span.start())..UtcInstant::from(span.end())).contains(&time)
}

impl Slot {
    /// Of the outing that starts then.
    fn hours(self, start: ala::domain::UtcSecond) -> Result<Interval, Box<dyn Error>> {
        let end = start.checked_add(self.outing_h * 3600)?;
        Ok(Interval::new(start, end)?)
    }
}
