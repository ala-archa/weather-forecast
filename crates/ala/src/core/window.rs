//! Which hours an outing takes and whether one run of an ensemble has all of them.

use crate::domain::{Interval, UtcHour, UtcInstant, UtcOffset, UtcSecond};

/// The control and 50 perturbed members of IFS ENS, numbered from 0.
pub const MEMBERS: u8 = 51;
const HOUR_S: i64 = 3600;
const DAY_S: i64 = 24 * HOUR_S;
/// Steps of the ensemble.
const BLOCK_H: i64 = 3;
/// Nothing is said about later hours, even when the run has them.
const HORIZON_H: i64 = 72;
/// The oldest run when the choice is free.
const MAX_AGE_S: i64 = DAY_S;

/// Hours of an outing in whole blocks of the ensemble.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window(Interval);

impl Window {
    /// An outing so many days after the local date of the cutoff. Nothing when a part of
    /// it is over, is beyond the horizon or does not consist of whole blocks.
    pub fn after(
        cutoff: UtcHour,
        local: UtcOffset,
        days: u32,
        start_local_hour: u32,
        hours: u32,
    ) -> Option<Self> {
        let [days, start_hour, hours] = [days, start_local_hour, hours].map(i64::from);
        let midnight = cutoff.start().unix() - local.second_of_day(cutoff.start());
        let start = midnight + days * DAY_S + start_hour * HOUR_S;
        let is_whole = start % (BLOCK_H * HOUR_S) == 0 && hours % BLOCK_H == 0;
        let end = start + hours * HOUR_S;
        let is_ahead =
            start >= cutoff.start().unix() && end <= cutoff.start().unix() + HORIZON_H * HOUR_S;
        if start_hour >= 24 || !is_whole || !is_ahead {
            return None;
        }
        let at = |seconds| UtcSecond::from_unix(seconds).ok();
        Interval::new(at(start)?, at(end)?).ok().map(Self)
    }

    pub fn interval(self) -> Interval {
        self.0
    }

    /// Both ends are among them: the last block is as cold as its colder edge.
    pub fn moments(self) -> Vec<UtcSecond> {
        let starts = self.blocks().into_iter().map(Interval::start);
        starts.chain([self.0.end()]).collect()
    }

    pub fn blocks(self) -> Vec<Interval> {
        let count = self.0.duration_s() / (BLOCK_H * HOUR_S);
        let edge = |number| self.0.start().checked_add(number * BLOCK_H * HOUR_S);
        (0..count)
            .filter_map(|number| Interval::new(edge(number).ok()?, edge(number + 1).ok()?).ok())
            .collect()
    }
}

/// A run with the time when all that is needed of it has become ready.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    pub start: UtcSecond,
    pub ready_at: UtcInstant,
}

impl Run {
    fn is_ready(&self, cutoff: UtcHour) -> bool {
        self.ready_at <= cutoff.start().into()
    }
}

/// The run of 00 UTC of the same day. Another one never stands in for it.
pub fn fixed_run(cutoff: UtcHour, runs: &[Run]) -> Option<Run> {
    let time = cutoff.start().unix();
    let start = time - time.rem_euclid(DAY_S);
    runs.iter()
        .copied()
        .find(|run| run.start.unix() == start && run.is_ready(cutoff))
}

/// The latest run that is ready and not too old. It belongs to another experiment than
/// the fixed one: its leads and its history are different.
pub fn latest_run(cutoff: UtcHour, runs: &[Run]) -> Option<Run> {
    let age = |run: &Run| cutoff.start().unix() - run.start.unix();
    runs.iter()
        .copied()
        .filter(|run| (0..=MAX_AGE_S).contains(&age(run)) && run.is_ready(cutoff))
        .max_by_key(|run| run.start)
}

/// A number of one member at a moment or over a block.
///
/// The origin is everything that all members have in common: the run, the product, the
/// node and the version of the field.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample<O, T> {
    pub origin: O,
    /// Nothing when the message does not tell which member it is, or whether it is the
    /// control.
    pub member: Option<u8>,
    pub time: T,
    pub value: f64,
}

/// Why the members cannot be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Loss<T> {
    /// A number that the ensemble does not have, or none.
    Stranger(Option<u8>),
    Absent(u8, T),
    Repeated(u8, T),
    /// It is not finite, or it is less than nothing for a gust or water.
    Damaged(u8, T),
}

