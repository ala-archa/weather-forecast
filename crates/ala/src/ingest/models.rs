//! Fields of the deterministic models out of the catalog as inputs of the forecast.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use thiserror::Error;

use super::ensembles::ENSEMBLE_FIELDS;
use super::profile::{ColumnFields, GFS_COLUMN, IFS_COLUMN};
use super::thermometer::{AIFS, Thermometer};
use super::{DecodeError, Excerpt};
use crate::core::{
    Ensembles, Humidity, Inputs, LevelSeries, ModelRun, Node, Series, Spot, Thresholds, Total,
};
use crate::domain::{
    Access, Ensemble, Family, FieldKey, FieldSeries, Geometry, Interval, Level, Pressure,
    PressureUnit, Sha256Digest, SourceId, SourceUnit, SpeedUnit, Statistic, TimeError, Timing,
    UtcHour, UtcInstant, UtcSecond, WindFrom, WindSpeed, WindVector,
};
use crate::geo::{Layout, LonLat, Mesh};
use crate::store::{Available, Catalog, CatalogError, SnapshotStore, StoreError};

const HOUR_S: i64 = 3600;
/// Between the later leads of the sources, their periods are not longer.
pub(super) const LONG_STEP_H: u32 = 3;
pub(super) const QUARTER: Layout = Layout::Regular { step_deg: 0.25 };

pub(super) const GROUND: Level = Level::Surface;
pub(super) const AT_2_M: Level = Level::AboveGroundM(2);
pub(super) const AT_10_M: Level = Level::AboveGroundM(10);

/// Leads that a source has: every hour up to the first one, then with a longer step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leads {
    pub hourly_to_h: u32,
    pub step_h: u32,
    pub last_h: u32,
}

impl Leads {
    pub fn all(self) -> impl Iterator<Item = u32> {
        (0..=self.last_h)
            .filter(move |lead| *lead <= self.hourly_to_h || lead.is_multiple_of(self.step_h))
    }
}

/// What a number means, whatever its unit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quantity {
    Temperature,
    /// Vapour in air.
    SpecificHumidity,
    Pressure,
    Height,
    Speed,
    Direction,
    Percent,
    Water,
}

