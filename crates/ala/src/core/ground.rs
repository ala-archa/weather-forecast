//! What Sentinel-2 has seen on the ground.
//!
//! Only for diagnostics, no forecast depends on it. A cloud, a shadow or an absent
//! picture say nothing about snow, they never mean that there is none.

use std::iter::Sum;

use thiserror::Error;

use crate::domain::UtcInstant;
use crate::geo::{CELLS, Cell, Frame, Grid, PIXEL_M, SEEN_PIXEL_M, overlaps};

/// Classes of the scene classification map (SCL).
pub const CLASSES: usize = 12;
const VEGETATION: usize = 4;
const BARE: usize = 5;
const WATER: usize = 6;
/// The map does not tell snow from ice.
const SNOW_OR_ICE: usize = 11;

const CELL_M2: u32 = PIXEL_M * PIXEL_M;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ClassError {
    #[error("{0} pixels do not fill the frame")]
    Size(usize),
    #[error("there is no class {0}")]
    Class(u8),
}

/// Classes of the pixels from north to south, then from west to east.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassMap {
    frame: Frame,
    codes: Vec<u8>,
}

impl ClassMap {
    pub fn new(frame: Frame, codes: Vec<u8>) -> Result<Self, ClassError> {
        if codes.len() != frame.len() {
            return Err(ClassError::Size(codes.len()));
        }
        match codes.iter().find(|code| usize::from(**code) >= CLASSES) {
            Some(code) => Err(ClassError::Class(*code)),
            None => Ok(Self { frame, codes }),
        }
    }

    /// The class under the centre of every cell, as if it filled the whole cell. It answers
    /// another question than the areas, so the two are never compared.
    pub fn centres(&self, grid: Grid) -> Vec<Areas> {
        let frame = self.frame;
        let pixel = |metres: i64, count: u32| {
            let index = metres.div_euclid(i64::from(SEEN_PIXEL_M));
            u32::try_from(index).ok().filter(|index| *index < count)
        };
        let class = |cell: Cell| {
            let east = i64::from(grid.west() + cell.col() * PIXEL_M + PIXEL_M / 2);
            let north = i64::from(grid.north()) - i64::from(cell.row() * PIXEL_M + PIXEL_M / 2);
            let col = pixel(east - i64::from(frame.west), frame.cols)?;
            let row = pixel(i64::from(frame.north) - north, frame.rows)?;
            let index = row as usize * frame.cols as usize + col as usize;
            self.codes.get(index).copied()
        };
        Grid::cells()
            .map(|cell| {
                let mut areas = Areas::default();
                let of_class =
                    class(cell).and_then(|code| areas.classes.get_mut(usize::from(code)));
                match of_class {
                    Some(area) => *area = CELL_M2,
                    None => areas.uncovered = CELL_M2,
                }
                areas
            })
            .collect()
    }

    /// Areas of the classes in every cell of the grid.
    pub fn areas(&self, grid: Grid) -> Vec<Areas> {
        let frame = self.frame;
        Grid::cells()
            .map(|cell| {
                let from_west = i64::from(grid.west() + cell.col() * PIXEL_M);
                let from_north = i64::from(grid.north()) - i64::from(cell.row() * PIXEL_M);
                let cols = overlaps(from_west - i64::from(frame.west), frame.cols);
                let mut areas = Areas::default();
                let mut covered = 0;
                for (row, height) in overlaps(i64::from(frame.north) - from_north, frame.rows) {
                    for (col, width) in cols.clone() {
                        let index = row as usize * frame.cols as usize + col as usize;
                        let class = self.codes.get(index).map(|code| usize::from(*code));
                        if let Some(area) = class.and_then(|class| areas.classes.get_mut(class)) {
                            *area += height * width;
                            covered += height * width;
                        }
                    }
                }
                areas.uncovered = CELL_M2 - covered;
                areas
            })
            .collect()
    }
}