/// Values of all members at all the times, by the number of the member and then by the
/// time. Without a single one of them there is nothing: shares are counted of all 51.
/// `least` is the smallest number that is possible.
pub fn trajectories<O: PartialEq, T: PartialEq + Copy>(
    origin: &O,
    times: &[T],
    samples: &[Sample<O, T>],
    least: f64,
) -> Result<Vec<Vec<f64>>, Vec<Loss<T>>> {
    let ours: Vec<_> = samples
        .iter()
        .filter(|one| one.origin == *origin && times.contains(&one.time))
        .collect();
    let mut losses: Vec<_> = ours
        .iter()
        .filter(|one| one.member.is_none_or(|member| member >= MEMBERS))
        .map(|one| Loss::Stranger(one.member))
        .collect();
    let mut rows = Vec::new();
    for member in 0..MEMBERS {
        let mut row = Vec::new();
        for &time in times {
            let mut found = ours
                .iter()
                .filter(|one| one.member == Some(member) && one.time == time);
            match (found.next(), found.next()) {
                (Some(one), None) if one.value.is_finite() && one.value >= least => {
                    row.push(one.value);
                }
                (Some(_), None) => losses.push(Loss::Damaged(member, time)),
                (Some(_), Some(_)) => losses.push(Loss::Repeated(member, time)),
                (None, _) => losses.push(Loss::Absent(member, time)),
            }
        }
        rows.push(row);
    }
    if losses.is_empty() {
        Ok(rows)
    } else {
        Err(losses)
    }
}

/// What one run has given for a window. Water is already in amounts of the blocks.
#[derive(Debug, Clone, PartialEq)]
pub struct Samples<O> {
    pub temperature: Vec<Sample<O, UtcSecond>>,
    /// Only the native maximum of a whole block. A momentary gust is something else.
    pub gust: Vec<Sample<O, Interval>>,
    pub water: Vec<Sample<O, Interval>>,
}

/// Members of one run in a window, each quantity by itself: a gap in one of them does
/// not take away the others.
#[derive(Debug, Clone, PartialEq)]
pub struct Outing {
    pub window: Window,
    pub temperature: Result<Vec<Vec<f64>>, Vec<Loss<UtcSecond>>>,
    pub gust: Result<Vec<Vec<f64>>, Vec<Loss<Interval>>>,
    pub water: Result<Vec<Vec<f64>>, Vec<Loss<Interval>>>,
}

impl Outing {
    pub fn new<O: PartialEq>(window: Window, origin: &O, samples: &Samples<O>) -> Self {
        let blocks = window.blocks();
        Self {
            window,
            temperature: trajectories(origin, &window.moments(), &samples.temperature, f64::MIN),
            gust: trajectories(origin, &blocks, &samples.gust, 0.0),
            water: trajectories(origin, &blocks, &samples.water, 0.0),
        }
    }

    /// A part of the window with its own events, so many blocks of it. The temperature
    /// between two parts belongs to both. Nothing when the window does not have them.
    ///
    /// A quantity that the window does not have whole is absent in every part of it. Only
    /// the samples can tell more.
    pub fn part(&self, first: usize, count: usize) -> Option<Self> {
        let blocks = self.window.blocks();
        let blocks = blocks.get(first..first.checked_add(count)?)?;
        let window = Interval::new(blocks.first()?.start(), blocks.last()?.end()).ok()?;
        let cut = |members: &[Vec<f64>], count: usize| -> Vec<Vec<f64>> {
            let row = |row: &Vec<f64>| row.iter().skip(first).take(count).copied().collect();
            members.iter().map(row).collect()
        };
        let edges = self.temperature.as_deref().map_err(Clone::clone);
        let gust = self.gust.as_deref().map_err(Clone::clone);
        let water = self.water.as_deref().map_err(Clone::clone);
        Some(Self {
            window: Window(window),
            temperature: edges.map(|members| cut(members, count + 1)),
            gust: gust.map(|members| cut(members, count)),
            water: water.map(|members| cut(members, count)),
        })
    }

    /// Enough for wind and cold.
    pub fn has_wind_and_cold(&self) -> bool {
        self.gust.is_ok() && self.temperature.is_ok()
    }

    /// Enough for wind, cold and water.
    pub fn has_all(&self) -> bool {
        self.has_wind_and_cold() && self.water.is_ok()
    }
}

/// Outings of the next days from one run, for a choice between the dates.
///
/// The dates may be compared only when all of them are here and pass the check. Each of
/// them stays valid by itself.
pub fn comparable(outings: &[Option<Outing>; 3], is_enough: impl Fn(&Outing) -> bool) -> bool {
    outings
        .iter()
        .all(|outing| outing.as_ref().is_some_and(&is_enough))
}

#[cfg(test)]
mod tests {
    use super::*;

