//! Fields of GRIB2 messages.
//!
//! Only what our sources really send is accepted. Anything else is an error and not a guess.

use std::panic::{AssertUnwindSafe, catch_unwind};

use grib::def::grib2::template::param_set::{
    DateTime, FixedSurface, ForecastTime, Horizontal, ProductParam, SimplePacking, Statistical,
};
use grib::def::grib2::{
    DataRepresentationTemplate, GridDefinitionTemplate, ProductDefinitionTemplate, Section1,
    Section3, Section4, Section5,
};
use grib::{Grib2SubmessageDecoder, MissingValue, TryFromSlice};
use thiserror::Error;

use ala::domain::{Geometry, SourceUnit, TimeError, UtcSecond};
use ala::geo::{self, LonLat, ProjectionError};

use super::Statistic;

const MAGIC: &[u8] = b"GRIB";
const END: &[u8] = b"7777";
/// Values of all fields of one message. The largest grid of our sources has 3 million.
const MAX_VALUES: usize = 8 << 20;
/// Coordinates are whole millionths of a degree.
const DEGREE: i64 = 1_000_000;
const CIRCLE: i64 = 360 * DEGREE;
pub const NCEP: u16 = 7;
pub const DWD: u16 = 78;
/// Values of an unstructured grid belong to the centres of its cells.
const CENTRES: u8 = 1;
pub const ECMWF: u16 = 98;

