//! Members of the ensembles out of the catalog as scenarios of the forecast.

use std::collections::BTreeSet;
use std::sync::Arc;

use super::IFS_COLUMN;
use super::models::{
    AT_2_M, AT_10_M, Arrivals, GROUND, LONG_STEP_H, Leads, Meshes, Needed, QUARTER, Quantity,
    ReadModelsError, Reader, RunOrigin, Wanted, by_run, origin, schedule,
};
use crate::core::{EnsembleRun, Member, Series, Total};
use crate::domain::{
    Access, Ensemble, FieldKey, Interval, SourceId, SpeedUnit, TimeError, UtcHour, UtcSecond,
    WindSpeed,
};
use crate::geo::LonLat;
use crate::store::{Available, Catalog, SnapshotStore};

const LEADS: Leads = Leads {
    hourly_to_h: 0,
    step_h: LONG_STEP_H,
    last_h: 96,
};

/// Names that a source gives to the fields of the scenarios.
#[derive(Debug)]
pub struct EnsembleFields {
    pub ensemble: Ensemble,
    /// It has the control of the runs without their own one.
    control: Option<&'static str>,
    temperature: &'static str,
    wind: [&'static str; 2],
    water: &'static str,
    /// Of a period. The gusts of GEFS belong to a moment and tell nothing about an hour.
    gust: Option<&'static str>,
    /// How many times the error of packing is in the sums. Those of GEFS decrease by up to
    /// 0.09 mm although packing explains only 0.055, as if they had been rounded to the
    /// same step before that, see the report of the step 47.
    water_errors: f64,
}

pub static ENSEMBLE_FIELDS: [EnsembleFields; 2] = [
    EnsembleFields {
        ensemble: Ensemble::Gefs025,
        control: None,
        temperature: "TMP",
        wind: ["UGRD", "VGRD"],
        water: "APCP",
        gust: None,
        water_errors: 2.0,
    },
    EnsembleFields {
        ensemble: Ensemble::IfsEns025,
        control: Some(IFS_COLUMN.source),
        temperature: "2t",
        wind: ["10u", "10v"],
        water: "tp",
        gust: Some("10fg"),
        water_errors: 1.0,
    },
];

impl EnsembleFields {
    pub(super) fn needed(&self) -> Needed {
        let wanted = |variable, level, quantity| Wanted {
            variable,
            level,
            quantity,
            leads: LEADS,
        };
        Needed {
            moments: vec![
                wanted(self.temperature, AT_2_M, Quantity::Temperature),
                wanted(self.wind[0], AT_10_M, Quantity::Speed),
                wanted(self.wind[1], AT_10_M, Quantity::Speed),
            ],
            water: Some(wanted(self.water, GROUND, Quantity::Water)),
            maximum: self.gust.map(|name| wanted(name, AT_10_M, Quantity::Speed)),
        }
    }

    /// All fields of a member.
    pub fn fields(&self) -> Vec<Wanted> {
        let Needed {
            mut moments,
            water,
            maximum,
        } = self.needed();
        moments.extend(water);
        moments.extend(maximum);
        moments
    }

