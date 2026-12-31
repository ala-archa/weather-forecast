//! How uncertain a number is when the hours of one weather are not independent.

use std::collections::{BTreeMap, BTreeSet};

use super::day;
use crate::domain::UtcHour;

/// Days of a block of hours.
const BLOCK_DAYS: i64 = 5;
const DRAWS: usize = 2500;
const SEED: u64 = 3370;

/// SplitMix64 of Steele, Lea and Flood: the same numbers on every machine.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        ((u128::from(self.next()) * limit as u128) >> 64) as usize
    }
}

/// Puts the hours into blocks of so many days counted from the first one. Blocks that share a
/// spell, given by its first and last hour, are one. A short block at the end joins the
/// one before it.
fn blocks<'a, T>(
    days: i64,
    from: UtcHour,
    cases: &'a [(UtcHour, T)],
    spells: &[(UtcHour, UtcHour)],
) -> Vec<Vec<&'a T>> {
    let number = |hour: UtcHour| (day(hour) - day(from)).div_euclid(days);
    let continued: BTreeSet<i64> = spells
        .iter()
        .flat_map(|(first, last)| number(*first) + 1..=number(*last))
        .collect();
    let start = |hour| {
        let mut block = number(hour);
        while continued.contains(&block) {
            block -= 1;
        }
        block
    };
    let mut found = BTreeMap::<i64, Vec<&T>>::new();
    for (hour, case) in cases {
        found.entry(start(*hour)).or_default().push(case);
    }
    let last = cases.iter().map(|(hour, _)| *hour).max();
    let is_short = last.is_some_and(|last| {
        let is_cut = (day(last) - day(from)).rem_euclid(days) != days - 1;
        is_cut && start(last) == number(last)
    });
    let mut found: Vec<_> = found.into_values().collect();
    if is_short
        && found.len() > 1
        && let Some(edge) = found.pop()
        && let Some(before) = found.last_mut()
    {
        before.extend(edge);
    }
    found
}

/// How the values are drawn and how sure the bounds are.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Drawing {
    /// Length of a block. What is remembered longer than the weather needs a longer one.
    pub days: i64,
    /// Of the values between the bounds. Several candidates at once need a larger one.
    pub share: f64,
}

impl Default for Drawing {
    fn default() -> Self {
        Self {
            days: BLOCK_DAYS,
            share: 0.95,
        }
    }
}

/// Number of the blocks and the bounds that 95 % of the values lie between when whole
/// blocks are drawn again and again. There are no bounds for a single block, nor for a
/// value that is not always there.
pub fn interval<T>(
    from: UtcHour,
    cases: &[(UtcHour, T)],
    value: impl Fn(&[&T]) -> Option<f64>,
) -> (usize, Option<(f64, f64)>) {
    interval_by(&Drawing::default(), from, cases, value)
}

/// The same with another length of the blocks or another share.
pub fn interval_by<T>(
    drawing: &Drawing,
    from: UtcHour,
    cases: &[(UtcHour, T)],
    value: impl Fn(&[&T]) -> Option<f64>,
) -> (usize, Option<(f64, f64)>) {
    draw(drawing, from, cases, &[], value)
}

/// The usual interval when no spell may be cut by the edge of a block.
pub fn interval_of_spells<T>(
    from: UtcHour,
    cases: &[(UtcHour, T)],
    spells: &[(UtcHour, UtcHour)],
    value: impl Fn(&[&T]) -> Option<f64>,
) -> (usize, Option<(f64, f64)>) {
    draw(&Drawing::default(), from, cases, spells, value)
}