    const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

    fn cutoff() -> UtcHour {
        "2026-11-16T12:00:00Z".parse().unwrap()
    }

    fn at(lead_h: i64) -> UtcSecond {
        let run: UtcSecond = "2026-11-16T00:00:00Z".parse().unwrap();
        run.checked_add(lead_h * HOUR_S).unwrap()
    }

    fn day(days: u32) -> Window {
        Window::after(cutoff(), BISHKEK, days, 6, 12).unwrap()
    }

    /// Everything that the ensemble gives to +90 h.
    fn whole() -> Samples<&'static str> {
        let members = || (0..MEMBERS).map(Some);
        let blocks = || (0..30).map(|n| Interval::new(at(3 * n), at(3 * n + 3)).unwrap());
        fn sample<T>(member: Option<u8>, time: T) -> Sample<&'static str, T> {
            Sample {
                origin: "run",
                member,
                time,
                value: f64::from(member.unwrap()),
            }
        }
        let over = || {
            members()
                .flat_map(|member| blocks().map(move |block| sample(member, block)))
                .collect()
        };
        Samples {
            temperature: members()
                .flat_map(|member| (0..=30).map(move |n| sample(member, at(3 * n))))
                .collect(),
            gust: over(),
            water: over(),
        }
    }

    fn outings(samples: &Samples<&'static str>) -> [Option<Outing>; 3] {
        [1, 2, 3].map(|days| Some(Outing::new(day(days), &"run", samples)))
    }

    /// J11: the table of the specification.
    #[test]
    fn windows_of_the_sixteenth_of_november() {
        for (days, start) in [(1, 24), (2, 48), (3, 72)] {
            let window = day(days);
            assert_eq!(
                window.interval(),
                Interval::new(at(start), at(start + 12)).unwrap()
            );
            let leads = [0, 3, 6, 9, 12].map(|hours| at(start + hours));
            assert_eq!(window.moments(), leads);
            assert_eq!(window.blocks().len(), 4);
            assert_eq!(window.blocks()[3].end(), at(start + 12));
        }
        let to_midnight = |days| Window::after(cutoff(), BISHKEK, days, 6, 18);
        assert_eq!(to_midnight(1).unwrap().moments().len(), 7);
        assert_eq!(to_midnight(2).unwrap().blocks().len(), 6);
        // The run has these hours, but they are beyond the horizon.
        assert_eq!(to_midnight(3), None);
    }

    #[test]
    fn local_date_decides_and_the_past_is_refused() {
        // It is already the 17th in Bishkek.
        let late: UtcHour = "2026-11-16T18:00:00Z".parse().unwrap();
        let next = Window::after(late, BISHKEK, 1, 6, 12).unwrap();
        assert_eq!(next, day(2));
        assert_eq!(Window::after(late, BISHKEK, 0, 6, 12).unwrap(), day(1));
        assert_eq!(Window::after(cutoff(), BISHKEK, 0, 6, 12), None);
        for (start_hour, hours) in [(7, 12), (6, 11), (6, 0), (24, 12)] {
            assert_eq!(Window::after(cutoff(), BISHKEK, 1, start_hour, hours), None);
        }
    }

    #[test]
    fn outing_begins_by_the_clock_of_the_place() {
        let first = |minutes| {
            let window = Window::after(cutoff(), UtcOffset::from_minutes(minutes), 1, 6, 12)?;
            Some(window.interval().start().to_string())
        };
        assert_eq!(first(360).unwrap(), "2026-11-17T00:00:00Z");
        assert_eq!(first(540).unwrap(), "2026-11-16T21:00:00Z");
        assert_eq!(first(-180).unwrap(), "2026-11-17T09:00:00Z");
        // It is already the 17th there.
        assert_eq!(first(720).unwrap(), "2026-11-17T18:00:00Z");
        // Six in the morning is inside of a block of the ensemble.
        for minutes in [300, 345, 420] {
            assert_eq!(first(minutes), None, "{minutes}");
        }
    }

    #[test]
    fn fixed_run_is_not_replaced() {
        let ready = |lead_h, text: &str| Run {
            start: at(lead_h),
            ready_at: text.parse().unwrap(),
        };
        let old = ready(-12, "2026-11-15T22:00:00Z");
        let fixed = ready(0, "2026-11-16T12:00:00Z");
        assert_eq!(fixed_run(cutoff(), &[old, fixed]), Some(fixed));
        assert_eq!(latest_run(cutoff(), &[fixed, old]), Some(fixed));
        for late in ["2026-11-16T12:00:00.000000001Z", "2026-11-16T14:00:00Z"] {
            let runs = [old, ready(0, late)];
            assert_eq!(fixed_run(cutoff(), &runs), None);
            assert_eq!(latest_run(cutoff(), &runs), Some(old));
        }
    }

    #[test]
    fn free_choice_ends_after_a_day() {
        let run = |start: UtcSecond| Run {
            start,
            ready_at: "2026-11-16T00:00:00Z".parse().unwrap(),
        };
        let day_old = run(at(-12));
        let older = run(at(-12).checked_add(-1).unwrap());
        assert_eq!(latest_run(cutoff(), &[older, day_old]), Some(day_old));
        assert_eq!(latest_run(cutoff(), &[older]), None);
        // Its start is still ahead, whatever the records say.
        assert_eq!(latest_run(cutoff(), &[run(at(18))]), None);
    }

    /// J02: the order means nothing, the numbers of the members do.
    #[test]
    fn members_are_told_by_their_numbers() {
        let mut samples = whole();
        samples.gust.reverse();
        let outing = Outing::new(day(1), &"run", &samples);
        assert!(outing.has_all());
        assert_eq!(outing, Outing::new(day(1), &"run", &whole()));
        let gust = outing.gust.unwrap();
        assert_eq!(gust.len(), 51);
        assert_eq!(gust[50], [50.0; 4]);
    }

    #[test]
    fn ensemble_with_a_wrong_member_is_refused() {
        let block = day(1).blocks()[3];
        let spoil = |change: &dyn Fn(&mut Sample<&'static str, Interval>)| {
            let mut samples = whole();
            let last = samples
                .gust
                .iter_mut()
                .find(|one| one.member == Some(50) && one.time == block);
            change(last.unwrap());
            let outing = Outing::new(day(1), &"run", &samples);
            assert!(outing.temperature.is_ok() && outing.water.is_ok());
            outing.gust.unwrap_err()
        };
        let lost = Loss::Absent(50, block);
        // There are still 51 numbers, but the control comes twice.
        let twice = spoil(&|one| one.member = Some(0));
        assert_eq!(twice, [Loss::Repeated(0, block), lost]);
        let unknown = spoil(&|one| one.member = None);
        assert_eq!(unknown, [Loss::Stranger(None), lost]);
        let outside = spoil(&|one| one.member = Some(51));
        assert_eq!(outside, [Loss::Stranger(Some(51)), lost]);
        // Of another run or grid.
        assert_eq!(spoil(&|one| one.origin = "other"), [lost]);
        // An hour is not a block.
        let hour = Interval::ending_at(block.end(), 3600).unwrap();
        assert_eq!(spoil(&|one| one.time = hour), [lost]);
        let damaged = spoil(&|one| one.value = f64::NAN);
        assert_eq!(damaged, [Loss::Damaged(50, block)]);
        let negative = spoil(&|one| one.value = -0.001);
        assert_eq!(negative, [Loss::Damaged(50, block)]);
    }

    /// J11: the third day without its last moment or its last amount.
    #[test]
    fn lost_edge_takes_away_only_what_depends_on_it() {
        let mut samples = whole();
        samples
            .temperature
            .retain(|one| one.member != Some(7) || one.time != at(84));
        let days = outings(&samples);
        let third = days[2].as_ref().unwrap();
        assert_eq!(third.temperature, Err(vec![Loss::Absent(7, at(84))]));
        assert!(third.gust.is_ok() && !third.has_wind_and_cold());
        assert!(days[0].as_ref().unwrap().has_all());
        assert!(!comparable(&days, Outing::has_wind_and_cold));
        assert!(comparable(&days, |outing| outing.gust.is_ok()));

        let mut samples = whole();
        samples.water.retain(|one| one.time.end() != at(84));
        let days = outings(&samples);
        assert!(comparable(&days, Outing::has_wind_and_cold));
        assert!(!comparable(&days, Outing::has_all));

        let [first, second, _] = outings(&whole());
        assert!(!comparable(&[first, second, None], Outing::has_all));
    }

    /// J03: the loss of +42 h matters only for the longer window.
    #[test]
    fn longer_window_needs_more_moments() {
        let mut samples = whole();
        samples.temperature.retain(|one| one.time != at(42));
        assert!(Outing::new(day(1), &"run", &samples).has_all());
        let longer = Window::after(cutoff(), BISHKEK, 1, 6, 18).unwrap();
        let longer = Outing::new(longer, &"run", &samples);
        assert_eq!(longer.temperature.unwrap_err().len(), 51);
        assert!(longer.gust.is_ok());
    }
}