#[derive(Debug, Error)]
pub enum GribError {
    #[error("the message is damaged: {0}")]
    Damaged(&'static str),
    #[error("{what} {code} is not supported")]
    Unsupported { what: &'static str, code: u32 },
    #[error("parameter {0:?} is not known")]
    UnknownParameter(Parameter),
    #[error("time of the field: {0}")]
    Time(#[from] TimeError),
    #[error("values: {0}")]
    Values(#[from] grib::GribError),
}

fn unsupported(what: &'static str, code: impl Into<u32>) -> GribError {
    GribError::Unsupported {
        what,
        code: code.into(),
    }
}

/// Numbers of the tables of WMO. From 192 on they belong to the centre.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parameter {
    pub discipline: u8,
    pub category: u8,
    pub number: u8,
}

impl Parameter {
    /// Units of the parameters that our sources send.
    fn unit(self, centre: u16, statistic: Statistic) -> Option<SourceUnit> {
        let unit = match (self.discipline, self.category, self.number) {
            // Temperature and dew point.
            (0, 0, 0 | 6) => SourceUnit::Kelvin,
            // Relative humidity.
            (0, 1, 1) => SourceUnit::Percent,
            // Specific humidity.
            (0, 1, 0) => SourceUnit::KilogramPerKilogram,
            // Precipitation.
            (0, 1, 8) => SourceUnit::KilogramPerSquareMetre,
            // Rates of precipitation and of snow, their sums are amounts.
            (0, 1, 52 | 53) if statistic == Statistic::Sum => SourceUnit::KilogramPerSquareMetre,
            // Wind to the east, to the north and gust.
            (0, 2, 2 | 3 | 22) => SourceUnit::MetrePerSecond,
            (0, 3, 0) => SourceUnit::Pascal,
            // Geopotential, not a height yet.
            (0, 3, 4) => SourceUnit::SquareMetrePerSquareSecond,
            // Geopotential height, height of the surface and visibility.
            (0, 3, 5 | 6) | (0, 19, 0) => SourceUnit::Metre,
            // Clouds.
            (0, 6, 1) => SourceUnit::Percent,
            // CAPE.
            (0, 7, 6) => SourceUnit::JoulePerKilogram,
            // Latitude and longitude of the nodes.
            (0, 191, 1 | 2) => SourceUnit::Degree,
            // Its own number for the sunlight that comes down.
            (0, 4, 192) if centre == NCEP => SourceUnit::WattPerSquareMetre,
            // Sunlight that comes down, its sum is in other units than the flux.
            (0, 4, 7) => match statistic {
                Statistic::Sum => SourceUnit::JoulePerSquareMetre,
                _ => SourceUnit::WattPerSquareMetre,
            },
            // Its own numbers for precipitation, for snow, for all clouds and for low ones.
            (0, 1, 193 | 198) if centre == ECMWF => SourceUnit::MetreOfWater,
            (0, 6, 192 | 193) if centre == ECMWF => SourceUnit::Fraction,
            _ => return None,
        };
        Some(unit)
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Level {
    Surface,
    /// Metres above the ground.
    AboveGround(f64),
    /// Pressure in Pa.
    Pressure(f64),
    /// Code of WMO table 4.5.
    Other(u8),
}

/// Whole degrees on every side of the grid that are kept of a model.
const AROUND_DEG: i32 = 1;
/// Nodes behind the border of an area are taken this far, in degrees. That is one row of the
/// regular grids and about two cells of ICON.
const MARGIN_DEG: f64 = 0.25;

/// Part of the Earth in whole degrees, the borders included. It does not cross the
/// meridian of 180 degrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Area {
    pub lat: (i32, i32),
    pub lon: (i32, i32),
}

impl Area {
    /// What is kept of the models for a grid. Whole degrees stay the same when the grid is
    /// moved a little, and so do the nodes of the fields that are here already.
    pub fn of(grid: geo::Grid) -> Result<Self, ProjectionError> {
        let bounds = grid.bounds()?;
        let below = |degrees: f64| degrees.floor() as i32 - AROUND_DEG;
        let above = |degrees: f64| degrees.ceil() as i32 + AROUND_DEG;
        Ok(Self {
            lat: (below(bounds.south), above(bounds.north)),
            lon: (below(bounds.west), above(bounds.east)),
        })
    }

    /// Whether a node is inside of the area or not far behind its border.
    pub fn takes(self, place: LonLat) -> bool {
        let is_within = |value: f64, (low, high): (i32, i32)| {
            (f64::from(low) - MARGIN_DEG..=f64::from(high) + MARGIN_DEG).contains(&value)
        };
        is_within(place.lat, self.lat) && is_within(place.lon, self.lon)
    }

    /// Whether there are nodes behind every border.
    pub fn is_surrounded(self, nodes: impl Iterator<Item = LonLat> + Clone) -> bool {
        let has = |is_there: &dyn Fn(LonLat) -> bool| nodes.clone().any(is_there);
        has(&|one| one.lat < f64::from(self.lat.0))
            && has(&|one| one.lat > f64::from(self.lat.1))
            && has(&|one| one.lon < f64::from(self.lon.0))
            && has(&|one| one.lon > f64::from(self.lon.1))
    }

    /// Whether these are the nodes of this area and not of one that the settings had before.
    pub fn is_of(self, geometry: &Geometry) -> bool {
        let nodes = geometry.nodes().iter().map(|node| LonLat {
            lon: node.lon,
            lat: node.lat,
        });
        nodes.clone().all(|node| self.takes(node)) && self.is_surrounded(nodes)
    }
}

/// Rows or columns between two borders and the nearest one behind each of them.
fn band(
    count: u32,
    step: i64,
    (low, high): (i32, i32),
    place: impl Fn(u32) -> i64,
) -> Option<Vec<u32>> {
    let (low, high) = (i64::from(low) * DEGREE, i64::from(high) * DEGREE);
    let found: Vec<u32> = (0..count)
        .filter(|one| (low - step..=high + step).contains(&place(*one)))
        .collect();
    let is_whole =
        found.iter().any(|one| place(*one) < low) && found.iter().any(|one| place(*one) > high);
    is_whole.then_some(found)
}

/// Rows go from south to north, the other way is 0. Columns go from west to east.
const FROM_SOUTH: u8 = 0x40;

/// Regular grid, rows go from north to south and columns from west to east. Those of a
/// message from the south are turned while it is read, nobody else has to know.
///
/// The axes point to the east and to the north, so components of wind need no rotation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LatLonGrid {
    pub rows: u32,
    pub cols: u32,
    /// Code of WMO table 3.2.
    pub earth_shape: u8,
    north: i64,
    west: i64,
    row_step: i64,
    col_step: i64,
    /// How the message had its rows.
    is_from_south: bool,
}

impl LatLonGrid {
    /// Nodes of the whole Earth from the North Pole and from Greenwich, both poles
    /// included.
    pub fn of_earth(rows: u32, cols: u32, earth_shape: u8) -> Self {
        Self {
            rows,
            cols,
            earth_shape,
            north: 90 * DEGREE,
            west: 0,
            row_step: 180 * DEGREE / i64::from(rows.max(2) - 1),
            col_step: CIRCLE / i64::from(cols.max(1)),
            is_from_south: false,
        }
    }

    /// Place of a value, the longitude is from -180 to 180 without the end.
    pub fn location(&self, index: usize) -> Option<LonLat> {
        let index = u32::try_from(index).ok()?;
        let (row, col) = (index / self.cols, index % self.cols);
        if row >= self.rows {
            return None;
        }
        Some(LonLat {
            lon: self.lon(col) as f64 / DEGREE as f64,
            lat: self.lat(row) as f64 / DEGREE as f64,
        })
    }

    fn lat(&self, row: u32) -> i64 {
        self.north - i64::from(row) * self.row_step
    }

    fn lon(&self, col: u32) -> i64 {
        let lon = self.west + i64::from(col) * self.col_step;
        (lon + CIRCLE / 2).rem_euclid(CIRCLE) - CIRCLE / 2
    }

    /// Nodes of an area, its borders included, and one more row of neighbours on every
    /// side. Nothing when the grid does not have all of them.
    pub fn around(&self, area: Area) -> Option<Vec<(u32, LonLat)>> {
        let rows = band(self.rows, self.row_step, area.lat, |row| self.lat(row))?;
        let cols = band(self.cols, self.col_step, area.lon, |col| self.lon(col))?;
        let mut nodes = Vec::new();
        for row in &rows {
            for col in &cols {
                let index = row * self.cols + col;
                nodes.push((index, self.location(usize::try_from(index).ok()?)?));
            }
        }
        Some(nodes)
    }

    fn read(section: &Section3) -> Result<Self, GribError> {
        let payload = &section.payload;
        let GridDefinitionTemplate::_3_0(template) = &payload.template else {
            return Err(unsupported("grid", payload.template_num.0));
        };
        if payload.num_point_list_octets != 0 {
            return Err(GribError::Damaged("a regular grid has a list of points"));
        }
        let (steps, grid) = (&template.lat_lon, &template.lat_lon.grid);
        let is_from_south = match steps.scanning_mode.0 {
            0 => false,
            FROM_SOUTH => true,
            other => return Err(unsupported("scanning mode", other)),
        };
        let (north, south) = if is_from_south {
            (grid.last_point_lat, grid.first_point_lat)
        } else {
            (grid.first_point_lat, grid.last_point_lat)
        };
        if grid.initial_production_domain_basic_angle != 0 {
            let angle = grid.initial_production_domain_basic_angle;
            return Err(unsupported("basic angle", angle));
        }
        let read = Self {
            rows: grid.nj,
            cols: grid.ni,
            earth_shape: template.earth.shape.0,
            north: i64::from(north),
            west: i64::from(grid.first_point_lon),
            row_step: i64::from(steps.j_direction_inc),
            col_step: i64::from(steps.i_direction_inc),
            is_from_south,
        };
        let last = |count: u32, step| i64::from(count).checked_sub(1)?.checked_mul(step);
        let (Some(height), Some(width)) = (
            last(read.rows, read.row_step),
            last(read.cols, read.col_step),
        ) else {
            return Err(GribError::Damaged("the grid is too large"));
        };
        let lowest = read.north - height;
        let is_whole = u64::from(read.rows) * u64::from(read.cols) == u64::from(payload.num_points)
            && payload.num_points > 0
            && read.row_step > 0
            && read.col_step > 0
            && read.north <= 90 * DEGREE
            && lowest >= -90 * DEGREE
            && lowest == i64::from(south)
            && read.west < CIRCLE
            && width < CIRCLE
            && (read.west + width) % CIRCLE == i64::from(grid.last_point_lon);
        if is_whole {
            Ok(read)
        } else {
            Err(GribError::Damaged("the corners do not fit the grid"))
        }
    }
}

/// Triangles that cover the Earth. Only the messages with the coordinates tell where
/// they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellGrid {
    pub cells: u32,
    /// Code of WMO table 3.2.
    pub earth_shape: u8,
    uuid: [u8; 16],
}

impl CellGrid {
    /// Name of this version of the grid.
    pub fn name(&self) -> String {
        let uuid: String = self.uuid.iter().map(|byte| format!("{byte:02x}")).collect();
        format!("{uuid}:{}", self.cells)
    }
}

/// How the nodes of a message are described.
trait Grid: Sized {
    fn read(section: &Section3) -> Result<Self, GribError>;
    fn count(&self) -> u64;

    /// Puts the values of a message into the order of its grid.
    fn arrange(&self, values: Vec<f32>) -> Vec<f32> {
        values
    }
}

impl Grid for LatLonGrid {
    fn read(section: &Section3) -> Result<Self, GribError> {
        LatLonGrid::read(section)
    }

    fn count(&self) -> u64 {
        u64::from(self.rows) * u64::from(self.cols)
    }

    fn arrange(&self, values: Vec<f32>) -> Vec<f32> {
        match usize::try_from(self.cols) {
            // Only whole rows come here.
            Ok(cols) if self.is_from_south && cols > 0 => {
                values.chunks(cols).rev().flatten().copied().collect()
            }
            _ => values,
        }
    }
}

impl Grid for CellGrid {
    fn read(section: &Section3) -> Result<Self, GribError> {
        let payload = &section.payload;
        let GridDefinitionTemplate::_3_101(template) = &payload.template else {
            return Err(unsupported("grid", payload.template_num.0));
        };
        // Vertices and edges of the triangles have the same UUID.
        if template.ref_grid_num != CENTRES {
            return Err(unsupported("place in a cell", template.ref_grid_num));
        }
        if payload.num_points == 0 {
            return Err(GribError::Damaged("the grid is empty"));
        }
        Ok(Self {
            cells: payload.num_points,
            earth_shape: template.earth_shape.0,
            uuid: template.uuid,
        })
    }

    fn count(&self) -> u64 {
        self.cells.into()
    }
}

/// One field of a model on its whole grid.
#[derive(Debug)]
pub struct Field<G = LatLonGrid> {
    /// Number of the centre that made it, 7 is NCEP, 78 is DWD and 98 is ECMWF.
    pub centre: u16,
    pub run: UtcSecond,
    pub start: UtcSecond,
    pub end: UtcSecond,
    pub statistic: Statistic,
    /// The control is 0, a deterministic model has none.
    pub member: Option<u8>,
    pub parameter: Parameter,
    /// Of the values as they were sent.
    pub unit: SourceUnit,
    pub level: Level,
    /// Other side of a layer.
    pub level_to: Option<Level>,
    pub grid: G,
    /// Largest difference from the values before packing.
    pub packing_error: f64,
    /// A missing value is NaN.
    values: Vec<f32>,
}

impl<G> Field<G> {
    /// Value at a place of the grid, `None` when it is missing.
    pub fn value(&self, index: usize) -> Option<f32> {
        self.values
            .get(index)
            .copied()
            .filter(|value| !value.is_nan())
    }
}

/// Splits messages that follow each other without anything in between.
pub fn split_messages(mut bytes: &[u8]) -> Result<Vec<&[u8]>, GribError> {
    let mut messages = Vec::new();
    while !bytes.is_empty() {
        let header: Option<&[u8; 16]> = bytes.first_chunk();
        let Some(header) = header.filter(|header| header.starts_with(MAGIC)) else {
            return Err(GribError::Damaged("it does not start with GRIB"));
        };
        let [_, _, _, _, _, _, _, _, length @ ..] = *header;
        let length = usize::try_from(u64::from_be_bytes(length));
        let length = length.ok().filter(|length| *length >= header.len());
        let Some((message, rest)) = length.and_then(|length| bytes.split_at_checked(length)) else {
            return Err(GribError::Damaged("its length is not the received one"));
        };
        messages.push(message);
        bytes = rest;
    }
    Ok(messages)
}

/// Reads exactly one message on a regular grid, which may hold several fields.
pub fn read_message(bytes: &[u8]) -> Result<Vec<Field>, GribError> {
    read_fields(bytes)
}

/// The same for a message on a grid of triangles.
pub fn read_cells(bytes: &[u8]) -> Result<Vec<Field<CellGrid>>, GribError> {
    read_fields(bytes)
}

fn read_fields<G: Grid>(bytes: &[u8]) -> Result<Vec<Field<G>>, GribError> {
    let header: Option<(&[u8; 16], &[u8])> = bytes.split_first_chunk();
    let Some((header, rest)) = header.filter(|(header, _)| header.starts_with(MAGIC)) else {
        return Err(GribError::Damaged("it does not start with GRIB"));
    };
    let [_, _, _, _, _, _, discipline, edition, length @ ..] = *header;
    if edition != 2 {
        return Err(unsupported("GRIB edition", edition));
    }
    if usize::try_from(u64::from_be_bytes(length)) != Ok(bytes.len()) {
        return Err(GribError::Damaged("its length is not the received one"));
    }
    let Some(mut rest) = rest.strip_suffix(END) else {
        return Err(GribError::Damaged("it does not end with 7777"));
    };

    let mut fields = Vec::new();
    let mut values_left = MAX_VALUES;
    // The last sections of every kind. A new field repeats only those that changed.
    let mut sections: [&[u8]; 8] = [&[]; 8];
    let mut previous = 0;
    while !rest.is_empty() {
        let (number, section) = take_section(&mut rest)?;
        match (previous, number) {
            (0, 1) | (1 | 7, 2) | (1 | 2 | 7, 3) | (3 | 7, 4) | (4, 5) | (5, 6) | (6, 7) => {}
            _ => return Err(GribError::Damaged("its sections are out of order")),
        }
        if let Some(place) = sections.get_mut(usize::from(number)) {
            *place = section;
        }
        previous = number;
        if number == 7 {
            fields.push(read_field(discipline, &sections, &mut values_left)?);
        }
    }
    if previous == 7 {
        Ok(fields)
    } else {
        Err(GribError::Damaged("its last field is not complete"))
    }
}

/// Splits off the number and all bytes of the next section.
fn take_section<'a>(rest: &mut &'a [u8]) -> Result<(u8, &'a [u8]), GribError> {
    let damaged = GribError::Damaged("a section ends outside of it");
    let Some(([a, b, c, d, number], _)) = rest.split_first_chunk() else {
        return Err(damaged);
    };
    let length = u32::from_be_bytes([*a, *b, *c, *d]);
    // Only the values may be empty, when all of them are the same.
    let least = if *number == 7 { 5 } else { 6 };
    let length = usize::try_from(length)
        .ok()
        .filter(|length| *length >= least);
    let Some((section, after)) = length.and_then(|length| rest.split_at_checked(length)) else {
        return Err(damaged);
    };
    *rest = after;
    Ok((*number, section))
}

fn parse<T: TryFromSlice>(section: &[u8]) -> Result<T, GribError> {
    T::try_from_slice(section, &mut 0).map_err(GribError::Damaged)
}

fn read_field<G: Grid>(
    discipline: u8,
    sections: &[&[u8]; 8],
    values_left: &mut usize,
) -> Result<Field<G>, GribError> {
    let [_, identification, _, grid, product, packing, bitmap, data] = *sections;
    let identification = parse::<Section1>(identification)?.payload;
    // 0 is an analysis and 1 the start of a forecast, others are not the time of a run.
    if identification.ref_time_significance.0 > 1 {
        let code = identification.ref_time_significance.0;
        return Err(unsupported("meaning of the reference time", code));
    }
    let run = utc(&identification.ref_time)?;
    let product = Product::read(&parse(product)?)?;
    let lead = &product.time.time;
    let start = run.checked_add(seconds(lead.unit.0, lead.len.into())?)?;
    let (statistic, end) = match product.interval {
        Some(interval) => read_interval(start, interval)?,
        None => (Statistic::Instant, start),
    };
    let parameter = Parameter {
        discipline,
        category: product.parameter.category.0,
        number: product.parameter.num.0,
    };
    let Some(level) = read_level(&product.levels.first_surface)? else {
        return Err(GribError::Damaged("it has no level"));
    };
    let grid = G::read(&parse(grid)?)?;
    let count = usize::try_from(grid.count()).ok();
    let Some((count, left)) =
        count.and_then(|count| Some((count, values_left.checked_sub(count)?)))
    else {
        return Err(GribError::Damaged("it has too many values"));
    };
    *values_left = left;
    let packing: Section5 = parse(packing)?;
    let packing_error = packing_error(&packing)?;
    let values = unpack(count, &packing, [sections[5], bitmap, data])?;
    let values = grid.arrange(values);
    Ok(Field {
        centre: identification.centre_id.0,
        run,
        start,
        end,
        statistic,
        member: product.member,
        parameter,
        unit: parameter
            .unit(identification.centre_id.0, statistic)
            .ok_or(GribError::UnknownParameter(parameter))?,
        level,
        level_to: read_level(&product.levels.second_surface)?,
        grid,
        packing_error,
        values,
    })
}

/// Common parts of the templates of a single forecast and of an ensemble.
struct Product {
    parameter: ProductParam,
    time: ForecastTime,
    levels: Horizontal,
    member: Option<u8>,
    interval: Option<Statistical>,
}

impl Product {
    fn read(section: &Section4) -> Result<Self, GribError> {
        use ProductDefinitionTemplate as Template;

        macro_rules! product {
            ($template:expr, $member:expr, $interval:expr) => {
                Self {
                    parameter: $template.param.clone(),
                    time: $template.forecast_time.clone(),
                    levels: $template.horizontal.clone(),
                    member: $member,
                    interval: $interval,
                }
            };
        }
        let product = match &section.payload.template {
            Template::_4_0(one) => product!(one, None, None),
            Template::_4_8(one) => product!(one, None, Some(one.time_interval.clone())),
            Template::_4_1(one) => {
                product!(one, Some(one.emsemble_forecast.perturbation_num), None)
            }
            Template::_4_11(one) => product!(
                one,
                Some(one.emsemble_forecast.perturbation_num),
                Some(one.time_interval.clone())
            ),
            // Means, quantiles and probabilities of an ensemble are not its members.
            _ => return Err(unsupported("product", section.payload.template_num.0)),
        };
        Ok(product)
    }
}

/// Returns the statistic and the end of its interval.
fn read_interval(
    start: UtcSecond,
    interval: Statistical,
) -> Result<(Statistic, UtcSecond), GribError> {
    let [range] = &interval.time_ranges[..] else {
        return Err(unsupported("number of intervals", interval.num_time_ranges));
    };
    let statistic = match range.statistical_process_type.0 {
        0 => Statistic::Mean,
        1 => Statistic::Sum,
        2 => Statistic::Max,
        3 => Statistic::Min,
        other => return Err(unsupported("statistic", other)),
    };
    let end = utc(&interval.end_of_overall_time_interval)?;
    let length = &range.time_range;
    if start.checked_add(seconds(length.unit.0, length.len.into())?)? != end {
        return Err(GribError::Damaged("the length of its interval is wrong"));
    }
    Ok((statistic, end))
}

fn utc(time: &DateTime) -> Result<UtcSecond, TimeError> {
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
        time.year, time.month, time.day, time.hour, time.minute, time.second
    )
    .parse()
}

