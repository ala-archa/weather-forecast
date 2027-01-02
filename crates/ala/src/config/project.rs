use std::collections::HashSet;
use std::path::Path;

use serde::Deserialize;
use thiserror::Error;

use super::Problem;
use super::check::Check;
use super::zones;
use crate::domain::{Ensemble, Family, UtcOffset};
use crate::geo::{Cell, Grid, LonLat, PIXEL_M, ProjectionError, SIDE, Utm, Zone};

const PUBLISH_HOURS: u32 = 72;
/// A longer name does not fit into the head of the page on a phone.
const MAX_NAME: usize = 40;
/// Degrees from the central meridian to the middle of an area. Further away another zone
/// fits better, and the north of the grid turns away from the true one.
const MOST_FROM_MERIDIAN: f64 = 3.5;

/// Degrees from Greenwich to the sides of an area. The fields of the models end at 180, and
/// more than a degree around the area is needed of them.
const MOST_FROM_GREENWICH: f64 = 178.0;

/// Settings shared by both nodes.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectSettings {
    version: u32,
    /// Name of the time zone that the page shows its hours in and the valley counts its
    /// days in.
    pub timezone: String,
    pub area: Area,
    pub station: Station,
    pub clock: Clock,
    pub forecast: Forecast,
}

/// The valley server can count neither the days nor the hours of such a zone.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{0} is not in the list of the valley server: it knows the zones whose clocks are never \
     changed, such as Asia/Bishkek or UTC"
)]
pub struct UnknownOffset(String);

impl ProjectSettings {
    /// Of the local time in the reports and the experiments of the valley server. Its
    /// settings are not accepted without one.
    pub fn utc_offset(&self) -> Result<UtcOffset, UnknownOffset> {
        zones::offset(&self.timezone).ok_or_else(|| UnknownOffset(self.timezone.clone()))
    }

