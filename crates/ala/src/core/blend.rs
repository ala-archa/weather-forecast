use thiserror::Error;

use super::column::{Estimate, Missing};
use super::snow::is_half;
use crate::domain::{Family, Flags};

/// Why a family says nothing about a value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum Absent {
    #[error("there is no fresh run")]
    NoRun,
    #[error("the place is too far from the nodes")]
    FarNodes,
    #[error("no whole period of the source covers the hour")]
    NoPeriod,
    #[error("the wind of the members is not loaded")]
    NoWind,
    #[error("less than half of the weight of the nodes is left")]
    FewNodes,
    #[error(transparent)]
    Value(#[from] Missing),
}

/// Value of one family at a place, or several values that belong together.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Voice<const N: usize> {
    /// Position of the run among the inputs.
    pub run: usize,
    pub values: [f64; N],
    pub flags: Flags,
    /// Nodes that have taken part, a bit for each in the order of the stencil.
    pub nodes: u8,
}

/// Mean of the nodes around a place. Those without a value leave their weight to the others.
pub(super) struct Mean<const N: usize> {
    sum: [f64; N],
    weight: f64,
    flags: Flags,
    nodes: u8,
    absent: Option<Absent>,
}

impl<const N: usize> Mean<N> {
    pub fn new(flags: Flags) -> Self {
        Self {
            sum: [0.0; N],
            weight: 0.0,
            flags,
            nodes: 0,
            absent: None,
        }
    }

    pub fn add(&mut self, slot: usize, weight: f64, value: Result<Estimate<[f64; N]>, Absent>) {
        match value {
            Ok(value) => {
                for (sum, value) in self.sum.iter_mut().zip(value.value) {
                    *sum += weight * value;
                }
                self.weight += weight;
                self.flags |= value.flags;
                self.nodes |= 1 << slot;
            }
            Err(reason) => {
                self.absent.get_or_insert(reason);
            }
        }
    }

    pub fn voice(self, run: usize) -> Result<Voice<N>, Absent> {
        if self.nodes == 0 {
            return Err(self.absent.unwrap_or(Absent::Value(Missing::NotGiven)));
        }
        // The weights of a stencil make 1 together.
        if !is_half(self.weight, 1.0) {
            return Err(Absent::FewNodes);
        }
        Ok(Voice {
            run,
            values: self.sum.map(|sum| sum / self.weight),
            flags: self.flags,
            nodes: self.nodes,
        })
    }
}

/// Mean of the families, each with one voice.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blend<const N: usize> {
    /// `None` when no family has a value.
    pub values: Option<[f64; N]>,
    pub flags: Flags,
    /// In the order of [`Family::ALL`].
    pub voices: [Result<Voice<N>, Absent>; 3],
}

impl<const N: usize> Blend<N> {
    pub(super) fn new(voices: [Result<Voice<N>, Absent>; 3]) -> Self {
        let mut sum = [0.0; N];
        let mut flags = Flags::NONE;
        let mut count = 0;
        for voice in voices.iter().flatten() {
            for (sum, value) in sum.iter_mut().zip(voice.values) {
                *sum += value;
            }
            flags |= voice.flags;
            count += 1;
        }
        Self {
            values: (count > 0).then(|| sum.map(|sum| sum / f64::from(count))),
            flags: flags | completeness(count, count),
            voices,
        }
    }
}

/// Remarks about the number of families that have a value and that have been used.
pub(super) fn completeness(present: u32, used: u32) -> Flags {
    let mut flags = Flags::NONE;
    if (present as usize) < Family::ALL.len() {
        flags |= Flags::MISSING_INPUT;
    }
    if used == 1 {
        flags |= Flags::DEGRADED;
    }
    flags
}
