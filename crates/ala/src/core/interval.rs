use std::ops::Range;

use super::wind::{Gust, GustKind};
use crate::domain::{Interval, UtcSecond, WindSpeed};

const HOUR_S: i64 = 3600;

/// An amount over a period with the error that packing has left in it.
///
/// Only totals of one origin may be subtracted. The origin is everything that makes
/// them comparable: the run, the product, the member, the node and the variable.
#[derive(Debug, Clone, PartialEq)]
pub struct Total<O> {
    pub origin: O,
    pub interval: Interval,
    pub amount: f64,
    pub error: f64,
}

impl<O> Total<O> {
    /// The mean of a period times its length in seconds, such as energy from power.
    pub fn from_mean(origin: O, interval: Interval, mean: f64, error: f64) -> Self {
        let seconds = interval.duration_s() as f64;
        Self {
            origin,
            interval,
            amount: mean * seconds,
            error: error * seconds,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Part {
    pub amount: f64,
    /// A small negative rest of packing has become zero.
    pub is_rounded: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoPart {
    /// The totals do not have both ends. A longer total stays valid by itself.
    Absent,
    /// The total has decreased by more than packing explains.
    Negative(f64),
}

/// Amount of exactly this period, given or as a difference of two totals.
///
/// Totals with the latest common start go first: they lose the least to packing.
pub fn amount_over<O: PartialEq>(
    origin: &O,
    period: Interval,
    totals: &[Total<O>],
) -> Result<Part, NoPart> {
    let find = |start: UtcSecond, end: UtcSecond| {
        totals.iter().find(|total| {
            total.origin == *origin
                && total.interval.start() == start
                && total.interval.end() == end
        })
    };
    if let Some(whole) = find(period.start(), period.end()) {
        return part(whole.amount, whole.error);
    }
    let (long, short) = totals
        .iter()
        .filter(|long| {
            long.origin == *origin
                && long.interval.end() == period.end()
                && long.interval.start() < period.start()
        })
        .filter_map(|long| Some((long, find(long.interval.start(), period.start())?)))
        .max_by_key(|(long, _)| long.interval.start())
        .ok_or(NoPart::Absent)?;
    part(long.amount - short.amount, long.error + short.error)
}

fn part(amount: f64, error: f64) -> Result<Part, NoPart> {
    if !amount.is_finite() || !error.is_finite() {
        Err(NoPart::Absent)
    } else if amount >= 0.0 {
        Ok(Part {
            amount,
            is_rounded: false,
        })
    } else if -amount <= error {
        Ok(Part {
            amount: 0.0,
            is_rounded: true,
        })
    } else {
        Err(NoPart::Negative(amount))
    }
}

/// Spreads the water of a long period over its hours, see [`share`].
pub fn spread(total: f64, hours: usize, hourly: &[&[Option<f64>]]) -> Option<Vec<f64>> {
    if !is_amount(total) || hours == 0 {
        return None;
    }
    let parts = (0..hours).map(|hour| Some(total * share(hour, hours, hourly)?));
    parts.collect()
}

/// Part of the water of a long period that falls in one of its hours, from 0 to 1.
///
/// Every series holds hourly sums that another model gives by itself for the same
/// hours. Series with gaps do not take part. Without any rain in them the hours are equal.
pub fn share(hour: usize, hours: usize, hourly: &[&[Option<f64>]]) -> Option<f64> {
    if hour >= hours {
        return None;
    }
    let is_whole = |series: &&&[Option<f64>]| {
        series.len() == hours && series.iter().all(|amount| amount.is_some_and(is_amount))
    };
    let (mut own, mut sum) = (0.0, 0.0);
    for series in hourly.iter().filter(is_whole) {
        own += series.get(hour).copied().flatten().unwrap_or_default();
        sum += series.iter().flatten().sum::<f64>();
    }
    Some(if sum > 0.0 {
        own / sum
    } else {
        1.0 / hours as f64
    })
}

/// Chooses for every hour the period of a source that serves it, `windows` go from the
/// best to the last resort.
///
/// A period is never cut. When a worse one is needed for some of its hours, it serves
/// all of them, and the better ones inside of it give way. They do so only for the
/// `wanted` hours, the others just help to serve these.
pub(super) fn stitch(
    first: UtcSecond,
    hours: usize,
    wanted: &Range<usize>,
    windows: &[Interval],
) -> Vec<Option<usize>> {
    let mut chosen: Vec<Option<usize>> = vec![None; hours];
    let hour = |time: UtcSecond| {
        let passed = (time.unix() - first.unix()).div_euclid(HOUR_S);
        usize::try_from(passed).unwrap_or(0).min(hours)
    };
    for (number, window) in windows.iter().enumerate() {
        let is_inside =
            |other: &Interval| window.start() <= other.start() && other.end() <= window.end();
        let own = hour(window.start())..hour(window.end());
        let has_gap = (own.clone().zip(&chosen[own.clone()]))
            .any(|(hour, other)| other.is_none() && wanted.contains(&hour));
        let mut others = chosen[own.clone()].iter().flatten().peekable();
        let is_free = others.peek().is_none();
        if is_free || has_gap && others.all(|&other| is_inside(&windows[other])) {
            chosen[own].fill(Some(number));
        }
    }
    chosen
}

fn is_amount(amount: f64) -> bool {
    amount.is_finite() && amount >= 0.0
}

/// Rounds the hours of one long period so that their sum is its rounded total.
///
/// `steps` is the number of the smallest units in one, 100 for hundredths.
pub fn round_together(amounts: &[f64], steps: f64) -> Option<Vec<f64>> {
    if !amounts.iter().copied().all(is_amount) {
        return None;
    }
    let scaled: Vec<f64> = amounts.iter().map(|amount| amount * steps).collect();
    let mut rounded: Vec<f64> = scaled.iter().map(|amount| amount.floor()).collect();
    let rest = scaled.iter().sum::<f64>().round() - rounded.iter().sum::<f64>();
    let mut order: Vec<usize> = (0..amounts.len()).collect();
    // The sort is stable, so of equal hours the earlier one comes first.
    order.sort_by(|&a, &b| scaled[b].fract().total_cmp(&scaled[a].fract()));
    for index in order.into_iter().take(rest as usize) {
        rounded[index] += 1.0;
    }
    Some(rounded.into_iter().map(|amount| amount / steps).collect())
}

/// Gust of one hour from what a source has: its own maximum, the gust at its start or
/// the maximum of a longer period, which is only an upper bound.
pub fn gust_of_hour(
    hour: Interval,
    maxima: &[(Interval, WindSpeed)],
    at_start: Option<WindSpeed>,
) -> Option<Gust> {
    let own = maxima.iter().find(|(period, _)| *period == hour);
    if let Some(&(_, speed)) = own {
        return Some(Gust {
            speed,
            kind: GustKind::HourMaximum,
        });
    }
    let longer = || {
        maxima
            .iter()
            .filter(|(period, _)| period.start() <= hour.start() && period.end() >= hour.end())
            .min_by_key(|(period, _)| period.duration_s())
            .map(|&(_, speed)| speed)
    };
    Some(Gust {
        speed: at_start.or_else(longer)?,
        kind: GustKind::Proxy,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::SpeedUnit;

    fn hours(start: i64, end: i64) -> Interval {
        let run: UtcSecond = "2026-12-29T00:00:00Z".parse().unwrap();
        let at = |hour: i64| run.checked_add(hour * 3600).unwrap();
        Interval::new(at(start), at(end)).unwrap()
    }

    fn total(origin: &'static str, start: i64, end: i64, amount: f64) -> Total<&'static str> {
        Total {
            origin,
            interval: hours(start, end),
            amount,
            error: 0.05,
        }
    }

    fn amount(period: Interval, totals: &[Total<&'static str>]) -> Result<f64, NoPart> {
        amount_over(&"a", period, totals).map(|part| part.amount)
    }

    #[test]
    fn periods_of_the_plan_keep_their_water() {
        // A12: a three hour and a six hour total of the same window.
        let totals = [total("a", 66, 69, 1.5), total("a", 66, 72, 4.0)];
        assert_eq!(amount(hours(66, 69), &totals), Ok(1.5));
        assert_eq!(amount(hours(69, 72), &totals), Ok(2.5));
        assert_eq!(amount(hours(66, 72), &totals), Ok(4.0));
    }

    #[test]
    fn totals_of_different_starts_are_not_subtracted() {
        let totals = [total("a", 60, 69, 1.5), total("a", 66, 72, 4.0)];
        assert_eq!(amount(hours(69, 72), &totals), Err(NoPart::Absent));
        // Nor are those of another run or member.
        let totals = [total("b", 66, 69, 1.5), total("a", 66, 72, 4.0)];
        assert_eq!(amount(hours(69, 72), &totals), Err(NoPart::Absent));
        assert_eq!(amount(hours(66, 69), &totals), Err(NoPart::Absent));
        let totals = [total("a", 66, 69, 1.5), total("b", 66, 72, 4.0)];
        assert_eq!(amount(hours(69, 72), &totals), Err(NoPart::Absent));
    }

    #[test]
    fn totals_from_the_start_of_the_run_replace_the_missing_short_ones() {
        let long = [total("a", 0, 69, 20.0), total("a", 0, 72, 22.4)];
        let near = |got: Result<f64, _>, expected: f64| (got.unwrap() - expected).abs() < 1e-9;
        assert!(near(amount(hours(69, 72), &long), 2.4));
        // The second start of the window has only one of its totals.
        let mut totals = long.to_vec();
        totals.push(total("a", 66, 72, 4.0));
        assert!(near(amount(hours(69, 72), &totals), 2.4));
        // With both the window is preferred.
        totals.push(total("a", 66, 69, 1.5));
        assert_eq!(amount(hours(69, 72), &totals), Ok(2.5));
    }

    #[test]
    fn only_the_rest_of_packing_becomes_zero() {
        let rest = |later: f64| {
            let totals = [total("a", 66, 69, 1.5), total("a", 66, 72, later)];
            amount_over(&"a", hours(69, 72), &totals)
        };
        let zero = Part {
            amount: 0.0,
            is_rounded: true,
        };
        assert_eq!(rest(1.4375), Ok(zero));
        assert_eq!(rest(1.375), Err(NoPart::Negative(-0.125)));
        assert!(!rest(1.5).unwrap().is_rounded);
        assert_eq!(rest(f64::NAN), Err(NoPart::Absent));
    }

    #[test]
    fn means_are_subtracted_as_energy() {
        let mean = |end: i64, power: f64| Total::from_mean("a", hours(66, end), power, 0.5);
        let totals = [mean(69, 100.0), mean(72, 200.0)];
        let part = amount_over(&"a", hours(69, 72), &totals).unwrap();
        assert_eq!(part.amount / (3.0 * 3600.0), 300.0);
        assert_eq!(totals[1].error, 0.5 * 6.0 * 3600.0);
    }

    #[test]
    fn water_follows_the_hourly_models() {
        let wet = [Some(1.0), Some(0.0), Some(2.0)];
        assert_eq!(spread(6.0, 3, &[&wet]), Some(vec![2.0, 0.0, 4.0]));
        // Only the proportions matter, not how much water the other model has.
        let little = [Some(0.125), Some(0.0), Some(0.25)];
        assert_eq!(spread(6.0, 3, &[&little]), Some(vec![2.0, 0.0, 4.0]));
        let other = [Some(0.0), Some(3.0), Some(0.0)];
        assert_eq!(spread(6.0, 3, &[&wet, &other]), Some(vec![1.0, 3.0, 2.0]));
        // A gap leaves the whole model out, it is not a dry hour.
        let gap = [Some(5.0), None, Some(0.0)];
        assert_eq!(spread(6.0, 3, &[&wet, &gap]), Some(vec![2.0, 0.0, 4.0]));
        let short = [Some(5.0)];
        assert_eq!(spread(6.0, 3, &[&short, &gap]), Some(vec![2.0; 3]));
        assert_eq!(spread(6.0, 3, &[&[Some(0.0); 3]]), Some(vec![2.0; 3]));
        for bad in [-1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(spread(bad, 3, &[]), None);
        }
        assert_eq!(spread(6.0, 0, &[]), None);
    }

    #[test]
    fn worse_period_is_never_cut() {
        let chosen = |windows: &[(i64, i64)]| {
            let windows: Vec<_> = windows.iter().map(|&(a, b)| hours(a, b)).collect();
            stitch(hours(76, 77).start(), 6, &(1..5), &windows)
        };
        // Hour 80 is absent in the better run, the worse one has three hours together.
        let better = [(76, 77), (77, 78), (78, 79), (79, 80), (81, 82)];
        let mut all = better.to_vec();
        all.extend([(75, 78), (78, 81), (81, 84)]);
        let expected = [Some(0), Some(1), Some(6), Some(6), Some(6), Some(4)];
        assert_eq!(chosen(&all), expected);
        // With whole hours of its own the worse run fills only the gap.
        all.insert(5, (80, 81));
        let expected = [Some(0), Some(1), Some(2), Some(3), Some(5), Some(4)];
        assert_eq!(chosen(&all), expected);
        // Neither of two crossing periods may be cut, so the last hours stay empty.
        assert_eq!(
            chosen(&[(76, 79), (78, 81)]),
            [Some(0), Some(0), Some(0), None, None, None]
        );
        // A period may begin before the hours that are wanted and end after them.
        assert_eq!(chosen(&[(75, 78), (81, 84)])[..2], [Some(0); 2]);
        assert_eq!(chosen(&[(75, 78), (81, 84)])[5], Some(1));
        assert_eq!(chosen(&[(70, 76), (82, 84)]), [None; 6]);
        // For an hour that is not wanted nothing gives way.
        assert_eq!(chosen(&[(77, 78), (76, 78)])[..2], [None, Some(0)]);
        assert_eq!(chosen(&[(76, 77), (76, 78)])[..2], [Some(1); 2]);
    }

    #[test]
    fn water_is_conserved_before_and_after_rounding() {
        for case in 0..2000_u32 {
            // Cheap numbers without any order.
            let number = |salt: u32| f64::from((case * 7919 + salt * 104_729) % 10_007) / 997.0;
            let shares: Vec<_> = (1..=6).map(|salt| Some(number(salt))).collect();
            let total = number(0);
            let parts = spread(total, 6, &[&shares]).unwrap();
            assert!((parts.iter().sum::<f64>() - total).abs() <= 1e-5);
            let rounded = round_together(&parts, 100.0).unwrap();
            let sum: f64 = rounded.iter().sum();
            assert!((sum - (total * 100.0).round() / 100.0).abs() < 1e-9);
            let close = |(a, b): (&f64, &f64)| (a - b).abs() < 0.01 + 1e-9;
            assert!(rounded.iter().zip(&parts).all(close));
        }
    }

    #[test]
    fn earlier_of_equal_hours_gets_the_rest() {
        let parts = spread(0.01, 3, &[]).unwrap();
        assert_eq!(round_together(&parts, 100.0), Some(vec![0.01, 0.0, 0.0]));
        let parts = [0.002, 0.006, 0.006];
        assert_eq!(round_together(&parts, 100.0), Some(vec![0.0, 0.01, 0.0]));
        assert_eq!(round_together(&[0.1, f64::NAN], 100.0), None);
    }

    #[test]
    fn long_maximum_is_only_a_bound() {
        let speed = |ms: f64| WindSpeed::new(ms, SpeedUnit::MetersPerSecond).unwrap();
        let gust = |ms: f64, kind| {
            Some(Gust {
                speed: speed(ms),
                kind,
            })
        };
        let hour = hours(70, 71);
        let long = (hours(69, 72), speed(20.0));
        let longer = (hours(66, 72), speed(25.0));
        let own = (hour, speed(12.0));
        let of = |maxima: &[_], at_start| gust_of_hour(hour, maxima, at_start);
        assert_eq!(
            of(&[longer, long, own], Some(speed(9.0))),
            gust(12.0, GustKind::HourMaximum)
        );
        assert_eq!(
            of(&[longer, long], Some(speed(9.0))),
            gust(9.0, GustKind::Proxy)
        );
        assert_eq!(of(&[longer, long], None), gust(20.0, GustKind::Proxy));
        // A period that covers only a part of the hour or none of it says nothing.
        assert_eq!(of(&[(hours(71, 74), speed(30.0))], None), None);
    }

    /// J03: the same water as a sum from the start of the run and as a mean flow.
    #[test]
    fn one_amount_is_the_same_however_it_is_told() {
        let sum = |origin, end: i64, metres: f64| Total {
            origin,
            interval: hours(0, end),
            amount: metres * 1000.0,
            error: 0.0,
        };
        let three = amount_over(&"a", hours(6, 9), &[sum("a", 6, 0.001), sum("a", 9, 0.004)]);
        assert!((three.unwrap().amount - 3.0).abs() < 1e-12);
        // Kilograms on a square metre in a second.
        let flow = |amount: f64| Total::from_mean("a", hours(6, 9), amount, 0.0);
        let given = amount_over(&"a", hours(6, 9), &[flow(0.0002)]).unwrap();
        assert!((given.amount - 2.16).abs() < 1e-12);
        let same = amount_over(&"a", hours(6, 9), &[flow(3.0 / 10_800.0)]).unwrap();
        assert!((same.amount - 3.0).abs() < 1e-12);

        // Another member or node, or a sum that has started anew.
        let other = amount_over(&"a", hours(6, 9), &[sum("b", 6, 0.001), sum("a", 9, 0.004)]);
        assert_eq!(other, Err(NoPart::Absent));
        let anew = Total {
            interval: hours(3, 6),
            ..sum("a", 6, 0.001)
        };
        let broken = amount_over(&"a", hours(6, 9), &[anew, sum("a", 9, 0.004)]);
        assert_eq!(broken, Err(NoPart::Absent));
    }
}