/// Length of a time in the units of WMO table 4.4, it is never negative.
fn seconds(unit: u8, count: i64) -> Result<i64, GribError> {
    let unit = match unit {
        0 => 60,
        1 => 3600,
        2 => 86400,
        10 => 3 * 3600,
        11 => 6 * 3600,
        12 => 12 * 3600,
        13 => 1,
        other => return Err(unsupported("unit of time", other)),
    };
    if count < 0 {
        return Err(GribError::Damaged("a time is missing or negative"));
    }
    // 32 bits times a day always fit.
    Ok(count * unit)
}

/// Returns nothing when there is no such surface.
fn read_level(surface: &FixedSurface) -> Result<Option<Level>, GribError> {
    let value = &surface.value;
    let is_known = !value.scale_factor.is_missing() && !value.scaled_value.is_missing();
    let value = f64::from(value.scaled_value) / 10_f64.powi(value.scale_factor.into());
    let level = match surface.surface_type.0 {
        u8::MAX => return Ok(None),
        1 => Level::Surface,
        100 if is_known => Level::Pressure(value),
        103 if is_known => Level::AboveGround(value),
        100 | 103 => return Err(GribError::Damaged("a level has no value")),
        other => Level::Other(other),
    };
    Ok(Some(level))
}

/// Half a step of the packed numbers and half a step of the reference.
fn packing_error(section: &Section5) -> Result<f64, GribError> {
    use DataRepresentationTemplate as Template;

    let (simple, is_constant): (&SimplePacking, bool) = match &section.payload.template {
        Template::_5_0(one) => (&one.simple, one.simple.num_bits == 0),
        Template::_5_42(one) => (&one.simple, one.simple.num_bits == 0),
        Template::_5_2(one) => (&one.simple, false),
        Template::_5_3(one) => (&one.simple, false),
        _ => return Err(unsupported("packing", section.payload.template_num.0)),
    };
    let binary = 2_f32.powi(simple.exp.into());
    let decimal = 10_f32.powi(-i32::from(simple.dec));
    // Otherwise the values would become infinite or lose their digits.
    if !simple.ref_val.is_finite() || !binary.is_normal() || !decimal.is_normal() {
        return Err(GribError::Damaged("its scale is not possible"));
    }
    let size = simple.ref_val.abs();
    let reference = f64::from(size.next_up()) - f64::from(size);
    let step = if is_constant { 0.0 } else { f64::from(binary) };
    Ok((step + reference) / 2.0 * f64::from(decimal))
}

