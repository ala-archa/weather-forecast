//! Reports of Kyrgyzhydromet, the national weather service, in WIS2: which stations are
//! asked and what their numbers mean.

mod mark;
mod weather;

use std::collections::BTreeSet;
use std::time::Duration;

use super::isoc::Site;
use crate::domain::{Gap, Quality, Reading, StationSample, StationSeries, UtcInstant};

pub use self::mark::{BlockMark, Evidence, MARK_VERSION, block_marks, measured_amount};
pub use self::weather::{
    PastWeather, PeriodReason, Precipitation, PresentWeather, WEATHER_VERSION, WeatherReport,
    weather_reports,
};

/// Name of the network as a source.
pub const WIS2: &str = "wis2";

/// A station whose reports are loaded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Station {
    /// Its only name in the network.
    pub wigos: &'static str,
    /// The height is that of the ground.
    pub site: Site,
    /// The pressure is measured here.
    pub barometer_m: f64,
}

/// The nearest one first. Positions and heights are those of the catalogue of the
/// network, 31 December 2026. Baytik stands where the Baitik of ISOC does: these are two
/// instruments, but not two independent witnesses.
pub const STATIONS: &[Station] = &[
    station(
        "0-417-0-38486",
        ("Ala-Archa", 42.565_012, 74.482_729),
        2140.0,
        2142.0,
    ),
    station(
        "0-417-0-38355",
        ("Baytik", 42.649_532, 74.495_889),
        1580.0,
        1582.0,
    ),
    station(
        "0-20000-0-38353",
        ("Bishkek", 42.85, 74.533_333_333_3),
        756.0,
        758.0,
    ),
    station(
        "0-417-0-38359",
        ("Teo-Ashuu", 42.317_986_7, 73.804_023_1),
        3500.0,
        3502.0,
    ),
];

/// What the reports of a station are kept under. Another name would begin another series,
/// so it is not a setting: a station that is not in the list above has only its WIGOS one.
pub fn name_of(wigos: &str) -> &str {
    let known = STATIONS.iter().find(|one| one.wigos == wigos);
    known.map_or(wigos, |one| one.site.name)
}

const fn station(
    wigos: &'static str,
    (name, latitude, longitude): (&'static str, f64, f64),
    height_m: f64,
    barometer_m: f64,
) -> Station {
    Station {
        wigos,
        site: Site {
            name,
            latitude,
            longitude,
            height_m,
        },
        barometer_m,
    }
}

pub(super) const AIR_TEMPERATURE: &str = "air_temperature";
const PRECIPITATION: &str = "total_precipitation_or_total_water_equivalent";
/// Equal to millimetres of water.
const PRECIPITATION_UNIT: &str = "kg m-2";
/// This is how BUFR writes a trace.
const TRACE: f64 = -0.1;
/// More than has ever fallen anywhere within a day.
const MOST_MM: f64 = 2000.0;

/// What the numbers of a field have to be like.
struct Field {
    name: &'static str,
    unit: &'static str,
    limits: (f64, f64),
    /// A mean or an extreme, worth nothing if nobody knows over what time.
    has_length: bool,
}

const fn field(
    name: &'static str,
    unit: &'static str,
    limits: (f64, f64),
    has_length: bool,
) -> Field {
    Field {
        name,
        unit,
        limits,
        has_length,
    }
}

const FIELDS: &[Field] = &[
    field(AIR_TEMPERATURE, "Celsius", (-70.0, 55.0), false),
    field("dewpoint_temperature", "Celsius", (-90.0, 55.0), false),
    field(
        "maximum_temperature_at_height_and_over_period_specified",
        "Celsius",
        (-70.0, 55.0),
        true,
    ),
    field(
        "minimum_temperature_at_height_and_over_period_specified",
        "Celsius",
        (-70.0, 55.0),
        true,
    ),
    field("relative_humidity", "%", (0.0, 100.0), false),
    field("non_coordinate_pressure", "hPa", (450.0, 1100.0), false),
    field(
        "pressure_reduced_to_mean_sea_level",
        "hPa",
        (850.0, 1100.0),
        false,
    ),
    field("total_snow_depth", "m", (0.0, 15.0), false),
    field("wind_speed", "m/s", (0.0, 90.0), true),
    field("wind_direction", "deg", (0.0, 360.0), true),
    field("maximum_wind_gust_speed", "m/s", (0.0, 120.0), true),
    field("horizontal_visibility", "m", (0.0, 1e6), false),
    field("cloud_cover_total", "%", (0.0, 100.0), false),
];

/// Reads a number of a known field. Precipitation has its own function. Codes come as a
/// text without a number, `weather_reports` reads those of the weather.
///
/// A mean or an extreme belongs to the whole time from `since` to `observed_at`: the
/// highest temperature of 12 hours is not that of an hour.
pub fn read(series: &StationSeries, sample: &StationSample) -> Option<Reading<f64>> {
    let field = FIELDS.iter().find(|one| one.name == series.field)?;
    let (low, high) = field.limits;
    Some(match (sample.qc, sample.value) {
        (Quality::Ok, Some(value))
            if series.unit == field.unit
                && sample.since.is_some() == field.has_length
                && (low..=high).contains(&value) =>
        {
            Reading::Valid(value)
        }
        (Quality::Missing, _) => Reading::Missing(Gap::Absent),
        _ => Reading::Missing(Gap::Invalid),
    })
}

/// How much has fallen from `since` to `observed_at` of a sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Amount {
    /// Too little to be measured.
    Trace,
    /// The program that turns the reports into BUFR writes a trace as zero as well.
    ZeroOrTrace,
    Millimetres(f64),
}

