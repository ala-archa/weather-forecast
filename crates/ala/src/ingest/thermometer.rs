//! Temperature of single sources out of the catalog, those without a voice too.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::models::{
    AT_2_M, GROUND, Meshes, Needed, QUARTER, Reader, by_run, is_deterministic, origin, schedule,
};
use super::profile::{AIFS_COLUMN, ColumnFields};
use super::{Leads, MODELS, ModelFields, Quantity, ReadModelsError, RunOrigin, Wanted};
use crate::core::{Footprint, Grid, Series, SourceColumn, SourceNode, SourceRun};
use crate::domain::{Geometry, Level, Pressure, PressureUnit, SurfaceNode, UtcHour, UtcSecond};
use crate::geo::{Fit, Layout, LonLat, Mesh};
use crate::store::{Catalog, SnapshotStore};

/// Longest step between the leads, a support before the cutoff may be as far.
const LONGEST_STEP_H: u32 = 6;
const AIFS_LEADS: Leads = Leads {
    hourly_to_h: 0,
    step_h: LONGEST_STEP_H,
    last_h: 96,
};

/// Fields of a source that its temperature needs.
#[derive(Debug, Clone, Copy)]
pub struct Thermometer {
    pub source: &'static str,
    pub(super) layout: Layout,
    pub(super) leads: Leads,
    pub(super) temperature: &'static str,
    /// Absent when the source gives no levels.
    pub(super) column: Option<(&'static ColumnFields, Leads)>,
}

/// AIFS Single. It is not among [`super::MODELS`]: the forecast must not depend on it.
pub static AIFS: Thermometer = Thermometer {
    source: AIFS_COLUMN.source,
    layout: QUARTER,
    leads: AIFS_LEADS,
    temperature: "2t",
    column: Some((&AIFS_COLUMN, AIFS_LEADS)),
};

/// Every source that is compared: those of the forecast and the learned model.
pub fn thermometers() -> impl Iterator<Item = Thermometer> {
    let voices = MODELS.iter().map(ModelFields::thermometer);
    voices.chain([AIFS])
}

impl Thermometer {
    pub fn has_levels(&self) -> bool {
        self.column.is_some()
    }

    pub fn fields(&self) -> Vec<Wanted> {
        let mut all = vec![Wanted {
            variable: self.temperature,
            level: AT_2_M,
            quantity: Quantity::Temperature,
            leads: self.leads,
        }];
        let Some((column, leads)) = self.column else {
            return all;
        };
        all.push(Wanted {
            variable: column.surface_pressure,
            level: GROUND,
            quantity: Quantity::Pressure,
            leads: self.leads,
        });
        for &hpa in column.levels_hpa {
            for (variable, quantity) in [
                (column.height, Quantity::Height),
                (column.temperature, Quantity::Temperature),
            ] {
                all.push(Wanted {
                    variable,
                    level: Level::PressureHpa(hpa),
                    quantity,
                    leads,
                });
            }
        }
        all
    }
}

#[derive(Debug, Default)]
pub struct SourceRuns {
    /// The latest first.
    pub runs: Vec<SourceRun>,
    /// In the same order.
    pub origins: Vec<RunOrigin>,
    /// Runs that must not be used at all, with the reasons.
    pub refused: Vec<String>,
}

/// Reads the runs of one source that were known at a closed cutoff and are not too old
/// for it. Only what stands around the place is kept.
pub fn read_source(
    catalog: &Catalog,
    store: &SnapshotStore,
    source: &Thermometer,
    max_age_h: u32,
    cutoff: UtcHour,
    place: LonLat,
) -> Result<SourceRuns, ReadModelsError> {
    let mut read = SourceRuns::default();
    let Ok(id) = source.source.parse() else {
        return Ok(read);
    };
    let oldest = cutoff.checked_add(-i64::from(max_age_h))?.start();
    let from = cutoff.checked_add(-i64::from(LONGEST_STEP_H))?.start();
    let needed = Needed {
        moments: source.fields(),
        water: None,
        maximum: None,
    };
    let mut meshes = Meshes::default();
    let known = catalog.known_at(cutoff, &id, (oldest, cutoff.start()))?;
    for fields in by_run(known, is_deterministic) {
        let Some(first) = fields.first() else {
            continue;
        };
        let (start, geometry) = (first.record.key.run, first.record.geometry);
        let mesh = match meshes.position(catalog, source.layout, geometry)? {
            Ok(mesh) => mesh,
            Err(reason) => {
                read.refused.push(format!("{id} of {start}: {reason}"));
                continue;
            }
        };
        let (mesh, geometry) = (&meshes.meshes[mesh], &meshes.geometries[mesh]);
        let mut origin = origin(&fields, geometry)?;
        let mut reader = Reader::default();
        for one in &fields {
            reader.read(&needed, one, from, store);
        }
        origin.unreadable = reader.unreadable;
        let footprints = Grid::ALL.map(|grid| footprint(grid, (geometry, mesh), place));
        let around = footprints.iter().flatten().flat_map(|one| &one.nodes);
        let around: BTreeSet<_> = around.map(|(position, _)| *position).collect();
        let near_ground = schedule(start, source.leads)?;
        let column = match source.column {
            Some((column, leads)) => Some((column, schedule(start, leads)?)),
            None => None,
        };
        let node = |position: usize| {
            let series = |schedule: &Arc<[UtcSecond]>, variable, level| {
                Series::new(schedule, |time| {
                    reader.moment((variable, level, time), position)
                })
            };
            let above = |(column, leads): &(&ColumnFields, Arc<[UtcSecond]>)| SourceColumn {
                pressure: series(&near_ground, column.surface_pressure, GROUND),
                levels: column
                    .levels_hpa
                    .iter()
                    .filter_map(|&hpa| {
                        let of = |variable| series(leads, variable, Level::PressureHpa(hpa));
                        let pressure = Pressure::new(hpa.into(), PressureUnit::HPa).ok()?;
                        Some((pressure, [column.height, column.temperature].map(of)))
                    })
                    .collect(),
            };
            let place = geometry.nodes().get(position);
            let node = SourceNode {
                ground: place.and_then(|node| node.surface_m),
                temperature: series(&near_ground, source.temperature, AT_2_M),
                column: column.as_ref().map(above),
            };
            (position, node)
        };
        read.runs.push(SourceRun {
            start,
            nodes: around.into_iter().map(node).collect(),
            footprints,
        });
        read.origins.push(origin);
    }
    Ok(read)
}

fn footprint(grid: Grid, (geometry, mesh): (&Geometry, &Mesh), place: LonLat) -> Option<Footprint> {
    match grid {
        Grid::Nearest => {
            let nearest = geometry.nearest(place.lat, place.lon)?.index;
            let is_it = |node: &SurfaceNode| node.index == nearest;
            Some(Footprint {
                nodes: vec![(geometry.nodes().iter().position(is_it)?, 1.0)],
                fit: Fit::Nearest,
            })
        }
        Grid::Native => {
            let stencil = mesh.stencil(place)?;
            Some(Footprint {
                nodes: stencil.nodes().collect(),
                fit: stencil.fit,
            })
        }
    }
}
