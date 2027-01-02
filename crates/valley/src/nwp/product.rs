//! Products of the models: what is taken from a run and how the catalog describes it.

mod aifs;
mod gefs;
mod gfs;
mod ifs;
mod ifs_ens;

use std::collections::BTreeSet;
use std::fmt;

use thiserror::Error;

use ala::domain::{self, Interval, SourceUnit, TimeError, Timing, UtcSecond};
use ala::geo::LonLat;

pub use self::aifs::AIFS025;
pub use self::gefs::GEFS025;
pub use self::gfs::GFS025;
pub use self::ifs::IFS025;
pub use self::ifs_ens::IFS_ENS025;
use super::Statistic;
use super::grib::{Area, Field, LatLonGrid, Level, Parameter};
use super::index::{CONTROL, EcmwfKey, NoaaKey, Period};

/// Between the starts of two runs.
pub const RUN_PERIOD_H: u8 = 6;
/// The budget has a place only for every second run of an ensemble.
const ENSEMBLE_RUN_PERIOD_H: u8 = 12;
/// The forecast is loaded up to this lead.
pub const LAST_LEAD_H: u32 = 96;
/// Sums and means of NOAA start anew after so many hours.
const WINDOW_H: u32 = 6;
/// Between the leads with the levels of pressure.
const PROFILE_STEP_H: u32 = 3;
const ROWS: u32 = 721;
const COLS: u32 = 1440;
const STEP_DEG: f64 = 0.25;
/// A sphere with the radius of 6371229 m.
const EARTH_SHAPE: u8 = 6;

const TEMPERATURE: (u8, u8, u8) = (0, 0, 0);
const DEW_POINT: (u8, u8, u8) = (0, 0, 6);
const SPECIFIC_HUMIDITY: (u8, u8, u8) = (0, 1, 0);
const EASTWARD: (u8, u8, u8) = (0, 2, 2);
const NORTHWARD: (u8, u8, u8) = (0, 2, 3);
const GUST: (u8, u8, u8) = (0, 2, 22);
const PRESSURE: (u8, u8, u8) = (0, 3, 0);
const HEIGHT: (u8, u8, u8) = (0, 3, 5);
const CAPE: (u8, u8, u8) = (0, 7, 6);

const TEMPERATURES_K: (f64, f64) = (170.0, 340.0);
const DEW_POINTS_K: (f64, f64) = (100.0, 320.0);
/// In very dry air numerical errors can make it a little negative.
const HUMIDITIES: (f64, f64) = (-1e-4, 0.05);
const WINDS: (f64, f64) = (-150.0, 150.0);
const GUSTS: (f64, f64) = (0.0, 150.0);
const PRESSURES_PA: (f64, f64) = (3e4, 1.1e5);
/// Of the levels of pressure in metres.
const HEIGHTS: (f64, f64) = (0.0, 1e4);
const CAPES: (f64, f64) = (0.0, 2e4);

const GROUND: domain::Level = domain::Level::Surface;
const AT_2_M: domain::Level = domain::Level::AboveGroundM(2);
const AT_10_M: domain::Level = domain::Level::AboveGroundM(10);
const COLUMN: domain::Level = domain::Level::Atmosphere;

/// Finds a product by the name of its source.
pub fn product(source: &str) -> Option<&'static Product> {
    all().into_iter().find(|one| one.source == source)
}

pub fn all() -> [&'static Product; 5] {
    [&GFS025, &IFS025, &GEFS025, &IFS_ENS025, &AIFS025]
}

/// The message is not the one that the index has promised.
#[derive(Debug, Error)]
#[error("the message has another {0}")]
pub struct Unlike(&'static str);

/// Who has written the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publisher {
    Noaa,
    /// With the names that tell its products apart in the index.
    Ecmwf {
        class: &'static str,
        stream: &'static str,
    },
}

/// How the files hold the members of an ensemble. The control is 0, the perturbed ones
/// go from 1 to the number that is given here.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Members {
    /// A deterministic model.
    None,
    /// Every member has files of its own.
    Apart(u8),
    /// One file has all of them.
    Together(u8),
}