/// Reads an amount of precipitation, if the series is one. A report without it does not
/// say that it was dry, and a sum over an unknown time is not an amount.
pub fn precipitation(series: &StationSeries, sample: &StationSample) -> Option<Reading<Amount>> {
    if series.field != PRECIPITATION {
        return None;
    }
    let is_clear = series.unit == PRECIPITATION_UNIT && sample.since.is_some();
    Some(match (sample.qc, sample.value) {
        (Quality::Missing, _) => Reading::Missing(Gap::Absent),
        (Quality::Ok, Some(TRACE)) if is_clear => Reading::Valid(Amount::Trace),
        (Quality::Ok, Some(0.0)) if is_clear => Reading::Valid(Amount::ZeroOrTrace),
        (Quality::Ok, Some(value)) if is_clear && value > 0.0 && value <= MOST_MM => {
            Reading::Valid(Amount::Millimetres(value))
        }
        _ => Reading::Missing(Gap::Invalid),
    })
}

const SNOW_JUMP_M: f64 = 1.0;
const SNOW_JUMP_WITHIN: Duration = Duration::from_secs(24 * 3600);

/// Finds the depths of snow in metres that differ by more than a metre from every
/// neighbour within a day. Takes them in the order of time. The next report may clear
/// the last one of them.
pub fn check_snow_depth(samples: &[(UtcInstant, f64)]) -> BTreeSet<UtcInstant> {
    let near = |one: &(UtcInstant, f64), other: Option<&(UtcInstant, f64)>| {
        let other = other?;
        let elapsed = one.0.nanos_since(other.0).unsigned_abs();
        (elapsed <= SNOW_JUMP_WITHIN.as_nanos()).then(|| (one.1 - other.1).abs() > SNOW_JUMP_M)
    };
    let mut found = BTreeSet::new();
    for (place, one) in samples.iter().enumerate() {
        let before = place.checked_sub(1).and_then(|place| samples.get(place));
        let neighbours = [near(one, before), near(one, samples.get(place + 1))];
        let mut neighbours = neighbours.into_iter().flatten().peekable();
        if neighbours.peek().is_some() && neighbours.all(|is_jump| is_jump) {
            found.insert(one.0);
        }
    }
    found
}