    /// Reads the latest run, and the earlier ones only while something is missing.
    pub(super) fn read(
        &self,
        (catalog, store): (&Catalog, &SnapshotStore),
        (oldest, cutoff, arrivals): (UtcSecond, UtcHour, Arrivals<'_>),
        (hours, from): (Interval, UtcSecond),
        places: &[LonLat],
        (meshes, refused): (&mut Meshes, &mut Vec<String>),
    ) -> Result<Vec<(EnsembleRun, RunOrigin)>, ReadModelsError> {
        let Ok(source) = self.ensemble.source().parse::<SourceId>() else {
            return Ok(Vec::new());
        };
        let known = arrivals.fields(catalog, cutoff, &source, oldest)?;
        let controls = match self.control.map(str::parse) {
            Some(Ok(source)) => arrivals.fields(catalog, cutoff, &source, oldest)?,
            _ => Vec::new(),
        };
        let own_control: BTreeSet<_> = known
            .iter()
            .map(|one| &one.record.key)
            .filter(|key| key.member == Some(0))
            .map(|key| key.run)
            .collect();
        let mut found = Vec::new();
        for mut fields in by_run(known, |key| key.access != Access::PreviousRunsApi) {
            let Some(first) = fields.first() else {
                continue;
            };
            let (run, series) = (first.record.key.run, first.record.series());
            let has_wind = self.has_wind(&fields);
            let mesh = match meshes.position(catalog, QUARTER, series.geometry)? {
                Ok(mesh) => mesh,
                Err(reason) => {
                    refused.push(format!("{source} of {run}: {reason}"));
                    continue;
                }
            };
            if !own_control.contains(&run) {
                let wanted = self.fields();
                let is_same = |one: &&Available| {
                    let control = one.record.series();
                    let key = &one.record.key;
                    key.run == run
                        && key.member.is_none()
                        && (control.access, &control.grid) == (series.access, &series.grid)
                        && control.geometry == series.geometry
                        && wanted
                            .iter()
                            .any(|own| own.variable == key.variable && own.level == key.level)
                };
                fields.extend(controls.iter().filter(is_same).cloned());
            }
            let mut origin = origin(&fields, &meshes.geometries[mesh])?;
            let count = meshes.meshes[mesh].nodes().len();
            let needed: BTreeSet<usize> = places
                .iter()
                .filter_map(|&place| meshes.meshes[mesh].stencil(place))
                .flat_map(|one| one.nodes().map(|(node, _)| node).collect::<Vec<_>>())
                .collect();
            let read = self.run(&fields, &mut origin, (mesh, count), &needed, (from, store))?;
            let run = EnsembleRun { has_wind, ..read };
            let is_whole = run.is_whole(hours);
            found.push((run, origin));
            if is_whole {
                break;
            }
        }
        Ok(found)
    }

    fn run(
        &self,
        fields: &[Available],
        origin: &mut RunOrigin,
        (mesh, count): (usize, usize),
        nodes: &BTreeSet<usize>,
        (from, store): (UtcSecond, &SnapshotStore),
    ) -> Result<EnsembleRun, TimeError> {
        let needed = self.needed();
        let mut members: Vec<Reader> = Vec::new();
        members.resize_with(self.ensemble.members(), Reader::default);
        for one in fields {
            let reader = self
                .member(&one.record.key)
                .and_then(|number| members.get_mut(number));
            match reader {
                Some(reader) => reader.read(&needed, one, from, store),
                None => origin.unreadable += 1,
            }
        }
        origin.unreadable += members.iter().map(|one| one.unreadable).sum::<usize>();
        let times = schedule(origin.start, LEADS)?;
        let periods = times.windows(2).map(|pair| Interval::new(pair[0], pair[1]));
        let node = |number| {
            let of_all = || {
                let all = members.iter();
                all.map(|member| self.values(member, number, &times))
                    .collect()
            };
            nodes.contains(&number).then(of_all)
        };
        Ok(EnsembleRun {
            ensemble: self.ensemble,
            start: origin.start,
            mesh,
            nodes: (0..count).map(node).collect(),
            water_periods: periods.collect::<Result<_, _>>()?,
            has_maxima: self.gust.is_some(),
            has_wind: true,
        })
    }

    /// Whether a run was loaded with wind, by the fields of its own members: the control
    /// from the deterministic run always has it. Both settings load temperature together
    /// with everything else, so without temperature the run has only begun.
    fn has_wind(&self, own: &[Available]) -> bool {
        let has = |name: &str| own.iter().any(|one| one.record.key.variable == name);
        self.wind.iter().any(|name| has(name)) || !has(self.temperature)
    }

    /// Number of the member that a field belongs to. The control from another source has
    /// no number there.
    fn member(&self, key: &FieldKey) -> Option<usize> {
        match key.member {
            Some(number) => Some(number.into()),
            None => self
                .control
                .is_some_and(|control| key.source.to_string() == control)
                .then_some(0),
        }
    }

    fn values(&self, member: &Reader, node: usize, times: &Arc<[UtcSecond]>) -> Member {
        let series = |variable, level| {
            Series::new(times, |time| member.moment((variable, level, time), node))
        };
        let maxima = member.maxima.iter().filter_map(|(period, values)| {
            let speed = WindSpeed::new(values.at(node)?, SpeedUnit::MetersPerSecond);
            Some((*period, speed.ok()?))
        });
        Member {
            temperature: series(self.temperature, AT_2_M),
            wind: self.wind.map(|name| series(name, AT_10_M)),
            water: member
                .totals(node)
                .map(|total| Total {
                    error: total.error * self.water_errors,
                    ..total
                })
                .collect(),
            maxima: maxima.collect(),
        }
    }
}