impl Members {
    /// Whose files there are for every lead.
    pub fn files(self) -> Vec<Option<u8>> {
        match self {
            Self::None | Self::Together(_) => vec![None],
            Self::Apart(last) => (0..=last).map(Some).collect(),
        }
    }

    /// Who is wanted in one of these files.
    pub fn of_file(self, file: Option<u8>) -> Vec<Option<u8>> {
        match self {
            Self::None | Self::Apart(_) => vec![file],
            Self::Together(last) => (0..=last).map(Some).collect(),
        }
    }
}

/// Files of one model on the grid of a quarter of a degree.
#[derive(Debug)]
pub struct Product {
    pub source: &'static str,
    /// The grid has no name of its own.
    pub grid: &'static str,
    /// The same files at all hosts, the best one first. Offsets of one copy are never
    /// used for another.
    pub bases: &'static [&'static str],
    /// The same fields already cut to the area, from a service of another provider.
    pub window: Option<Window>,
    /// Limits are common to all products of a provider.
    pub provider: &'static str,
    pub publisher: Publisher,
    pub members: Members,
    /// The deterministic product of the same model. Its surface is that of the members,
    /// and it is their control unless their own files have one.
    pub control: Option<&'static Product>,
    /// Between the starts of two runs.
    pub run_period_h: u8,
    /// Version of everything that makes the kept bytes from the received ones.
    pub parser: &'static str,
    centre: u16,
    /// Between two files.
    pub step_h: u32,
    path: fn(UtcSecond, u32, Option<u8>) -> String,
    /// Height of the model surface, all other values belong to it.
    pub surface: Variable,
    /// The levels of pressure are the last.
    pub variables: Vec<Variable>,
    /// Those of them that an ensemble may be loaded without.
    pub winds: &'static [&'static str],
}

/// How a service cuts the files of a product. The fields stay those of the same source:
/// the values, the nodes and the surface are the same.
#[derive(Debug)]
pub struct Window {
    pub url: &'static str,
    /// Instead of that of the product.
    pub parser: &'static str,
    /// The service tells no step of a field that has one value in the whole area. This is
    /// half a step of the sums of precipitation in the whole fields.
    pub constant_sum_error: f64,
}

impl Product {
    /// Whether this code has made a field, from a whole file or from a window.
    pub fn has_made(&self, parser: &str) -> bool {
        self.parsers().any(|one| one == parser)
    }

