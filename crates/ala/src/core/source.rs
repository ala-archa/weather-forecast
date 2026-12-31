//! Temperature of single sources at a place, beside the forecast and never in it.
//!
//! These runs have no family, so none of them can get a voice in [`super::Inputs`].

use std::collections::BTreeMap;

use thiserror::Error;

use super::moment::{Interpolated, Series};
use super::profile::{Profile, ProfileError, Unusable};
use super::shift::{ModelAir, Shift, Shifted, Unshifted, shifted};
use super::snow::is_half;
use crate::domain::{Pressure, PressureUnit, UtcSecond};
use crate::geo::Fit;

/// Which nodes stand for a place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grid {
    /// Only the closest one.
    Nearest,
    /// Those that the forecast takes, with the same weights.
    Native,
}

impl Grid {
    pub const ALL: [Self; 2] = [Self::Nearest, Self::Native];

    pub fn id(self) -> &'static str {
        match self {
            Self::Nearest => "nearest",
            Self::Native => "native",
        }
    }
}

/// Nodes around a place by their positions in the geometry, the weights make 1 together.
#[derive(Debug, Clone, PartialEq)]
pub struct Footprint {
    pub nodes: Vec<(usize, f64)>,
    pub fit: Fit,
}

/// Free air above a node, from the bottom up.
#[derive(Debug, Clone)]
pub struct SourceColumn {
    /// At the ground in hPa.
    pub pressure: Series,
    /// Heights in metres and temperatures in °C.
    pub levels: Vec<(Pressure, [Series; 2])>,
}

#[derive(Debug, Clone)]
pub struct SourceNode {
    /// Height of the ground of the model.
    pub ground: Option<f64>,
    /// In °C at 2 m.
    pub temperature: Series,
    /// Absent when the source gives no levels.
    pub column: Option<SourceColumn>,
}

/// One run of one source.
#[derive(Debug, Clone)]
pub struct SourceRun {
    pub start: UtcSecond,
    pub nodes: BTreeMap<usize, SourceNode>,
    /// In the order of [`Grid::ALL`], `None` when the nodes say nothing about the place.
    pub footprints: [Option<Footprint>; 2],
}

/// Why a source gives no temperature.
#[derive(Debug, Clone, PartialEq, Error)]
pub enum Untold {
    #[error("there is no fresh run")]
    NoRun,
    #[error("the place is too far from the nodes")]
    FarNodes,
    #[error("less than half of the weight of the nodes is left")]
    FewNodes,
    #[error(transparent)]
    Unshifted(#[from] Unshifted),
    #[error("there is no profile: {0}")]
    Profile(#[from] ProfileError),
}

/// Share of one node in a temperature.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodePart {
    /// Position in the geometry.
    pub node: usize,
    pub shifted: Shifted,
    /// Levels that the profile was made without, absent for the ways without a profile.
    pub excluded: Option<usize>,
}

/// Temperature of one run at the height of the place.
#[derive(Debug, Clone, PartialEq)]
pub struct Told {
    /// Position among the runs of the source.
    pub run: usize,
    /// In °C at 2 m.
    pub temperature: f64,
    /// Moments of the source that it comes from.
    pub supports: [UtcSecond; 2],
    pub parts: Vec<NodePart>,
}

/// Temperature of a source at one moment in all ways, in the order of [`Shift::ALL`].
///
/// The latest run that has it serves all of them, or the ways would be compared with
/// each other on different runs. A way that has no data there gives nothing.
pub fn told(
    runs: &[SourceRun],
    grid: Grid,
    (time, place): (UtcSecond, f64),
) -> [Result<Told, Untold>; 6] {
    let at = |run: usize, way| runs[run].told(run, (grid, way), (time, place));
    let has = |way| (0..runs.len()).find(|&run| at(run, way).is_ok());
    let best = has(Shift::K65).or_else(|| has(Shift::Raw)).unwrap_or(0);
    Shift::ALL.map(|way| {
        if runs.is_empty() {
            Err(Untold::NoRun)
        } else {
            at(best, way)
        }
    })
}

/// Means of three sources with fixed members. The coarser grid of IFS is in none of them,
/// it neither replaces the finer one nor adds to it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mix {
    Trio,
    TrioAi,
}