/// Unpacks the sections 5, 6 and 7 into exactly `count` values.
fn unpack(count: usize, packing: &Section5, sections: [&[u8]; 3]) -> Result<Vec<f32>, GribError> {
    // The decoder would allocate this number before it compares it with the grid.
    let encoded = usize::try_from(packing.payload.num_encoded_points);
    if !encoded.is_ok_and(|encoded| encoded <= count) {
        return Err(GribError::Damaged("it has more values than the grid"));
    }
    let [packing, bitmap, data] = sections.map(<[u8]>::to_vec);
    // The decoder checks sizes, but sums of damaged numbers overflow in it and panic.
    let unpacked = catch_unwind(AssertUnwindSafe(|| {
        let decoder = Grib2SubmessageDecoder::new(count, packing, bitmap, data)?;
        let values: Vec<f32> = decoder.dispatch()?.collect();
        Ok::<_, grib::GribError>(values)
    }));
    let Ok(values) = unpacked else {
        return Err(GribError::Damaged("its values cannot be unpacked"));
    };
    let values = values?;
    if values.len() != count {
        return Err(GribError::Damaged("it has fewer values than the grid"));
    }
    if values.iter().any(|value| value.is_infinite()) {
        return Err(GribError::Damaged("a value is not finite"));
    }
    Ok(values)
}