impl Quantity {
    /// Number in the units of the forecast, `None` for a foreign unit.
    pub fn convert(self, value: f64, unit: SourceUnit) -> Option<f64> {
        use SourceUnit as Unit;
        Some(match (self, unit) {
            (Self::Temperature, Unit::Kelvin) => value - 273.15,
            (Self::Pressure, Unit::Pascal) => value / 100.0,
            (Self::Percent, Unit::Fraction) => value * 100.0,
            (Self::Water, Unit::MetreOfWater) => value * 1000.0,
            (Self::Temperature, Unit::Celsius)
            | (Self::SpecificHumidity, Unit::KilogramPerKilogram)
            | (Self::Pressure, Unit::Hectopascal)
            | (Self::Height, Unit::Metre)
            | (Self::Speed, Unit::MetrePerSecond)
            | (Self::Direction, Unit::Degree)
            | (Self::Percent, Unit::Percent)
            | (Self::Water, Unit::KilogramPerSquareMetre | Unit::Millimetre) => value,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy)]
enum Moisture {
    DewPoint(&'static str),
    Relative(&'static str),
}

#[derive(Debug, Clone, Copy)]
enum Wind {
    /// Towards the east and towards the north.
    Components([&'static str; 2]),
    /// Speed and the direction that it comes from.
    Polar([&'static str; 2]),
}

/// Levels of pressure, all of them every three hours.
#[derive(Debug)]
struct Levels {
    column: &'static ColumnFields,
    humidity: &'static str,
}

/// Names that a source gives to the fields of the forecast.
#[derive(Debug)]
pub struct ModelFields {
    pub source: &'static str,
    layout: Layout,
    leads: Leads,
    temperature: &'static str,
    moisture: Moisture,
    pressure: &'static str,
    has_own_pressure: bool,
    wind: Wind,
    cloud: (&'static str, Level),
    water: &'static str,
    gust: (&'static str, Level),
    levels: Option<Levels>,
}

/// Of the sources of one family the finer one goes first.
pub static MODELS: [ModelFields; 4] = [
    ModelFields {
        source: GFS_COLUMN.source,
        layout: QUARTER,
        leads: Leads {
            hourly_to_h: 96,
            step_h: LONG_STEP_H,
            last_h: 96,
        },
        temperature: "TMP",
        moisture: Moisture::DewPoint("DPT"),
        pressure: "PRES",
        has_own_pressure: true,
        wind: Wind::Components(["UGRD", "VGRD"]),
        cloud: ("TCDC", Level::Atmosphere),
        water: "APCP",
        gust: ("GUST", GROUND),
        levels: Some(Levels {
            column: &GFS_COLUMN,
            humidity: "SPFH",
        }),
    },
    ModelFields {
        source: "icon13",
        layout: Layout::Scattered { step_m: 13_000.0 },
        leads: Leads {
            hourly_to_h: 78,
            step_h: LONG_STEP_H,
            last_h: 96,
        },
        temperature: "T_2M",
        moisture: Moisture::Relative("RELHUM_2M"),
        pressure: "PS",
        has_own_pressure: true,
        wind: Wind::Components(["U_10M", "V_10M"]),
        cloud: ("CLCT", GROUND),
        water: "TOT_PREC",
        gust: ("VMAX_10M", AT_10_M),
        levels: None,
    },
    ModelFields {
        source: "ifs_o1280",
        layout: Layout::Scattered { step_m: 9_000.0 },
        leads: Leads {
            hourly_to_h: 90,
            step_h: LONG_STEP_H,
            last_h: 90,
        },
        temperature: "temperature_2m",
        moisture: Moisture::Relative("relative_humidity_2m"),
        pressure: "surface_pressure",
        // Open-Meteo computes it from the sea level with the temperature at 2 m.
        has_own_pressure: false,
        wind: Wind::Polar(["wind_speed_10m", "wind_direction_10m"]),
        cloud: ("cloud_cover", Level::Atmosphere),
        water: "precipitation",
        gust: ("wind_gusts_10m", AT_10_M),
        levels: None,
    },
    ModelFields {
        source: IFS_COLUMN.source,
        layout: QUARTER,
        leads: Leads {
            hourly_to_h: 0,
            step_h: LONG_STEP_H,
            last_h: 96,
        },
        temperature: "2t",
        moisture: Moisture::DewPoint("2d"),
        pressure: "sp",
        has_own_pressure: true,
        wind: Wind::Components(["10u", "10v"]),
        cloud: ("tcc", Level::Atmosphere),
        water: "tp",
        gust: ("10fg", AT_10_M),
        levels: Some(Levels {
            column: &IFS_COLUMN,
            humidity: "q",
        }),
    },
];

const LEVEL_LEADS: Leads = Leads {
    hourly_to_h: 0,
    step_h: LONG_STEP_H,
    last_h: 96,
};

/// Field that the forecast needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Wanted {
    pub variable: &'static str,
    pub level: Level,
    pub quantity: Quantity,
    pub leads: Leads,
}

impl ModelFields {
    /// What is needed for the temperature of this source alone.
    pub fn thermometer(&self) -> Thermometer {
        Thermometer {
            source: self.source,
            layout: self.layout,
            leads: self.leads,
            temperature: self.temperature,
            column: self.levels.as_ref().map(|one| (one.column, LEVEL_LEADS)),
        }
    }

    /// Momentary fields.
    pub fn moments(&self) -> Vec<Wanted> {
        let wanted = |variable, level, quantity| Wanted {
            variable,
            level,
            quantity,
            leads: self.leads,
        };
        let moisture = match self.moisture {
            Moisture::DewPoint(name) => wanted(name, AT_2_M, Quantity::Temperature),
            Moisture::Relative(name) => wanted(name, AT_2_M, Quantity::Percent),
        };
        let (names, second) = match self.wind {
            Wind::Components(names) => (names, Quantity::Speed),
            Wind::Polar(names) => (names, Quantity::Direction),
        };
        let mut all = vec![
            wanted(self.temperature, AT_2_M, Quantity::Temperature),
            moisture,
            wanted(self.pressure, GROUND, Quantity::Pressure),
            wanted(names[0], AT_10_M, Quantity::Speed),
            wanted(names[1], AT_10_M, second),
            wanted(self.cloud.0, self.cloud.1, Quantity::Percent),
        ];
        let Some(levels) = &self.levels else {
            return all;
        };
        for &hpa in levels.column.levels_hpa {
            for (variable, quantity) in [
                (levels.column.height, Quantity::Height),
                (levels.column.temperature, Quantity::Temperature),
                (levels.humidity, Quantity::SpecificHumidity),
                (levels.column.wind[0], Quantity::Speed),
                (levels.column.wind[1], Quantity::Speed),
            ] {
                all.push(Wanted {
                    variable,
                    level: Level::PressureHpa(hpa),
                    quantity,
                    leads: LEVEL_LEADS,
                });
            }
        }
        all
    }

    /// Sums of water, the periods between its leads can be found from them.
    pub fn water(&self) -> Wanted {
        Wanted {
            variable: self.water,
            level: GROUND,
            quantity: Quantity::Water,
            leads: self.leads,
        }
    }

    fn needed(&self) -> Needed {
        let mut moments = self.moments();
        moments.push(self.gust());
        Needed {
            moments,
            water: Some(self.water()),
            maximum: Some(self.gust()),
        }
    }

    /// The strongest gust of a period or that of a moment, the source has only one of them.
    pub fn gust(&self) -> Wanted {
        Wanted {
            variable: self.gust.0,
            level: self.gust.1,
            quantity: Quantity::Speed,
            leads: self.leads,
        }
    }
}

#[derive(Debug, Error)]
pub enum ReadModelsError {
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    Time(#[from] TimeError),
    #[error("a run has no fields")]
    NoFields,
}

/// Where the values of one run have come from. The order is that of the inputs.
#[derive(Debug, Clone)]
pub struct RunOrigin {
    pub start: UtcSecond,
    pub series: FieldSeries,
    pub geometry: Arc<Geometry>,
    /// Digest of all revisions of the run that were known at the cutoff, with those that
    /// are not used. The catalog gives the same ones again for the same cutoff.
    pub revisions: Sha256Digest,
    pub fields: usize,
    /// When the first of them became available. Corrections of some of them do not change it.
    pub appeared_at: UtcInstant,
    /// When the last of them became available.
    pub ready_at: UtcInstant,
    /// Fields that could not be read, they count as absent.
    pub unreadable: usize,
}

/// When the runs count as available.
#[derive(Debug, Clone, Copy)]
pub enum Arrivals<'a> {
    /// As they have really come.
    Kept,
    /// Each run is there as a whole so many seconds after its start, whenever it has really
    /// come. A source without a delay takes no part.
    Assumed {
        delays_s: &'a BTreeMap<SourceId, i64>,
        /// Closed cutoff whose revisions are taken.
        as_of: UtcHour,
    },
}

impl Arrivals<'_> {
    pub(super) fn fields(
        self,
        catalog: &Catalog,
        cutoff: UtcHour,
        source: &SourceId,
        oldest: UtcSecond,
    ) -> Result<Vec<Available>, CatalogError> {
        let (delays_s, as_of) = match self {
            Self::Kept => return catalog.known_at(cutoff, source, (oldest, cutoff.start())),
            Self::Assumed { delays_s, as_of } => (delays_s, as_of),
        };
        let Some(delay_s) = delays_s.get(source) else {
            return Ok(Vec::new());
        };
        let last = cutoff.start().checked_add(-delay_s)?;
        let mut fields = catalog.known_at(as_of, source, (oldest, last))?;
        for one in &mut fields {
            one.ready_at = one.record.key.run.checked_add(*delay_s)?.into();
        }
        Ok(fields)
    }
}

/// What takes part in the forecast.
#[derive(Debug, Clone, Copy)]
pub struct Choice<'a> {
    pub families: &'a [Family],
    pub ensembles: &'a [Ensemble],
    pub thresholds: Thresholds,
    /// The family of IFS takes its temperature from AIFS, where that one knows it, and
    /// nothing else.
    pub has_aifs_temperature: bool,
    /// At the cutoff.
    pub max_age_h: u32,
    pub arrivals: Arrivals<'a>,
}

#[derive(Debug)]
pub struct Models {
    pub inputs: Inputs,
    pub origins: Vec<RunOrigin>,
    pub ensembles: Ensembles,
    pub ensemble_origins: Vec<RunOrigin>,
    /// Runs that must not be used at all, with the reasons.
    pub refused: Vec<String>,
}

/// Reads all runs that were available at a cutoff and are not too old for it.
///
/// Values are read only at the nodes around the given places.
pub fn read_models(
    catalog: &Catalog,
    store: &SnapshotStore,
    choice: &Choice<'_>,
    (cutoff, hours): (UtcHour, u32),
    places: &[LonLat],
) -> Result<Models, ReadModelsError> {
    let oldest = cutoff.checked_add(-i64::from(choice.max_age_h))?.start();
    let mut found = Vec::new();
    let mut refused = Vec::new();
    let mut meshes = Meshes::default();
    for model in &MODELS {
        let Ok(source) = model.source.parse() else {
            continue;
        };
        let Some(family) = Family::of(&source).filter(|one| choice.families.contains(one)) else {
            continue;
        };
        let fields = choice.arrivals.fields(catalog, cutoff, &source, oldest)?;
        for fields in by_run(fields, is_deterministic) {
            let Some(first) = fields.first() else {
                continue;
            };
            let (start, series) = (first.record.key.run, first.record.series());
            let mesh = match meshes.position(catalog, model.layout, series.geometry)? {
                Ok(mesh) => mesh,
                Err(reason) => {
                    refused.push(format!("{source} of {start}: {reason}"));
                    continue;
                }
            };
            let origin = origin(&fields, &meshes.geometries[mesh])?;
            found.push(((model, family), mesh, origin, fields));
        }
    }

    let nodes = needed_nodes(
        &meshes.meshes,
        &found.iter().map(|one| one.1).collect::<Vec<_>>(),
        places,
        |run| found[run].0.0.levels.is_some(),
    );
    // Hours before the forecast may belong to the periods that go on in it.
    let from = cutoff
        .start()
        .checked_add(-i64::from(LONG_STEP_H) * HOUR_S)?;
    let mut runs = Vec::with_capacity(found.len());
    let mut origins = Vec::with_capacity(found.len());
    for (((model, family), mesh, mut origin, fields), needed) in found.into_iter().zip(nodes) {
        let mut reader = Reader::default();
        let needed_fields = model.needed();
        for one in &fields {
            reader.read(&needed_fields, one, from, store);
        }
        origin.unreadable = reader.unreadable;
        let count = meshes.meshes[mesh].nodes().len();
        runs.push(reader.run((model, family), &origin, (mesh, count), &needed)?);
        origins.push(origin);
    }
    // They come last and need no nodes of the others, so nothing changes for these.
    if choice.has_aifs_temperature && choice.families.contains(&Family::Ifs) {
        let found = AIFS.voices(
            (catalog, store),
            (oldest, cutoff, choice.arrivals),
            Family::Ifs,
            places,
            (&mut meshes, &mut refused),
        )?;
        for (run, origin) in found {
            runs.push(run);
            origins.push(origin);
        }
    }
    let end = cutoff.checked_add(hours.into())?.start();
    let whole = Interval::new(cutoff.start(), end)?;
    let mut ensembles = Vec::new();
    let mut ensemble_origins = Vec::new();
    for fields in &ENSEMBLE_FIELDS {
        if !choice.ensembles.contains(&fields.ensemble) {
            continue;
        }
        let found = fields.read(
            (catalog, store),
            (oldest, cutoff, choice.arrivals),
            (whole, from),
            places,
            (&mut meshes, &mut refused),
        )?;
        for (run, origin) in found {
            ensembles.push(run);
            ensemble_origins.push(origin);
        }
    }
    Ok(Models {
        inputs: Inputs::new(cutoff, hours, meshes.meshes, runs)?,
        origins,
        ensembles: Ensembles::new(ensembles, choice.thresholds),
        ensemble_origins,
        refused,
    })
}

/// Nodes of all sources, each set of them once.
#[derive(Default)]
pub(super) struct Meshes {
    pub meshes: Vec<Mesh>,
    pub geometries: Vec<Arc<Geometry>>,
}

impl Meshes {
    /// The inner error is the reason why values at these nodes must not be used.
    pub fn position(
        &mut self,
        catalog: &Catalog,
        layout: Layout,
        id: Sha256Digest,
    ) -> Result<Result<usize, String>, CatalogError> {
        if let Some(known) = self.geometries.iter().position(|one| one.id() == id) {
            return Ok(Ok(known));
        }
        let geometry = catalog.geometry(id)?;
        // Moved values do not belong to the ground of the model any more.
        if !geometry.allows_correction() {
            let reason = "the source has moved the values to another height";
            return Ok(Err(reason.to_owned()));
        }
        let nodes = geometry.nodes().iter().map(|node| LonLat {
            lon: node.lon,
            lat: node.lat,
        });
        Ok(match Mesh::new(layout, nodes.collect()) {
            Ok(mesh) => {
                self.meshes.push(mesh);
                self.geometries.push(Arc::new(geometry));
                Ok(self.meshes.len() - 1)
            }
            Err(error) => Err(error.to_string()),
        })
    }
}

pub(super) fn origin(
    fields: &[Available],
    geometry: &Arc<Geometry>,
) -> Result<RunOrigin, ReadModelsError> {
    let first = fields.first().ok_or(ReadModelsError::NoFields)?;
    let ready = fields.iter().map(|one| one.ready_at);
    Ok(RunOrigin {
        start: first.record.key.run,
        series: first.record.series(),
        geometry: Arc::clone(geometry),
        revisions: digest(fields),
        fields: fields.len(),
        appeared_at: ready.clone().fold(first.ready_at, Ord::min),
        ready_at: ready.fold(first.ready_at, Ord::max),
        unreadable: 0,
    })
}

/// Members belong to the scenarios, and values of a fixed age only to the evaluation.
pub(super) fn is_deterministic(key: &FieldKey) -> bool {
    key.member.is_none() && key.access != Access::PreviousRunsApi
}

/// Splits the fields of a source into its runs, the latest first. After a change of the
/// model surface one run may have two, then the one that came last goes first.
pub(super) fn by_run(
    fields: Vec<Available>,
    is_wanted: impl Fn(&FieldKey) -> bool,
) -> Vec<Vec<Available>> {
    let mut runs: Vec<(FieldSeries, Vec<Available>)> = Vec::new();
    for one in fields {
        let key = &one.record.key;
        if !is_wanted(key) {
            continue;
        }
        let series = one.record.series();
        let is_same = |fields: &Vec<Available>| {
            let first = fields.first();
            first.is_some_and(|first| first.record.key.run == key.run)
        };
        let same = runs
            .iter_mut()
            .find(|(other, fields)| *other == series && is_same(fields));
        match same {
            Some((_, fields)) => fields.push(one),
            None => runs.push((series, vec![one])),
        }
    }
    let mut runs: Vec<_> = runs.into_iter().map(|(_, fields)| fields).collect();
    runs.sort_by_key(|fields| {
        let last = fields.iter().map(|one| (one.record.key.run, one.ready_at));
        std::cmp::Reverse(last.max())
    });
    runs
}

/// Written out by hand: a renamed field of the code must not change it.
fn digest(fields: &[Available]) -> Sha256Digest {
    let mut text = String::new();
    for one in fields {
        let key = &one.record.key;
        let level = match key.level {
            Level::Surface => "surface".to_owned(),
            Level::AboveGroundM(height) => format!("{height}m"),
            Level::PressureHpa(pressure) => format!("{pressure}hPa"),
            Level::Atmosphere => "atmosphere".to_owned(),
        };
        let time = match key.timing {
            Timing::Instant(time) => time.to_string(),
            Timing::Over(period, statistic) => {
                let statistic = match statistic {
                    Statistic::Sum => "sum",
                    Statistic::Mean => "mean",
                    Statistic::Max => "max",
                    Statistic::Min => "min",
                };
                format!("{}/{}/{statistic}", period.start(), period.end())
            }
        };
        let state = if one.record.rejection.is_some() {
            "rejected"
        } else {
            "good"
        };
        let (revision, sha256) = (one.revision, one.record.sha256);
        if let Some(member) = key.member {
            text += &format!("{member} ");
        }
        text += &format!(
            "{} {level} {time} {revision} {sha256} {state}\n",
            key.variable
        );
    }
    Sha256Digest::of(text.as_bytes())
}

/// Nodes of every run around the places, and those of the runs with levels around these
/// nodes: their gradients may be borrowed.
fn needed_nodes(
    meshes: &[Mesh],
    runs: &[usize],
    places: &[LonLat],
    has_levels: impl Fn(usize) -> bool,
) -> Vec<BTreeSet<usize>> {
    let around = |mesh: usize, places: &[LonLat]| -> BTreeSet<usize> {
        let spots = places
            .iter()
            .map(|&place| Spot::new(&meshes[mesh..=mesh], place, 0.0));
        let stencils = spots.filter_map(|spot| spot.stencil(0));
        stencils
            .flat_map(|one| one.nodes().map(|(node, _)| node).collect::<Vec<_>>())
            .collect()
    };
    let own: Vec<_> = runs.iter().map(|&mesh| around(mesh, places)).collect();
    let borrowers: BTreeSet<_> = runs.iter().zip(&own).collect();
    let borrowers: Vec<LonLat> = borrowers
        .into_iter()
        .flat_map(|(&mesh, nodes)| nodes.iter().map(move |&node| meshes[mesh].nodes()[node]))
        .collect();
    let mut all = own.clone();
    for (run, nodes) in all.iter_mut().enumerate() {
        if has_levels(run) {
            nodes.extend(around(runs[run], &borrowers));
        }
    }
    all
}

/// Fields that are looked for, by the time that they belong to.
pub(super) struct Needed {
    pub moments: Vec<Wanted>,
    /// Sums.
    pub water: Option<Wanted>,
    pub maximum: Option<Wanted>,
}

type Moment = (&'static str, Level, UtcSecond);

/// Times of the values of a run.
pub(super) fn schedule(start: UtcSecond, leads: Leads) -> Result<Arc<[UtcSecond]>, TimeError> {
    let time = |lead| start.checked_add(i64::from(lead) * HOUR_S);
    leads.all().map(time).collect()
}

/// Good fields of one run, or of one member of it.
#[derive(Default)]
pub(super) struct Reader {
    moments: HashMap<Moment, Values>,
    water: Vec<(Interval, Values)>,
    pub maxima: Vec<(Interval, Values)>,
    pub unreadable: usize,
}

pub(super) struct Values {
    excerpt: Excerpt,
    quantity: Quantity,
    unit: SourceUnit,
}

impl Values {
    pub fn at(&self, node: usize) -> Option<f64> {
        let value = self.excerpt.values().get(node).copied().flatten()?;
        self.quantity.convert(value.into(), self.unit)
    }
}

#[derive(Debug, Error)]
enum FieldError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Decode(#[from] DecodeError),
    #[error("the unit is foreign")]
    Unit,
}

impl Reader {
    /// Takes the last revision of a field. A rejected one is absent, an earlier one is not
    /// looked for.
    pub fn read(
        &mut self,
        needed: &Needed,
        one: &Available,
        from: UtcSecond,
        store: &SnapshotStore,
    ) {
        let (record, key) = (&one.record, &one.record.key);
        let end = match key.timing {
            Timing::Instant(time) => time,
            Timing::Over(period, _) => period.end(),
        };
        if record.rejection.is_some() || end < from {
            return;
        }
        let is_it = |one: &Wanted| one.variable == key.variable && one.level == key.level;
        let wanted = match key.timing {
            Timing::Instant(_) => needed.moments.iter().copied().find(is_it),
            Timing::Over(_, Statistic::Sum) => needed.water.filter(is_it),
            Timing::Over(_, Statistic::Max) => needed.maximum.filter(is_it),
            Timing::Over(..) => None,
        };
        let Some(wanted) = wanted else {
            return;
        };
        let values = || -> Result<Values, FieldError> {
            let (quantity, unit) = (wanted.quantity, record.unit);
            quantity.convert(0.0, unit).ok_or(FieldError::Unit)?;
            let excerpt = Excerpt::decode(&store.object(record.sha256)?)?;
            Ok(Values {
                excerpt,
                quantity,
                unit,
            })
        };
        let Ok(values) = values() else {
            self.unreadable += 1;
            return;
        };
        match key.timing {
            Timing::Instant(time) => {
                let key = (wanted.variable, wanted.level, time);
                self.moments.insert(key, values);
            }
            Timing::Over(period, Statistic::Sum) => self.water.push((period, values)),
            Timing::Over(period, _) => self.maxima.push((period, values)),
        }
    }

    pub fn moment(&self, moment: Moment, node: usize) -> Option<f64> {
        self.moments.get(&moment)?.at(node)
    }

    pub fn totals(&self, node: usize) -> impl Iterator<Item = Total<()>> {
        self.water.iter().filter_map(move |(interval, values)| {
            let error = values.excerpt.packing_error();
            Some(Total {
                origin: (),
                interval: *interval,
                amount: values.at(node)?,
                error: values.quantity.convert(error, values.unit)?,
            })
        })
    }

    fn run(
        &self,
        (model, family): (&ModelFields, Family),
        origin: &RunOrigin,
        (mesh, count): (usize, usize),
        needed: &BTreeSet<usize>,
    ) -> Result<ModelRun, TimeError> {
        let near_ground = schedule(origin.start, model.leads)?;
        let at_levels = schedule(origin.start, LEVEL_LEADS)?;
        let periods = near_ground
            .windows(2)
            .map(|pair| Interval::new(pair[0], pair[1]));
        let node = |number: usize| {
            needed.contains(&number).then(|| {
                let height = origin.geometry.nodes().get(number)?.surface_m;
                Some(self.node(model, (number, height), &near_ground, &at_levels))
            })?
        };
        Ok(ModelRun {
            family,
            start: origin.start,
            is_thermometer: false,
            has_levels: model.levels.is_some(),
            has_own_pressure: model.has_own_pressure,
            mesh,
            nodes: (0..count).map(node).collect(),
            water_periods: periods.collect::<Result<_, _>>()?,
        })
    }

    fn node(
        &self,
        model: &ModelFields,
        (number, height): (usize, Option<f64>),
        near_ground: &Arc<[UtcSecond]>,
        at_levels: &Arc<[UtcSecond]>,
    ) -> Node {
        let value = |variable, level, time| self.moment((variable, level, time), number);
        let pressure = |time| value(model.pressure, GROUND, time);
        let temperature = |time| value(model.temperature, AT_2_M, time);
        // Vapour is linear in time, its other forms are not.
        let vapour = |time| {
            let humidity = match model.moisture {
                Moisture::DewPoint(name) => Humidity::DewPoint(value(name, AT_2_M, time)?),
                // Models may go a little above saturation.
                Moisture::Relative(name) => {
                    Humidity::Relative(value(name, AT_2_M, time)?.min(100.0))
                }
            };
            humidity.vapour(temperature(time), None)
        };
        let vector = |time| match model.wind {
            Wind::Components([u, v]) => Some([value(u, AT_10_M, time)?, value(v, AT_10_M, time)?]),
            Wind::Polar([speed, from]) => {
                let speed = value(speed, AT_10_M, time)?;
                let speed = WindSpeed::new(speed, SpeedUnit::MetersPerSecond).ok()?;
                let from = value(from, AT_10_M, time);
                let from = from.and_then(|from| WindFrom::from_degrees(from).ok());
                let wind = WindVector::from_polar(speed, from).ok()?;
                Some([wind.u(), wind.v()])
            }
        };
        let levels = model.levels.iter().flat_map(|levels| {
            levels.column.levels_hpa.iter().filter_map(|&hpa| {
                let level = Level::PressureHpa(hpa);
                let pressure = Pressure::new(hpa.into(), PressureUnit::HPa).ok()?;
                let series = |variable| Series::new(at_levels, |time| value(variable, level, time));
                let vapour = |time| {
                    let share = Humidity::Specific(value(levels.humidity, level, time)?);
                    share.vapour(None, Some(pressure))
                };
                Some(LevelSeries {
                    pressure,
                    height: series(levels.column.height),
                    temperature: series(levels.column.temperature),
                    vapour: Series::new(at_levels, vapour),
                    wind: levels.column.wind.map(series),
                })
            })
        });
        let maxima = self.maxima.iter().filter_map(|(period, values)| {
            let speed = WindSpeed::new(values.at(number)?, SpeedUnit::MetersPerSecond);
            Some((*period, speed.ok()?))
        });
        let (gust, gust_level) = model.gust;
        let (cloud, cloud_level) = model.cloud;
        Node {
            height,
            pressure: Series::new(near_ground, pressure),
            temperature: Series::new(near_ground, temperature),
            vapour: Series::new(near_ground, vapour),
            wind: [0, 1].map(|axis| Series::new(near_ground, |time| Some(vector(time)?[axis]))),
            cloud: Series::new(near_ground, |time| value(cloud, cloud_level, time)),
            levels: levels.collect(),
            water: self.totals(number).collect(),
            maxima: maxima.collect(),
            gust: Series::new(near_ground, |time| value(gust, gust_level, time)),
        }
    }
}