    pub fn parsers(&self) -> impl Iterator<Item = &'static str> {
        let window = self.window.as_ref().map(|window| window.parser);
        [self.parser].into_iter().chain(window)
    }

    /// Address of the fields of one file in the area, by the names and the levels.
    pub fn window_query(
        &self,
        area: Area,
        variables: &[&Variable],
        run: UtcSecond,
        lead_h: u32,
    ) -> String {
        let (file, _) = self.paths(run, lead_h, None);
        let (directory, name) = file.rsplit_once('/').unwrap_or(("", &file));
        // The names and the levels do not depend on it.
        let period = Period {
            statistic: Statistic::Instant,
            start_h: lead_h,
            end_h: lead_h,
        };
        let (mut names, mut levels) = (BTreeSet::new(), BTreeSet::new());
        for one in variables {
            let key = one.noaa_key(None, run, period);
            names.insert(key.parameter);
            levels.insert(key.level.replace(' ', "_"));
        }
        let names: String = names.iter().map(|one| format!("&var_{one}=on")).collect();
        let levels: String = levels.iter().map(|one| format!("&lev_{one}=on")).collect();
        // One more row of neighbours on every side, as the whole fields are cut.
        let [south, north, west, east] = [
            f64::from(area.lat.0) - STEP_DEG,
            f64::from(area.lat.1) + STEP_DEG,
            f64::from(area.lon.0) - STEP_DEG,
            f64::from(area.lon.1) + STEP_DEG,
        ];
        format!(
            "dir=%2F{}&file={name}{names}{levels}&subregion=&toplat={north}\
             &leftlon={west}&rightlon={east}&bottomlat={south}",
            directory.replace('/', "%2F")
        )
    }

    /// Nodes that every window has to hold, with the indexes of the whole grid.
    pub fn window_nodes(&self, area: Area) -> Option<Vec<(u32, LonLat)>> {
        LatLonGrid::of_earth(ROWS, COLS, EARTH_SHAPE).around(area)
    }

    /// Paths of a file and of its index below the base.
    pub fn paths(&self, run: UtcSecond, lead_h: u32, member: Option<u8>) -> (String, String) {
        let file = (self.path)(run, lead_h, member);
        let index = match self.publisher {
            Publisher::Noaa => format!("{file}.idx"),
            Publisher::Ecmwf { .. } => format!("{}.index", file.trim_end_matches(".grib2")),
        };
        (file, index)
    }

    /// Keys of a field in an index of ECMWF, one for every name. None when the publisher
    /// is another one.
    pub fn ecmwf_keys(
        &self,
        variable: &Variable,
        member: Option<u8>,
        run: UtcSecond,
        step_h: u32,
    ) -> Vec<EcmwfKey> {
        let Publisher::Ecmwf { class, stream } = self.publisher else {
            return Vec::new();
        };
        let (level_type, level) = match variable.level {
            domain::Level::PressureHpa(pressure) => ("pl", Some(pressure.into())),
            _ => ("sfc", None),
        };
        // The control has a type of its own and no number.
        let (kind, member) = match member {
            None => ("fc", None),
            Some(0) => (CONTROL, None),
            member => ("pf", member),
        };
        let names = [Some(variable.name), variable.alias].into_iter().flatten();
        names
            .map(|name| EcmwfKey {
                run,
                step_h,
                class: class.to_owned(),
                stream: stream.to_owned(),
                kind: kind.to_owned(),
                parameter: name.to_owned(),
                level_type: level_type.to_owned(),
                level,
                member,
            })
            .collect()
    }

    /// Compares a message with what was looked for in the index and tells which of the
    /// periods it has.
    pub fn check(
        &self,
        variable: &Variable,
        member: Option<u8>,
        field: &Field,
        run: UtcSecond,
        periods: &[Period],
    ) -> Result<Period, Unlike> {
        let grid = &field.grid;
        if (grid.rows, grid.cols) != (ROWS, COLS) {
            return Err(Unlike("grid"));
        }
        self.check_apart_from_nodes(variable, member, field, run, periods)
    }

    /// The same for a window, whoever calls it compares the nodes.
    pub fn check_apart_from_nodes(
        &self,
        variable: &Variable,
        member: Option<u8>,
        field: &Field,
        run: UtcSecond,
        periods: &[Period],
    ) -> Result<Period, Unlike> {
        let time = |hours: u32| run.checked_add(i64::from(hours) * 3600).ok();
        let (discipline, category, number) = variable.parameter;
        let parameter = Parameter {
            discipline,
            category,
            number,
        };
        for (is_same, what) in [
            (field.centre == self.centre, "centre"),
            (field.run == run, "run"),
            (field.member == member, "member"),
            (field.parameter == parameter, "parameter"),
            (field.unit == variable.unit, "unit"),
            ((field.level, field.level_to) == variable.place, "level"),
            (field.grid.earth_shape == EARTH_SHAPE, "grid"),
        ] {
            if !is_same {
                return Err(Unlike(what));
            }
        }
        let mut left = periods.to_vec();
        left.retain(|one| one.statistic == field.statistic);
        if left.is_empty() {
            return Err(Unlike("statistic"));
        }
        left.retain(|one| time(one.start_h) == Some(field.start));
        if left.is_empty() {
            return Err(Unlike("start"));
        }
        left.retain(|one| time(one.end_h) == Some(field.end));
        left.first().copied().ok_or(Unlike("end"))
    }
}

/// What the values say about time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Only at the start of the run.
    Static,
    Instant,
    /// The mean replaces a momentary value that is absent, and stays marked as a mean.
    InstantOrMean,
    /// From the start of the window and from that of the run.
    Sums,
    /// From the start of the run.
    Total,
    /// Of the current window.
    Window(Statistic),
    /// Of the last hours. The index does not tell how many, only the message does.
    Max(&'static [u32]),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Variable {
    /// As in the index and in the catalog.
    pub name: &'static str,
    /// Another name of the same values in some indexes.
    alias: Option<&'static str>,
    level: domain::Level,
    /// The same in the terms of GRIB, with the other side of a layer.
    place: (Level, Option<Level>),
    kind: Kind,
    /// Between the leads that it is taken for.
    step_h: u32,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    /// Outside of it a value is damaged and not rare weather.
    limits: (f64, f64),
}