/// Square metres of a cell or of many cells. All of them together are the whole area.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Areas {
    pub classes: [u32; CLASSES],
    /// Outside of the picture.
    pub uncovered: u32,
}

/// What most of a cell is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GroundState {
    SnowOrIce,
    /// Land that is seen without snow and ice.
    Bare,
    Water,
    /// At least a half is hidden or was not in the picture.
    Unknown,
}

impl Areas {
    pub fn total(&self) -> u32 {
        self.classes.iter().sum::<u32>() + self.uncovered
    }

    pub fn snow_or_ice(&self) -> u32 {
        self.classes[SNOW_OR_ICE]
    }

    pub fn water(&self) -> u32 {
        self.classes[WATER]
    }

    /// Land that is seen, with snow or without it.
    pub fn land(&self) -> u32 {
        self.classes[VEGETATION] + self.classes[BARE] + self.snow_or_ice()
    }

    /// Share of the area where land is seen. The snow fraction says nothing about the rest.
    pub fn coverage(&self) -> f64 {
        share(self.land(), self.total()).unwrap_or(0.0)
    }

    /// Share of snow and ice in the land that is seen, absent when there is none.
    pub fn snow_ice_fraction(&self) -> Option<f64> {
        share(self.snow_or_ice(), self.land())
    }

    pub fn state(&self) -> GroundState {
        let (total, snow, water) = (self.total(), self.snow_or_ice(), self.water());
        let bare = self.land() - snow;
        let hidden = total - self.land() - water;
        if hidden >= total - hidden {
            GroundState::Unknown
        } else if snow >= bare.max(water) {
            GroundState::SnowOrIce
        } else if bare >= water {
            GroundState::Bare
        } else {
            GroundState::Water
        }
    }
}

fn share(part: u32, whole: u32) -> Option<f64> {
    (whole > 0).then(|| f64::from(part) / f64::from(whole))
}

impl<'a> Sum<&'a Areas> for Areas {
    fn sum<I: Iterator<Item = &'a Areas>>(all: I) -> Self {
        all.fold(Self::default(), |mut sum, one| {
            for (sum, area) in sum.classes.iter_mut().zip(one.classes) {
                *sum += area;
            }
            sum.uncovered += one.uncovered;
            sum
        })
    }
}

/// Areas with the time when they were seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen<T> {
    pub at: UtcInstant,
    pub areas: T,
}

impl<T> Seen<T> {
    pub fn age_h(&self, now: UtcInstant) -> f64 {
        now.nanos_since(self.at) as f64 / 3.6e12
    }
}

/// The last picture and, apart from it, the last one that shows land in each cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ground {
    current: Option<Seen<Vec<Areas>>>,
    usable: Vec<Option<Seen<Areas>>>,
}

impl Default for Ground {
    fn default() -> Self {
        Self {
            current: None,
            usable: vec![None; CELLS],
        }
    }
}

impl Ground {
    /// Takes the areas of a picture in all cells. The order of the pictures does not matter.
    pub fn add(&mut self, at: UtcInstant, cells: Vec<Areas>) {
        for (usable, areas) in self.usable.iter_mut().zip(&cells) {
            // Clouds change neither the old areas nor their time. Two pictures of one moment
            // are neighbours, the one that shows more counts.
            let is_better = |seen: &Seen<Areas>| (seen.at, seen.areas.land()) < (at, areas.land());
            if areas.land() > 0 && usable.as_ref().is_none_or(is_better) {
                *usable = Some(Seen { at, areas: *areas });
            }
        }
        if self.current.as_ref().is_none_or(|seen| seen.at < at) {
            self.current = Some(Seen { at, areas: cells });
        }
    }

    pub fn current(&self) -> Option<&Seen<Vec<Areas>>> {
        self.current.as_ref()
    }

    /// Every cell has its own time.
    pub fn usable(&self) -> &[Option<Seen<Areas>>] {
        &self.usable
    }
}
