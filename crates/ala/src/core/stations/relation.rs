//! How alike the errors at two stations are. It only describes: no number here is a
//! weight of a forecast.

use std::collections::{BTreeMap, BTreeSet};

use super::blocks::interval;
use super::day;
use crate::domain::{UtcHour, UtcOffset};

/// Values of one station by the hour.
pub type Hourly = BTreeMap<UtcHour, f64>;

#[derive(Debug, Clone, PartialEq)]
pub struct Relation {
    pub hours: usize,
    pub dates: usize,
    pub blocks: usize,
    /// Of Pearson. Absent when one of the stations always has the same value.
    pub r: Option<f64>,
    /// 95 % by whole blocks of days.
    pub interval: Option<(f64, f64)>,
}

/// Compares two stations in their common hours.
pub fn relation(one: &Hourly, other: &Hourly) -> Relation {
    let common = one.iter().filter_map(|(hour, value)| {
        let pair = (*value, *other.get(hour)?);
        Some((*hour, pair))
    });
    let common: Vec<_> = common.collect();
    let dates: BTreeSet<_> = common.iter().map(|(hour, _)| day(*hour)).collect();
    let (blocks, interval) = common
        .first()
        .map_or((0, None), |(first, _)| interval(*first, &common, pearson));
    Relation {
        hours: common.len(),
        dates: dates.len(),
        blocks,
        r: pearson(&common.iter().map(|(_, pair)| pair).collect::<Vec<_>>()),
        interval,
    }
}

fn pearson(pairs: &[&(f64, f64)]) -> Option<f64> {
    let count = pairs.len() as f64;
    let sum = |of: fn(&(f64, f64)) -> f64| pairs.iter().map(|pair| of(pair)).sum::<f64>();
    let (left, right) = (sum(|pair| pair.0) / count, sum(|pair| pair.1) / count);
    // Means of equal numbers may differ from them by the rounding.
    let varies = |of: fn(&(f64, f64)) -> f64| {
        let first = pairs.first().map(|pair| of(pair));
        pairs.iter().any(|pair| Some(of(pair)) != first)
    };
    if !varies(|pair| pair.0) || !varies(|pair| pair.1) {
        return None;
    }
    let (mut both, mut of_left, mut of_right) = (0.0, 0.0, 0.0);
    for (one, other) in pairs {
        both += (one - left) * (other - right);
        of_left += (one - left).powi(2);
        of_right += (other - right).powi(2);
    }
    Some(both / (of_left * of_right).sqrt())
}

/// Change of a value since the same hour of the day before. There is none where that hour
/// has no value.
pub fn daily_change(values: &Hourly) -> Hourly {
    let change = |(&hour, value): (&UtcHour, &f64)| {
        let before = values.get(&hour.checked_add(-24).ok()?)?;
        Some((hour, value - before))
    };
    values.iter().filter_map(change).collect()
}

/// Values without the mean of the same month and hour of the local day. The means come from
/// the whole period, so nothing of this may go into a forecast.
pub fn without_cycle(values: &Hourly, local: UtcOffset) -> Hourly {
    let mut groups = BTreeMap::<(String, i64), (f64, f64)>::new();
    for (&hour, value) in values {
        let (sum, count) = groups.entry(cycle(hour, local)).or_default();
        *sum += value;
        *count += 1.0;
    }
    let rest = |(&hour, value): (&UtcHour, &f64)| {
        let (sum, count) = groups.get(&cycle(hour, local))?;
        Some((hour, value - sum / count))
    };
    values.iter().filter_map(rest).collect()
}

/// Month with its year and the hour of the day.
fn cycle(hour: UtcHour, local: UtcOffset) -> (String, i64) {
    let date = local.date(hour.start());
    let month = date.get(..7).unwrap_or_default().to_owned();
    (month, local.second_of_day(hour.start()) / 3600)
}

#[cfg(test)]
mod tests {
    use super::*;

    const BISHKEK: UtcOffset = UtcOffset::from_minutes(360);

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-11-30T17:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn hourly(hours: std::ops::Range<i64>, value: impl Fn(i64) -> f64) -> Hourly {
        hours.map(|one| (hour(one), value(one))).collect()
    }

    #[test]
    fn t15_errors_are_compared_only_in_common_hours() {
        let one = hourly(0..300, |one| (one % 7) as f64);
        let other = hourly(100..400, |one| 3.0 - 2.0 * (one % 7) as f64);
        let found = relation(&one, &other);
        assert_eq!((found.hours, found.dates), (200, 10));
        assert!((found.r.unwrap() + 1.0).abs() < 1e-12);
        assert_eq!(relation(&one, &hourly(300..400, |_| 1.0)).r, None);
    }

    #[test]
    fn t15_value_that_never_changes_has_no_relation() {
        let one = hourly(0..300, |one| (one % 7) as f64);
        let found = relation(&one, &hourly(0..300, |_| 0.1));
        assert_eq!((found.hours, found.r, found.interval), (300, None, None));
    }

    #[test]
    fn t15_daily_change_does_not_jump_over_a_gap() {
        let mut values = hourly(0..73, |one| one as f64);
        values.remove(&hour(24));
        let found = daily_change(&values);
        assert_eq!(found.len(), 73 - 24 - 2);
        assert!(found.values().all(|one| *one == 24.0));
        assert_eq!(found.get(&hour(48)), None);
    }

    #[test]
    fn t15_cycle_is_of_the_month_and_hour_of_bishkek() {
        // The first hour is 23:00 of the last day of November there.
        let values = hourly(0..49, |one| if one == 0 { 50.0 } else { (one % 24) as f64 });
        let found = without_cycle(&values, BISHKEK);
        assert_eq!(found.len(), 49);
        assert!(found.values().all(|one| one.abs() < 1e-12));
        // The next one begins December, so it belongs to the same hour a day later.
        let values = hourly(0..49, |one| if one == 25 { 3.0 } else { 1.0 });
        let found = without_cycle(&values, BISHKEK);
        let of = |one| found.get(&hour(one)).copied();
        assert_eq!((of(1), of(25)), (Some(-1.0), Some(1.0)));
        // Seven hours ahead the first hour belongs to December as well.
        let found = without_cycle(&values, UtcOffset::from_minutes(420));
        assert_eq!(found.get(&hour(0)).copied(), Some(0.0));
        let values = hourly(0..49, |one| if one == 0 { 3.0 } else { 1.0 });
        let first = |minutes| {
            let found = without_cycle(&values, UtcOffset::from_minutes(minutes));
            found.get(&hour(0)).copied()
        };
        assert_eq!((first(360), first(420)), (Some(0.0), Some(4.0 / 3.0)));
    }
}