impl Mix {
    pub const ALL: [Self; 2] = [Self::Trio, Self::TrioAi];

    pub fn id(self) -> &'static str {
        match self {
            Self::Trio => "trio",
            Self::TrioAi => "trio-ai",
        }
    }

    pub fn sources(self) -> [&'static str; 3] {
        match self {
            Self::Trio => ["gfs025", "icon13", "ifs_o1280"],
            Self::TrioAi => ["gfs025", "icon13", "aifs025"],
        }
    }

    /// Without one of its members there is no mean, the others do not take its weight.
    pub fn mean(temperatures: [Option<f64>; 3]) -> Option<f64> {
        let [Some(one), Some(two), Some(three)] = temperatures else {
            return None;
        };
        Some((one + two + three) / 3.0)
    }
}

impl SourceRun {
    pub fn footprint(&self, grid: Grid) -> Option<&Footprint> {
        self.footprints[grid as usize].as_ref()
    }

    /// Every node is brought to the height of the place first, then they are averaged.
    fn told(
        &self,
        run: usize,
        (grid, way): (Grid, Shift),
        at: (UtcSecond, f64),
    ) -> Result<Told, Untold> {
        let footprint = self.footprint(grid).ok_or(Untold::FarNodes)?;
        let (mut sum, mut weight) = (0.0, 0.0);
        let mut supports = None;
        let mut parts = Vec::new();
        let mut reason = None;
        for &(position, share) in &footprint.nodes {
            let Some(node) = self.nodes.get(&position) else {
                continue;
            };
            match node.told(way, at) {
                Ok((found, shifted, excluded)) => {
                    sum += share * shifted.temperature;
                    weight += share;
                    supports = Some(found.supports);
                    parts.push(NodePart {
                        node: position,
                        shifted,
                        excluded,
                    });
                }
                Err(other) => {
                    reason.get_or_insert(other);
                }
            }
        }
        let Some(supports) = supports else {
            return Err(reason.unwrap_or(Unshifted::NoTemperature.into()));
        };
        if !is_half(weight, 1.0) {
            return Err(Untold::FewNodes);
        }
        Ok(Told {
            run,
            temperature: sum / weight,
            supports,
            parts,
        })
    }
}

impl SourceNode {
    fn told(
        &self,
        way: Shift,
        (time, place): (UtcSecond, f64),
    ) -> Result<(Interpolated, Shifted, Option<usize>), Untold> {
        let found = self.temperature.found(time);
        let found = found.ok_or(Unshifted::NoTemperature)?;
        let profile = match way {
            Shift::Profile | Shift::Free => Some(self.profile(time)?),
            Shift::Raw | Shift::K45 | Shift::K65 | Shift::K85 => None,
        };
        let air = ModelAir {
            ground: self.ground,
            temperature: Some(found.value),
            profile: profile.as_ref(),
        };
        let excluded = profile.as_ref().map(|profile| profile.excluded().len());
        Ok((found, shifted(way, air, place)?, excluded))
    }

    /// The values are brought to the moment first, only then it is seen which are usable.
    fn profile(&self, time: UtcSecond) -> Result<Profile, Untold> {
        let ground = self.ground.ok_or(Unshifted::NoSurfaceHeight)?;
        let column = self.column.as_ref().ok_or(Unshifted::NoProfile)?;
        let absent = |name: &str| Unusable::Absent(name.to_owned());
        let bottom = column.pressure.at(time);
        let bottom = bottom.and_then(|hpa| Pressure::new(hpa, PressureUnit::HPa).ok());
        let bottom = bottom.ok_or_else(|| ProfileError::NoSurfacePressure(absent("pressure")))?;
        let levels = column
            .levels
            .iter()
            .map(|(pressure, [height, temperature])| {
                let height = height.at(time).ok_or_else(|| absent("height"));
                let temperature = temperature.at(time).ok_or_else(|| absent("temperature"));
                (
                    *pressure,
                    height.and_then(|height| Ok((height, temperature?))),
                )
            });
        Ok(Profile::new(ground, bottom, levels)?)
    }
}