fn draw<T>(
    drawing: &Drawing,
    from: UtcHour,
    cases: &[(UtcHour, T)],
    spells: &[(UtcHour, UtcHour)],
    value: impl Fn(&[&T]) -> Option<f64>,
) -> (usize, Option<(f64, f64)>) {
    let blocks = blocks(drawing.days, from, cases, spells);
    if blocks.len() < 2 {
        return (blocks.len(), None);
    }
    let mut random = Random(SEED);
    let draw = |_| {
        let drawn = (0..blocks.len()).filter_map(|_| blocks.get(random.below(blocks.len())));
        value(&drawn.flatten().copied().collect::<Vec<_>>())
    };
    let values: Option<Vec<f64>> = (0..DRAWS).map(draw).collect();
    let bounds = values.and_then(|mut values| {
        values.sort_unstable_by(f64::total_cmp);
        let at = |share: f64| {
            let place = share * (values.len() as f64 - 1.0);
            let of = |place: f64| values.get(place as usize).copied();
            let (low, high) = (of(place.floor())?, of(place.ceil())?);
            Some(low + (high - low) * place.fract())
        };
        let edge = (1.0 - drawing.share) / 2.0;
        Some((at(edge)?, at(1.0 - edge)?))
    });
    (blocks.len(), bounds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hour(number: i64) -> UtcHour {
        let first: UtcHour = "2026-12-01T00:00:00Z".parse().unwrap();
        first.checked_add(number).unwrap()
    }

    fn sizes(hours: impl IntoIterator<Item = i64>) -> Vec<usize> {
        let cases: Vec<_> = hours.into_iter().map(|one| (hour(one), one)).collect();
        blocks(BLOCK_DAYS, hour(6), &cases, &[])
            .iter()
            .map(Vec::len)
            .collect()
    }

    #[test]
    fn spell_is_never_cut_by_the_edge_of_a_block() {
        let cases: Vec<_> = (0..20).map(|day| (hour(day * 24), day)).collect();
        let sizes = |spells: &[(i64, i64)]| {
            let hours = |(first, last): &(i64, i64)| (hour(first * 24), hour(last * 24));
            let spells: Vec<_> = spells.iter().map(hours).collect();
            let found = blocks(BLOCK_DAYS, hour(0), &cases, &spells);
            found.iter().map(Vec::len).collect::<Vec<_>>()
        };
        assert_eq!(sizes(&[]), [5, 5, 5, 5]);
        assert_eq!(sizes(&[(5, 9)]), [5, 5, 5, 5]);
        assert_eq!(sizes(&[(4, 5)]), [10, 5, 5]);
        assert_eq!(sizes(&[(3, 5), (9, 10)]), [15, 5]);
        assert_eq!(sizes(&[(4, 16)]), [20]);
        // The short end belongs to the spell already and takes no other block with it.
        let short: Vec<_> = cases[..17].to_vec();
        let found = blocks(
            BLOCK_DAYS,
            hour(0),
            &short,
            &[(hour(14 * 24), hour(15 * 24))],
        );
        assert_eq!(found.iter().map(Vec::len).collect::<Vec<_>>(), [5, 5, 7]);
    }

    #[test]
    fn short_block_at_the_end_joins_the_one_before() {
        assert_eq!(sizes(0..240), [120, 120]);
        assert_eq!(sizes(0..216), [216]);
        assert_eq!(sizes(0..217), [120, 97]);
        assert_eq!(sizes(0..24), [24]);
        // Nothing stands for the days without a value.
        assert_eq!(sizes((0..120).chain(480..600)), [120, 120]);
        assert_eq!(sizes([]), [0; 0]);
    }

    #[test]
    fn surer_bounds_are_wider() {
        let cases: Vec<_> = (0..2400)
            .map(|one| (hour(one), (one / 120) as f64))
            .collect();
        let mean = |some: &[&f64]| Some(some.iter().copied().sum::<f64>() / some.len() as f64);
        let of = |share| {
            let drawing = Drawing {
                share,
                ..Drawing::default()
            };
            interval_by(&drawing, hour(0), &cases, mean).1.unwrap()
        };
        let (low, high) = of(0.95);
        assert_eq!(interval(hour(0), &cases, mean).1, Some((low, high)));
        let (lower, higher) = of(0.99);
        assert!(lower < low && high < higher);
    }

    #[test]
    fn longer_blocks_hold_more_days() {
        let cases: Vec<_> = (0..480).map(|one| (hour(one), 0.0)).collect();
        let count = |days| {
            let drawing = Drawing {
                days,
                ..Drawing::default()
            };
            interval_by(&drawing, hour(0), &cases, |_: &[&f64]| Some(0.0)).0
        };
        assert_eq!((count(5), count(10), count(20)), (4, 2, 1));
    }

    #[test]
    fn numbers_are_those_of_the_reference() {
        // The first ones of the published generator for the seed 1234567.
        let mut random = Random(1_234_567);
        assert_eq!(random.next(), 6_457_827_717_110_365_317);
        assert_eq!(random.next(), 3_203_168_211_198_807_973);
    }

    #[test]
    fn whole_blocks_are_drawn() {
        let mean = |cases: &[&f64]| {
            let sum: f64 = cases.iter().copied().sum();
            (!cases.is_empty()).then(|| sum / cases.len() as f64)
        };
        // Within a block all hours are alike, so the bounds stay as wide as the blocks.
        let value = |one: i64| if one / 120 % 2 == 0 { -1.0 } else { 1.0 };
        let cases: Vec<_> = (0..480).map(|one| (hour(one), value(one))).collect();
        assert_eq!(interval(hour(0), &cases, mean), (4, Some((-1.0, 1.0))));
        assert_eq!(interval(hour(0), &cases[..120], mean), (1, None));
        let never = |_: &[&f64]| None;
        assert_eq!(interval(hour(0), &cases, never), (4, None));
        // A block of one hour does not count as much as a full one.
        let few: Vec<_> = cases[..120]
            .iter()
            .chain(&cases[239..240])
            .copied()
            .collect();
        let (_, Some((low, high))) = interval(hour(0), &few, mean) else {
            panic!("no bounds");
        };
        assert_eq!((low, high), (-1.0, 1.0));
        let middle = |cases: &[&f64]| mean(cases).filter(|one| one.abs() < 1.0).or(Some(0.0));
        let (_, Some((low, _))) = interval(hour(0), &few, middle) else {
            panic!("no bounds");
        };
        assert!((low + 119.0 / 121.0).abs() < 1e-12);
    }
}