/// For every file and with the usual place, whatever differs is set after that.
fn variable(
    name: &'static str,
    level: domain::Level,
    kind: Kind,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    limits: (f64, f64),
) -> Variable {
    let place = match level {
        domain::Level::Surface => Level::Surface,
        domain::Level::AboveGroundM(height) => Level::AboveGround(height.into()),
        domain::Level::PressureHpa(pressure) => Level::Pressure(f64::from(pressure) * 100.0),
        domain::Level::Atmosphere => Level::Other(10),
    };
    Variable {
        name,
        alias: None,
        level,
        place: (place, None),
        kind,
        step_h: 1,
        parameter,
        unit,
        limits,
    }
}

/// Air at levels of pressure: height, temperature, humidity and wind.
///
/// Under the ground of the model it is invented, whoever uses the levels has to leave
/// such ones out.
fn profile(levels_hpa: &[u16], names: [&'static str; 5]) -> Vec<Variable> {
    let speed = SourceUnit::MetrePerSecond;
    let forms = [
        (HEIGHT, SourceUnit::Metre, HEIGHTS),
        (TEMPERATURE, SourceUnit::Kelvin, TEMPERATURES_K),
        (
            SPECIFIC_HUMIDITY,
            SourceUnit::KilogramPerKilogram,
            HUMIDITIES,
        ),
        (EASTWARD, speed, WINDS),
        (NORTHWARD, speed, WINDS),
    ];
    let mut all = Vec::new();
    for level in levels_hpa {
        let level = domain::Level::PressureHpa(*level);
        for (name, (parameter, unit, limits)) in names.into_iter().zip(forms) {
            all.push(Variable {
                step_h: PROFILE_STEP_H,
                ..variable(name, level, Kind::Instant, parameter, unit, limits)
            });
        }
    }
    all
}

impl fmt::Display for Variable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.level {
            domain::Level::PressureHpa(pressure) => write!(f, "{} at {pressure} hPa", self.name),
            _ => f.write_str(self.name),
        }
    }
}

impl Variable {
    /// Fields of one file, each with its periods from the best to the last resort.
    pub fn wanted(&self, lead_h: u32) -> Vec<Vec<Period>> {
        if !lead_h.is_multiple_of(self.step_h) {
            return Vec::new();
        }
        let period = |statistic, start_h| Period {
            statistic,
            start_h,
            end_h: lead_h,
        };
        let instant = period(Statistic::Instant, lead_h);
        // Nothing has been collected at the start of the run.
        let Some(window) = lead_h.checked_sub(1).map(|h| h / WINDOW_H * WINDOW_H) else {
            return match self.kind {
                Kind::Static | Kind::Instant | Kind::InstantOrMean => vec![vec![instant]],
                Kind::Sums | Kind::Total | Kind::Window(_) | Kind::Max(_) => Vec::new(),
            };
        };
        match self.kind {
            Kind::Static => Vec::new(),
            Kind::Instant => vec![vec![instant]],
            Kind::InstantOrMean => vec![vec![instant, period(Statistic::Mean, window)]],
            Kind::Window(statistic) => vec![vec![period(statistic, window)]],
            Kind::Sums if window > 0 => vec![
                vec![period(Statistic::Sum, window)],
                vec![period(Statistic::Sum, 0)],
            ],
            Kind::Sums | Kind::Total => vec![vec![period(Statistic::Sum, 0)]],
            Kind::Max(lengths_h) => {
                let starts = lengths_h.iter().filter_map(|one| lead_h.checked_sub(*one));
                vec![starts.map(|start| period(Statistic::Max, start)).collect()]
            }
        }
    }

