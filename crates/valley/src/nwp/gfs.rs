//! What is taken from every run of GFS and how it is described in the catalog.

use thiserror::Error;

use ala::domain::{self, Interval, SourceUnit, TimeError, Timing, UtcSecond};

use super::Statistic;
use super::grib::{Area, Field, Level, NCEP, Parameter};
use super::index::{NoaaKey, Period};

pub const SOURCE: &str = "gfs025";
/// The grid has no name of its own.
pub const GRID: &str = "0p25";
pub const HOST: &str = "https://noaa-gfs-bdp-pds.s3.amazonaws.com/";
/// Between the starts of two runs.
pub const RUN_PERIOD_H: u8 = 6;
/// The forecast is loaded for every hour up to this one.
pub const LAST_LEAD_H: u32 = 96;
pub const AREA: Area = Area {
    lat: (41, 44),
    lon: (73, 76),
};
/// Sums and means start anew after so many hours.
const WINDOW_H: u32 = 6;
const ROWS: u32 = 721;
const COLS: u32 = 1440;
/// A sphere with the radius of 6371229 m.
const EARTH_SHAPE: u8 = 6;

/// The message is not the one that the index has promised.
#[derive(Debug, Error)]
#[error("the message has another {0}")]
pub struct Unlike(&'static str);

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
    Mean,
}

#[derive(Debug, PartialEq)]
pub struct Variable {
    /// As in the index.
    pub name: &'static str,
    /// As in the index.
    place: &'static str,
    kind: Kind,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    /// Outside of it a value is damaged and not rare weather.
    limits: (f64, f64),
}

const fn variable(
    name: &'static str,
    place: &'static str,
    kind: Kind,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    limits: (f64, f64),
) -> Variable {
    Variable {
        name,
        place,
        kind,
        parameter,
        unit,
        limits,
    }
}

const GROUND: &str = "surface";
const AT_2_M: &str = "2 m above ground";
const AT_10_M: &str = "10 m above ground";
const COLUMN: &str = "entire atmosphere";

/// Height of the model surface, all other values belong to it.
pub const SURFACE: Variable = variable(
    "HGT",
    GROUND,
    Kind::Static,
    (0, 3, 5),
    SourceUnit::Metre,
    (-500.0, 9000.0),
);

pub const VARIABLES: [Variable; 11] = {
    use Kind::{Instant, InstantOrMean, Mean, Sums};
    use SourceUnit as Unit;
    let wind = (-150.0, 150.0);
    [
        variable(
            "TMP",
            AT_2_M,
            Instant,
            (0, 0, 0),
            Unit::Kelvin,
            (170.0, 340.0),
        ),
        variable(
            "DPT",
            AT_2_M,
            Instant,
            (0, 0, 6),
            Unit::Kelvin,
            (100.0, 320.0),
        ),
        variable(
            "PRES",
            GROUND,
            Instant,
            (0, 3, 0),
            Unit::Pascal,
            (3e4, 1.1e5),
        ),
        variable(
            "UGRD",
            AT_10_M,
            Instant,
            (0, 2, 2),
            Unit::MetrePerSecond,
            wind,
        ),
        variable(
            "VGRD",
            AT_10_M,
            Instant,
            (0, 2, 3),
            Unit::MetrePerSecond,
            wind,
        ),
        variable(
            "GUST",
            GROUND,
            Instant,
            (0, 2, 22),
            Unit::MetrePerSecond,
            (0.0, 150.0),
        ),
        variable(
            "APCP",
            GROUND,
            Sums,
            (0, 1, 8),
            Unit::KilogramPerSquareMetre,
            (0.0, 5e3),
        ),
        variable("VIS", GROUND, Instant, (0, 19, 0), Unit::Metre, (0.0, 1e5)),
        variable(
            "CAPE",
            GROUND,
            Instant,
            (0, 7, 6),
            Unit::JoulePerKilogram,
            (0.0, 2e4),
        ),
        variable(
            "TCDC",
            COLUMN,
            InstantOrMean,
            (0, 6, 1),
            Unit::Percent,
            (0.0, 100.0),
        ),
        variable(
            "DSWRF",
            GROUND,
            Mean,
            (0, 4, 192),
            Unit::WattPerSquareMetre,
            (0.0, 1500.0),
        ),
    ]
};

impl Variable {
    /// Fields of one file, each with its periods from the best to the last resort.
    pub fn wanted(&self, lead_h: u32) -> Vec<Vec<Period>> {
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
                Kind::Sums | Kind::Mean => Vec::new(),
            };
        };
        match self.kind {
            Kind::Static => Vec::new(),
            Kind::Instant => vec![vec![instant]],
            Kind::InstantOrMean => vec![vec![instant, period(Statistic::Mean, window)]],
            Kind::Mean => vec![vec![period(Statistic::Mean, window)]],
            Kind::Sums if window == 0 => vec![vec![period(Statistic::Sum, 0)]],
            Kind::Sums => vec![
                vec![period(Statistic::Sum, window)],
                vec![period(Statistic::Sum, 0)],
            ],
        }
    }

    pub fn key(&self, run: UtcSecond, period: Period) -> NoaaKey {
        NoaaKey {
            run,
            parameter: self.name.to_owned(),
            level: self.place.to_owned(),
            period,
            member: None,
        }
    }

    pub fn level(&self) -> domain::Level {
        match self.place {
            AT_2_M => domain::Level::AboveGroundM(2),
            AT_10_M => domain::Level::AboveGroundM(10),
            COLUMN => domain::Level::Atmosphere,
            _ => domain::Level::Surface,
        }
    }

    /// Compares a message with what was looked for in the index.
    pub fn check(&self, field: &Field, run: UtcSecond, period: Period) -> Result<(), Unlike> {
        let time = |hours: u32| run.checked_add(i64::from(hours) * 3600).ok();
        let level = match self.level() {
            domain::Level::AboveGroundM(height) => Level::AboveGround(height.into()),
            domain::Level::Atmosphere => Level::Other(10),
            _ => Level::Surface,
        };
        let (discipline, category, number) = self.parameter;
        let parameter = Parameter {
            discipline,
            category,
            number,
        };
        let grid = &field.grid;
        for (is_same, what) in [
            (field.centre == NCEP, "centre"),
            (field.run == run, "run"),
            (field.member.is_none(), "member"),
            (field.parameter == parameter, "parameter"),
            (field.unit == self.unit, "unit"),
            (field.level == level && field.level_to.is_none(), "level"),
            (field.statistic == period.statistic, "statistic"),
            (Some(field.start) == time(period.start_h), "start"),
            (Some(field.end) == time(period.end_h), "end"),
            (
                (grid.rows, grid.cols, grid.earth_shape) == (ROWS, COLS, EARTH_SHAPE),
                "grid",
            ),
        ] {
            if !is_same {
                return Err(Unlike(what));
            }
        }
        Ok(())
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

/// Path of a file on the host, its index has `.idx` after it.
pub fn path(run: UtcSecond, lead_h: u32) -> String {
    let run = run.to_string();
    let (date, time) = run.split_once('T').unwrap_or_default();
    let date = date.replace('-', "");
    let hour = time.split(':').next().unwrap_or_default();
    format!("gfs.{date}/{hour}/atmos/gfs.t{hour}z.pgrb2.0p25.f{lead_h:03}")
}