    /// The cell of the station, absent when it is outside of the grid.
    pub fn station_cell(&self) -> Result<Option<Cell>, ProjectionError> {
        let grid = self.area.grid();
        Ok(grid.locate(self.station.location().in_zone(grid.zone())?))
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Area {
    pub id: String,
    /// What people call it. Files from before the names came mean the first area.
    #[serde(default = "first_area")]
    pub name: String,
    pub pixel_m: u32,
    /// Northern zone of UTM, `EPSG:32601` to `EPSG:32660`.
    pub crs: Zone,
    pub vertical: String,
    /// Western edge of the grid, easting in metres.
    pub west: u32,
    /// Northern edge of the grid, northing in metres.
    pub north: u32,
    pub cols: u32,
    pub rows: u32,
    pub halo_cells: u32,
    pub terrain: Terrain,
    pub ice: Ice,
}

fn first_area() -> String {
    "Ала-Арча".to_owned()
}

fn first_station() -> String {
    "Хижина Рацека".to_owned()
}

impl Area {
    pub fn grid(&self) -> Grid {
        Grid::new(self.crs, self.west, self.north)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Terrain {
    /// Heights of GLO-30. Those of HMA are not even here, only its details within a cell
    /// may be used.
    #[serde(rename = "cop30-rgi7")]
    Cop30Rgi7,
    /// Set only by the test stand, never read from a file.
    #[serde(skip_deserializing)]
    Cop30DemoRgi7,
}

impl Terrain {
    /// Identifier used in snapshots and manifests.
    pub fn id(self) -> &'static str {
        match self {
            Self::Cop30Rgi7 => "cop30-rgi7",
            Self::Cop30DemoRgi7 => "cop30-demo-rgi7",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Ice {
    #[serde(rename = "rgi7")]
    Rgi7,
}

impl Ice {
    /// Identifier used in snapshots and manifests.
    pub fn id(self) -> &'static str {
        match self {
            Self::Rgi7 => "rgi7",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Station {
    pub id: String,
    /// What people call it, see [`Area::name`].
    #[serde(default = "first_station")]
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub elevation_m: f64,
    pub correction_temperature: bool,
    pub use_rh: bool,
    pub use_lux: bool,
    pub use_camera_features: bool,
}

impl Station {
    pub fn location(&self) -> LonLat {
        LonLat {
            lon: self.lon,
            lat: self.lat,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clock {
    pub issue_every_min: u32,
    pub publish_hours: u32,
    pub reserve_hours: u32,
    pub fetch_lead_h: u32,
    pub aging_after_h: u32,
    pub stale_after_h: u32,
    pub clock_error_s: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forecast {
    pub algorithm: Algorithm,
    pub primary_families: Vec<Family>,
    pub ensembles: Vec<Ensemble>,
    pub shadow: Vec<ShadowModel>,
    pub threshold_wet_mm: f64,
    pub threshold_gust_ms: f64,
    pub max_init_age_h: u32,
    pub ensemble_min_fraction: f64,
    pub ice_correction: bool,
    pub deploy_learning: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
pub enum Algorithm {
    #[serde(rename = "baseline-1")]
    Baseline1,
    /// Set only by the test stand, never read from a file.
    #[serde(skip_deserializing)]
    SyntheticV1,
}

impl Algorithm {
    /// Identifier used in snapshots and manifests.
    pub fn id(self) -> &'static str {
        match self {
            Self::Baseline1 => "baseline-1",
            Self::SyntheticV1 => "synthetic-v1",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
pub enum ShadowModel {
    #[serde(rename = "aifs025")]
    Aifs025,
}

pub(super) fn check(file: &Path, raw: ProjectSettings) -> Result<ProjectSettings, Vec<Problem>> {
    let mut check = Check::new(file);
    check.version(raw.version);
    check.ensure(
        is_zone_name(&raw.timezone),
        "timezone",
        "is not a name like Asia/Bishkek",
    );
    let known = check.problem_count();
    check_area(&mut check, &raw.area);
    check_station(&mut check, &raw.station);
    if check.problem_count() == known {
        check.parsed("area", check_zone(raw.area.grid()));
    }
    // A wrong edge or coordinate is already reported, the cell would only repeat it.
    if check.problem_count() == known {
        match raw.station_cell() {
            Ok(Some(_)) => {}
            Ok(None) => check.fail("station", "is outside of the area"),
            Err(error) => check.fail("station", error),
        }
    }
    check_clock(&mut check, &raw.clock);
    check_forecast(&mut check, &raw.forecast);
    check.finish(Some(raw))
}

/// What only the valley server cannot do: to take the fields of the models over the date line
/// and to count the days in a zone that changes its clocks. The evaluation has one offset
/// from UTC, half of the days would silently be wrong.
pub(super) fn check_for_valley(
    file: &Path,
    settings: &ProjectSettings,
) -> Result<(), Vec<Problem>> {
    let mut check = Check::new(file);
    check.parsed("timezone", settings.utc_offset());
    if let Some(bounds) = check.parsed("area", settings.area.grid().bounds()) {
        check.ensure(
            bounds.west >= -MOST_FROM_GREENWICH && bounds.east <= MOST_FROM_GREENWICH,
            "area",
            format_args!("is further than {MOST_FROM_GREENWICH} degrees from Greenwich"),
        );
    }
    check.finish(Some(()))
}

/// Only the browser has the rules of the zones, so it alone can tell whether there is such one.
fn is_zone_name(name: &str) -> bool {
    let is_part = |part: &str| {
        !part.is_empty()
            && (part.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"_+-".contains(&byte))
    };
    name.len() <= 64
        && name.starts_with(|first: char| first.is_ascii_alphabetic())
        && name.split('/').all(is_part)
}

fn check_name(check: &mut Check<'_>, field: &str, name: &str) {
    check.ensure(
        name.trim() == name
            && (1..=MAX_NAME).contains(&name.chars().count())
            && !name.contains(|one: char| one.is_control() || "{}".contains(one)),
        field,
        format_args!("must be 1 to {MAX_NAME} characters without braces and spaces at the ends"),
    );
}

fn check_area(check: &mut Check<'_>, area: &Area) {
    check.ensure(!area.id.is_empty(), "area.id", "must not be empty");
    check_name(check, "area.name", &area.name);
    check.equal("area.pixel_m", area.pixel_m, PIXEL_M);
    check.equal("area.vertical", area.vertical.as_str(), "EGM2008");
    check.range("area.west", area.west, 100_000..=900_000);
    check.range("area.north", area.north, 0..=10_000_000);
    check.equal("area.cols", area.cols, SIDE);
    check.equal("area.rows", area.rows, SIDE);
    check.range("area.halo_cells", area.halo_cells, 0..=1000);
}

/// The whole area must lie in one zone, and near enough to the meridian of the named one.
fn check_zone(grid: Grid) -> Result<(), String> {
    let place = |point| -> Result<_, String> {
        let place: Result<LonLat, ProjectionError> = Utm::try_into(point);
        place.map_err(|error| error.to_string())
    };
    let middle = place(grid.middle())?.lon;
    let off = grid.zone().from_meridian(middle).abs();
    if off > MOST_FROM_MERIDIAN {
        return Err(format!(
            "its middle is {off:.2} degrees from the central meridian of {}, at most \
             {MOST_FROM_MERIDIAN} are allowed, it belongs to {}",
            grid.zone(),
            Zone::containing(middle)
        ));
    }
    let own = Zone::containing(middle);
    for corner in grid.corners() {
        let other = Zone::containing(place(corner)?.lon);
        if other != own {
            return Err(format!("the border of {own} and {other} goes through it"));
        }
    }
    Ok(())
}

fn check_station(check: &mut Check<'_>, station: &Station) {
    check.ensure(!station.id.is_empty(), "station.id", "must not be empty");
    check_name(check, "station.name", &station.name);
    check.range("station.lat", station.lat, -90.0..=90.0);
    check.range("station.lon", station.lon, -180.0..=180.0);
    check.range("station.elevation_m", station.elevation_m, -500.0..=9000.0);
    not_implemented(
        check,
        &[
            (
                "station.correction_temperature",
                station.correction_temperature,
            ),
            ("station.use_rh", station.use_rh),
            ("station.use_lux", station.use_lux),
            ("station.use_camera_features", station.use_camera_features),
        ],
    );
}

fn check_clock(check: &mut Check<'_>, clock: &Clock) {
    check.equal("clock.issue_every_min", clock.issue_every_min, 60);
    check.equal("clock.publish_hours", clock.publish_hours, PUBLISH_HOURS);
    check.range("clock.reserve_hours", clock.reserve_hours, 0..=12);
    // Checked against constants, so that wrong neighbours cannot overflow the sum.
    check.range("clock.fetch_lead_h", clock.fetch_lead_h, 72..=384);
    check.ensure(
        clock.fetch_lead_h >= PUBLISH_HOURS.saturating_add(clock.reserve_hours),
        "clock.fetch_lead_h",
        "must cover publish_hours and reserve_hours",
    );
    check.range("clock.aging_after_h", clock.aging_after_h, 1..=72);
    check.ensure(
        clock.aging_after_h < clock.stale_after_h,
        "clock.stale_after_h",
        "must be greater than aging_after_h",
    );
    check.ensure(
        clock.stale_after_h < PUBLISH_HOURS,
        "clock.stale_after_h",
        "must be less than publish_hours",
    );
    check.range("clock.clock_error_s", clock.clock_error_s, 1..=600);
}

fn check_forecast(check: &mut Check<'_>, forecast: &Forecast) {
    check.ensure(
        !forecast.primary_families.is_empty(),
        "forecast.primary_families",
        "must not be empty",
    );
    unique(
        check,
        "forecast.primary_families",
        &forecast.primary_families,
    );
    unique(check, "forecast.ensembles", &forecast.ensembles);
    unique(check, "forecast.shadow", &forecast.shadow);
    check.range(
        "forecast.threshold_wet_mm",
        forecast.threshold_wet_mm,
        0.01..=100.0,
    );
    check.range(
        "forecast.threshold_gust_ms",
        forecast.threshold_gust_ms,
        1.0..=100.0,
    );
    check.range("forecast.max_init_age_h", forecast.max_init_age_h, 1..=24);
    check.range(
        "forecast.ensemble_min_fraction",
        forecast.ensemble_min_fraction,
        // Without a single member the shares would mean something else.
        1.0..=1.0,
    );
    not_implemented(
        check,
        &[
            ("forecast.ice_correction", forecast.ice_correction),
            ("forecast.deploy_learning", forecast.deploy_learning),
        ],
    );
}

fn unique<T: Eq + std::hash::Hash>(check: &mut Check<'_>, field: &str, items: &[T]) {
    let distinct: HashSet<_> = items.iter().collect();
    check.ensure(distinct.len() == items.len(), field, "has repeated items");
}

/// A flag without code behind it must not look enabled to the operator.
fn not_implemented(check: &mut Check<'_>, flags: &[(&str, bool)]) {
    for (field, enabled) in flags {
        check.ensure(!enabled, field, "is not implemented, must be false");
    }
}