    pub fn noaa_key(&self, member: Option<u8>, run: UtcSecond, period: Period) -> NoaaKey {
        NoaaKey {
            run,
            parameter: self.name.to_owned(),
            level: match self.level {
                domain::Level::Surface => "surface".to_owned(),
                domain::Level::AboveGroundM(height) => format!("{height} m above ground"),
                domain::Level::PressureHpa(pressure) => format!("{pressure} mb"),
                domain::Level::Atmosphere => "entire atmosphere".to_owned(),
            },
            period,
            member,
        }
    }

    pub fn level(&self) -> domain::Level {
        self.level
    }

    /// Why the values must not be used.
    pub fn rejection(&self, values: &[Option<f32>], packing_error: f64) -> Option<String> {
        let (low, high) = self.limits;
        let limits = low - packing_error..=high + packing_error;
        let mut present = values.iter().flatten().map(|value| f64::from(*value));
        if let Some(wrong) = present.clone().find(|value| !limits.contains(value)) {
            return Some(format!("{wrong} {} is not possible", self.unit));
        }
        present.next().is_none().then(|| "no values".to_owned())
    }

    pub fn unit(&self) -> SourceUnit {
        self.unit
    }
}

/// Time of a field in the catalog.
pub fn timing(run: UtcSecond, period: Period) -> Result<Timing, TimeError> {
    let time = |hours: u32| run.checked_add(i64::from(hours) * 3600);
    let statistic = match period.statistic {
        Statistic::Instant => return Ok(Timing::Instant(time(period.end_h)?)),
        Statistic::Sum => domain::Statistic::Sum,
        Statistic::Mean => domain::Statistic::Mean,
        Statistic::Max => domain::Statistic::Max,
        Statistic::Min => domain::Statistic::Min,
    };
    let interval = Interval::new(time(period.start_h)?, time(period.end_h)?)?;
    Ok(Timing::Over(interval, statistic))
}

/// Date and hour of a run as the paths have them, `20261229` and `00`.
fn date_and_hour(run: UtcSecond) -> (String, String) {
    let run = run.to_string();
    let (date, time) = run.split_once('T').unwrap_or_default();
    let hour = time.split(':').next().unwrap_or_default();
    (date.replace('-', ""), hour.to_owned())
}

#[cfg(test)]
mod tests {
    use ala::domain::Family;
    use ala::ingest::{AIFS, ENSEMBLE_FIELDS, MODELS, Wanted};

    use super::*;

    #[test]
    fn scenarios_read_what_is_loaded() {
        for one in &ENSEMBLE_FIELDS {
            let product = product(one.ensemble.source()).unwrap();
            let members = match product.members {
                Members::Apart(count) | Members::Together(count) => usize::from(count),
                Members::None => 0,
            };
            assert_eq!(one.ensemble.members(), members + 1);
            check(product, &one.fields());
        }
    }

    #[test]
    fn forecast_reads_what_is_loaded() {
        for product in all() {
            let model = MODELS.iter().find(|one| one.source == product.source);
            // Ensembles and the learned model have no voice of their own.
            let family = Family::of(&product.source.parse().unwrap());
            assert_eq!(model.is_some(), family.is_some(), "{}", product.source);
            let Some(model) = model else {
                continue;
            };
            let mut fields = model.moments();
            fields.extend([model.water(), model.gust()]);
            check(product, &fields);
        }
        check(product(AIFS.source).unwrap(), &AIFS.fields());
    }

    fn check(product: &Product, fields: &[Wanted]) {
        for field in fields {
            let is_it = |one: &&Variable| (one.name, one.level) == (field.variable, field.level);
            let own = product.variables.iter().find(is_it);
            let own = own.unwrap_or_else(|| panic!("{field:?}"));
            assert!(field.quantity.convert(1.0, own.unit).is_some(), "{field:?}");
            let files = (1..=LAST_LEAD_H).filter(|lead| lead.is_multiple_of(product.step_h));
            let loaded: Vec<_> = files.filter(|lead| !own.wanted(*lead).is_empty()).collect();
            let read: Vec<_> = field.leads.all().skip(1).collect();
            assert_eq!(read, loaded, "{field:?}");
        }
    }
}
