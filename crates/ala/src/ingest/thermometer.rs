//! Temperature of single sources out of the catalog: to compare them, and for a family that
//! takes only its temperature from another model.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::models::{
    AT_2_M, GROUND, Meshes, Needed, QUARTER, Reader, by_run, is_deterministic, origin, schedule,
};
use super::profile::{AIFS_COLUMN, ColumnFields};
use super::{Arrivals, Leads, MODELS, ModelFields, Quantity, ReadModelsError, RunOrigin, Wanted};
use crate::core::{
    Footprint, Grid, LevelSeries, ModelRun, Node, Series, SourceColumn, SourceNode, SourceRun,
};
use crate::domain::{
    Family, Geometry, Level, Pressure, PressureUnit, SurfaceNode, UtcHour, UtcSecond,
};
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

/// AIFS Single. It is not among [`super::MODELS`]: the forecast may take its temperature in
/// place of that of IFS, and never anything else.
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

    fn needed(&self) -> Needed {
        Needed {
            moments: self.fields(),
            water: None,
            maximum: None,
        }
    }

    /// Runs that speak for the temperature of a family, the latest first. They have the
    /// temperature with what carries it to another height and nothing else. Only the nodes
    /// around the places are kept.
    pub(super) fn voices(
        &self,
        (catalog, store): (&Catalog, &SnapshotStore),
        (oldest, cutoff, arrivals): (UtcSecond, UtcHour, Arrivals<'_>),
        family: Family,
        places: &[LonLat],
        (meshes, refused): (&mut Meshes, &mut Vec<String>),
    ) -> Result<Vec<(ModelRun, RunOrigin)>, ReadModelsError> {
        let mut voices = Vec::new();
        let Ok(id) = self.source.parse() else {
            return Ok(voices);
        };
        let from = cutoff.checked_add(-i64::from(LONGEST_STEP_H))?.start();
        let needed = self.needed();
        let known = arrivals.fields(catalog, cutoff, &id, oldest)?;
        for fields in by_run(known, is_deterministic) {
            let Some(first) = fields.first() else {
                continue;
            };
            let (start, geometry) = (first.record.key.run, first.record.geometry);
            let mesh = match meshes.position(catalog, self.layout, geometry)? {
                Ok(mesh) => mesh,
                Err(reason) => {
                    refused.push(format!("{id} of {start}: {reason}"));
                    continue;
                }
            };
            let geometry = &meshes.geometries[mesh];
            let mut origin = origin(&fields, geometry)?;
            let mut reader = Reader::default();
            for one in &fields {
                reader.read(&needed, one, from, store);
            }
            origin.unreadable = reader.unreadable;
            let stencils = places
                .iter()
                .filter_map(|&place| meshes.meshes[mesh].stencil(place));
            let around: BTreeSet<usize> = stencils
                .flat_map(|one| one.nodes().map(|(node, _)| node).collect::<Vec<_>>())
                .collect();
            let near_ground = schedule(start, self.leads)?;
            let column = match self.column {
                Some((column, leads)) => Some((column, schedule(start, leads)?)),
                None => None,
            };
            let node = |(position, place): (usize, &SurfaceNode)| {
                let is_near = around.contains(&position);
                is_near.then(|| {
                    // Only its own ground, that of another model would move the temperature.
                    self.node(
                        &reader,
                        (position, place.surface_m),
                        &near_ground,
                        column.as_ref(),
                    )
                })
            };
            let run = ModelRun {
                family,
                start,
                is_thermometer: true,
                has_levels: self.has_levels(),
                has_own_pressure: false,
                mesh,
                nodes: geometry.nodes().iter().enumerate().map(node).collect(),
                water_periods: Vec::new(),
            };
            voices.push((run, origin));
        }
        Ok(voices)
    }

    fn node(
        &self,
        reader: &Reader,
        (position, height): (usize, Option<f64>),
        near_ground: &Arc<[UtcSecond]>,
        column: Option<&(&ColumnFields, Arc<[UtcSecond]>)>,
    ) -> Node {
        let series = |schedule: &Arc<[UtcSecond]>, variable, level| {
            Series::new(schedule, |time| {
                reader.moment((variable, level, time), position)
            })
        };
        let absent = || Series::new(near_ground, |_| None);
        let level = |(column, leads): &(&ColumnFields, Arc<[UtcSecond]>), hpa: u16| {
            let of = |variable| series(leads, variable, Level::PressureHpa(hpa));
            Some(LevelSeries {
                pressure: Pressure::new(hpa.into(), PressureUnit::HPa).ok()?,
                height: of(column.height),
                temperature: of(column.temperature),
                vapour: absent(),
                wind: [absent(), absent()],
            })
        };
        let levels = column.iter().flat_map(|one| {
            let levels = one.0.levels_hpa.iter();
            levels.filter_map(|&hpa| level(one, hpa))
        });
        Node {
            height,
            pressure: column.map_or_else(absent, |(column, _)| {
                series(near_ground, column.surface_pressure, GROUND)
            }),
            temperature: series(near_ground, self.temperature, AT_2_M),
            vapour: absent(),
            wind: [absent(), absent()],
            cloud: absent(),
            levels: levels.collect(),
            water: Vec::new(),
            maxima: Vec::new(),
            gust: absent(),
        }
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
    let needed = source.needed();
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
