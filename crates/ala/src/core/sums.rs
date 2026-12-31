//! Water over the whole time of a rain gauge in the members of two ensembles.
//!
//! This is for a comparison with measured sums only. Each ensemble keeps its own members,
//! nodes and run: the member 7 of one has nothing to do with the member 7 of the other.

use super::interval::{NoPart, amount_over};
use super::scenarios::{EnsembleRun, Member};
use crate::domain::{Ensemble, Interval, UtcSecond};

/// The amounts in mm are for this length only.
const EXCEEDED_MM: [f64; 2] = [1.0, 5.0];
const EXCEEDED_OVER_S: i64 = 12 * 3600;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoSum {
    /// The node was not loaded or not all of its members are there.
    NoNode,
    /// The source has no bounds at the ends of the window. Another window is not a
    /// replacement.
    OtherBounds,
    /// Of this member, by its number in the ensemble.
    Member(usize, NoPart),
}

/// Sums of all members of one run at one node over exactly one window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowSums {
    pub ensemble: Ensemble,
    pub run: UtcSecond,
    /// In the mesh of the run.
    pub node: usize,
    pub window: Interval,
    /// In mm, by the number of the member.
    pub amounts: Vec<f64>,
}

/// What the scenarios say about the sum of a window.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SumForecast {
    pub mean: f64,
    /// 10, 50 and 90 % of the weight.
    pub quantiles: [f64; 3],
    /// Shares of the weight with at least 1 and 5 mm. Only for twelve hours.
    pub exceeded: Option<[f64; 2]>,
}

impl WindowSums {
    /// Nothing without a single one of the members.
    pub fn new(run: &EnsembleRun, node: usize, window: Interval) -> Result<Self, NoSum> {
        let members = run.nodes.get(node).and_then(Option::as_ref);
        let members = members.filter(|members| members.len() == run.ensemble.members());
        let members = members.ok_or(NoSum::NoNode)?;
        let parts = parts_of(window, &run.water_periods);
        let amounts = members.iter().enumerate().map(|(number, member)| {
            sum(member, window, parts.as_deref()).map_err(|reason| match reason {
                Some(reason) => NoSum::Member(number, reason),
                None => NoSum::OtherBounds,
            })
        });
        Ok(Self {
            ensemble: run.ensemble,
            run: run.start,
            node,
            window,
            amounts: amounts.collect::<Result<_, _>>()?,
        })
    }

    pub fn forecast(&self) -> Option<SumForecast> {
        forecast(self.window, &[&self.amounts])
    }

    /// Both ensembles with the same weight, whatever the number of their members is.
    /// Nothing when they are not of the same window and of runs of the same time.
    pub fn together(&self, other: &Self) -> Option<SumForecast> {
        let is_pair =
            self.ensemble != other.ensemble && (self.window, self.run) == (other.window, other.run);
        if !is_pair {
            return None;
        }
        forecast(self.window, &[&self.amounts, &other.amounts])
    }
}

/// Periods of the source that make up the window without gaps.
fn parts_of(window: Interval, periods: &[Interval]) -> Option<Vec<Interval>> {
    let mut parts = Vec::new();
    let mut reached = window.start();
    while reached < window.end() {
        let next = periods
            .iter()
            .filter(|one| one.start() == reached && one.end() <= window.end())
            .min_by_key(|one| one.end())?;
        reached = next.end();
        parts.push(*next);
    }
    Some(parts)
}

/// A difference of two sums loses less to packing than many of them, so it goes first.
fn sum(
    member: &Member,
    window: Interval,
    parts: Option<&[Interval]>,
) -> Result<f64, Option<NoPart>> {
    let amount = |period| amount_over(&(), period, &member.water).map(|part| part.amount);
    match amount(window) {
        Ok(amount) => Ok(amount),
        Err(NoPart::Absent) => {
            let parts = parts.ok_or(None)?.iter();
            parts
                .map(|&part| amount(part))
                .sum::<Result<f64, _>>()
                .map_err(Some)
        }
        Err(reason) => Err(Some(reason)),
    }
}

/// Weights are whole numbers here, so nothing is lost on their way to a quantile: a
/// member weighs as much as there are members in the other ensembles.
fn forecast(window: Interval, ensembles: &[&[f64]]) -> Option<SumForecast> {
    let product: usize = ensembles.iter().map(|amounts| amounts.len()).product();
    let whole = product * ensembles.len();
    let mut scenarios: Vec<(f64, usize)> = Vec::new();
    let mut mean = 0.0;
    for amounts in ensembles {
        let size = amounts.len();
        mean += amounts.iter().sum::<f64>() / size as f64 / ensembles.len() as f64;
        let weight = product.checked_div(size)?;
        scenarios.extend(amounts.iter().map(|&amount| (amount, weight)));
    }
    scenarios.sort_by(|(one, _), (other, _)| one.total_cmp(other));
    let quantile = |tenths: usize| {
        let mut reached = 0;
        let mut enough = scenarios.iter().filter(|(_, weight)| {
            reached += weight;
            10 * reached >= tenths * whole
        });
        enough.next().map(|(amount, _)| *amount)
    };
    let exceeded = EXCEEDED_MM.map(|limit| {
        let above = scenarios.iter().filter(|(amount, _)| *amount >= limit);
        above.map(|(_, weight)| weight).sum::<usize>() as f64 / whole as f64
    });
    Some(SumForecast {
        mean,
        quantiles: [quantile(1)?, quantile(5)?, quantile(9)?],
        exceeded: (window.duration_s() == EXCEEDED_OVER_S).then_some(exceeded),
    })
}
