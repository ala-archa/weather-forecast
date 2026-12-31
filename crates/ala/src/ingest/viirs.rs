//! Clouds and snow that VIIRS sees from NOAA-20 and NOAA-21, products JRR of version 3.
//!
//! Only for diagnostics, no forecast depends on them. A pixel that is absent or bad says
//! nothing: it is neither a clear sky nor bare land.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::domain::UtcInstant;
use crate::geo::LonLat;

/// The meaning of the codes was checked for it only.
const VERSION: &str = "v3r2";
/// A granule takes about a minute and a half.
const LONGEST_S: i128 = 300;
const KM_PER_DEGREE: f64 = 111.1;
/// No missing value comes near it.
const FILL_TOLERANCE: f64 = 0.5;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ViirsError {
    #[error("{0} is not a name of a known granule")]
    Name(String),
    #[error("version {0} is not known")]
    Version(String),
    #[error("field {0} is absent or has a wrong size")]
    Field(&'static str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Product {
    CloudMask,
    CloudHeight,
    CloudBase,
    CloudPhase,
    SnowCover,
}

/// Field of a file. The file must describe it with the same words.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub name: &'static str,
    pub unit: &'static str,
    /// The mark of an absent value.
    pub fill: f64,
    /// Both ends belong to it.
    pub limits: (f64, f64),
}

const fn real(name: &'static str, unit: &'static str, limits: (f64, f64)) -> Field {
    Field {
        name,
        unit,
        fill: -999.0,
        limits,
    }
}

const fn code(name: &'static str, unit: &'static str, most: f64) -> Field {
    Field {
        name,
        unit,
        fill: -128.0,
        limits: (0.0, most),
    }
}

/// Position of the centre of a pixel, every product has it.
pub const LATITUDE: Field = real("Latitude", "degrees_north", (-90.0, 90.0));
pub const LONGITUDE: Field = real("Longitude", "degrees_east", (-180.0, 180.0));

const MASK: Field = code("CloudMask", "1", 3.0);
const MASK_QUALITY: Field = code("CloudMaskQualFlag", "1", 6.0);
const TOP: Field = real("CldTopHght", "Meter", (-300.0, 20_000.0));
const TOP_QUALITY: Field = code("CloudHgtQF", "1", 4.0);
const TOP_ERROR: Field = real("ZcError", "Meter", (0.0, 10_000.0));
/// Where the cloud really is, the sight along a slope moves it.
const TRUE_LATITUDE: Field = real("Latitude_Pc", "Degree", (-90.0, 90.0));
const TRUE_LONGITUDE: Field = real("Longitude_Pc", "Degree", (-180.0, 180.0));
const BASE: Field = real("CldBaseHght", "Meter", (-300.0, 20_000.0));
const BASE_SUMMARY: Field = code("SummaryQC_Cloud_Base", "1", 3.0);
const BASE_QUALITY: Field = code("CldBaseQF", "1", 6.0);
/// Another top of the same cloud, never a replacement for an absent base.
const ADJUSTED_TOP: Field = real("CldTopHght_Adj", "Meter", (-300.0, 20_000.0));
const PHASE: Field = code("CloudPhase", "1", 5.0);
const PHASE_QUALITY: Field = code("CloudPhaseFlag", "1", 127.0);
const SNOW: Field = code("SnowFraction", "%", 100.0);
const SNOW_QUALITY: Field = code("SnowFractionQuality", "1", 127.0);
const SNOW_MASK: Field = code("SnowMask", "1", 1.0);
const SNOW_MASK_QUALITY: Field = code("SnowMaskQuality", "1", 127.0);

impl Product {
    pub const ALL: [Self; 5] = [
        Self::CloudMask,
        Self::CloudHeight,
        Self::CloudBase,
        Self::CloudPhase,
        Self::SnowCover,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::CloudMask => "CloudMask",
            Self::CloudHeight => "CloudHeight",
            Self::CloudBase => "CloudBase",
            Self::CloudPhase => "CloudPhase",
            Self::SnowCover => "SnowCover",
        }
    }

    /// Directory of the archive of NOAA.
    pub fn directory(self) -> &'static str {
        match self {
            Self::CloudMask => "VIIRS-JRR-CloudMask",
            Self::CloudHeight => "VIIRS-JRR-CloudHeight",
            Self::CloudBase => "VIIRS-JRR-CloudBase",
            Self::CloudPhase => "VIIRS-JRR-CloudPhase",
            Self::SnowCover => "JPSSRR_SnowCover",
        }
    }

    /// Fields that are kept, without the position.
    pub fn fields(self) -> &'static [Field] {
        match self {
            Self::CloudMask => &[MASK, MASK_QUALITY],
            Self::CloudHeight => &[TOP, TOP_QUALITY, TOP_ERROR, TRUE_LATITUDE, TRUE_LONGITUDE],
            Self::CloudBase => &[BASE, BASE_SUMMARY, BASE_QUALITY, ADJUSTED_TOP],
            Self::CloudPhase => &[PHASE, PHASE_QUALITY],
            Self::SnowCover => &[SNOW, SNOW_QUALITY, SNOW_MASK, SNOW_MASK_QUALITY],
        }
    }

    /// Rows and columns of a granule.
    pub fn size(self) -> (usize, usize) {
        match self {
            Self::SnowCover => (1536, 6400),
            _ => (768, 3200),
        }
    }
}

impl fmt::Display for Product {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Satellite {
    Noaa20,
    Noaa21,
}

impl Satellite {
    pub const ALL: [Self; 2] = [Self::Noaa20, Self::Noaa21];

    /// How the names of the files call it.
    fn code(self) -> &'static str {
        match self {
            Self::Noaa20 => "j01",
            Self::Noaa21 => "n21",
        }
    }
}

impl fmt::Display for Satellite {
    /// As the files call it inside.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Noaa20 => "NOAA-20",
            Self::Noaa21 => "NOAA-21",
        })
    }
}

/// What the name of a file tells, like
/// `JRR-CloudMask_v3r2_j01_s202612300728220_e202612300729465_c202612300749020.nc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GranuleName {
    pub product: Product,
    pub satellite: Satellite,
    pub start: UtcInstant,
    /// The time of a single pixel is not known, so the end stands for all of them.
    pub end: UtcInstant,
    pub created: UtcInstant,
}

impl GranuleName {
    /// Of all names of one product of one satellite.
    pub fn beginning(product: Product, satellite: Satellite) -> String {
        format!("JRR-{product}_{VERSION}_{}", satellite.code())
    }
}

impl FromStr for GranuleName {
    type Err = ViirsError;

    fn from_str(text: &str) -> Result<Self, ViirsError> {
        let wrong = || ViirsError::Name(text.to_owned());
        let parts: Vec<&str> = text
            .strip_prefix("JRR-")
            .and_then(|rest| rest.strip_suffix(".nc"))
            .ok_or_else(wrong)?
            .split('_')
            .collect();
        let [product, version, satellite, start, end, created] = parts.as_slice() else {
            return Err(wrong());
        };
        if *version != VERSION {
            return Err(ViirsError::Version((*version).to_owned()));
        }
        let product = Product::ALL.into_iter().find(|one| one.name() == *product);
        let satellite = Satellite::ALL
            .into_iter()
            .find(|one| one.code() == *satellite);
        let time = |part: &str, mark| part.strip_prefix(mark).and_then(tenths);
        let times = (time(start, 's'), time(end, 'e'), time(created, 'c'));
        let (Some(product), Some(satellite), (Some(start), Some(end), Some(created))) =
            (product, satellite, times)
        else {
            return Err(wrong());
        };
        let length = end.nanos_since(start);
        if length <= 0 || length > LONGEST_S * 1_000_000_000 || created < end {
            return Err(wrong());
        }
        Ok(Self {
            product,
            satellite,
            start,
            end,
            created,
        })
    }
}

/// Time like `202612300728220`, the last digit is of tenths of a second.
fn tenths(digits: &str) -> Option<UtcInstant> {
    if digits.len() != 15 || !digits.bytes().all(|one| one.is_ascii_digit()) {
        return None;
    }
    let part = |from: usize, to: usize| digits.get(from..to);
    let text = format!(
        "{}-{}-{}T{}:{}:{}.{}Z",
        part(0, 4)?,
        part(4, 6)?,
        part(6, 8)?,
        part(8, 10)?,
        part(10, 12)?,
        part(12, 14)?,
        part(14, 15)?
    );
    text.parse().ok()
}

/// Piece of the Earth between two meridians and two parallels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl Area {
    fn has(self, place: LonLat) -> bool {
        (self.south..=self.north).contains(&place.lat)
            && (self.west..=self.east).contains(&place.lon)
    }

    fn wider(self, km: f64) -> Self {
        let lat = km / KM_PER_DEGREE;
        let lon = lat / self.north.to_radians().cos();
        Self {
            west: self.west - lon,
            south: self.south - lat,
            east: self.east + lon,
            north: self.north + lat,
        }
    }
}

/// Rows and columns of the pixels that are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub first_row: usize,
    pub first_col: usize,
    pub rows: usize,
    pub cols: usize,
}

impl Place {
    /// A slanted sight moves a high cloud by up to about 30 km, so the pixels are taken
    /// with a margin and are chosen by their true position later.
    pub const MARGIN_KM: f64 = 30.0;

    /// The least rectangle with all pixels near the area. Nothing when no pixel is inside
    /// of the area itself.
    pub fn around(area: Area, lat: &[f32], lon: &[f32], cols: usize) -> Option<Self> {
        let near = area.wider(Self::MARGIN_KM);
        let mut is_seen = false;
        let mut edges: Option<[usize; 4]> = None;
        for (index, (lat, lon)) in lat.iter().zip(lon).enumerate() {
            let Some(place) = position(*lat, *lon) else {
                continue;
            };
            if !near.has(place) {
                continue;
            }
            is_seen |= area.has(place);
            let (row, col) = (index / cols, index % cols);
            let [top, bottom, left, right] = edges.unwrap_or([row, row, col, col]);
            edges = Some([top.min(row), bottom.max(row), left.min(col), right.max(col)]);
        }
        let [top, bottom, left, right] = edges.filter(|_| is_seen)?;
        Some(Self {
            first_row: top,
            first_col: left,
            rows: bottom - top + 1,
            cols: right - left + 1,
        })
    }
}

fn position(lat: f32, lon: f32) -> Option<LonLat> {
    let (lat, lon) = (LATITUDE.value(lat)?, LONGITUDE.value(lon)?);
    Some(LonLat { lon, lat })
}

impl Field {
    /// A value that is really there.
    fn value(&self, raw: f32) -> Option<f64> {
        let raw = f64::from(raw);
        let (least, most) = self.limits;
        let is_there = (raw - self.fill).abs() > FILL_TOLERANCE && (least..=most).contains(&raw);
        is_there.then_some(raw)
    }
}

/// Values of a granule near the area as they are in the file. NaN becomes the mark of an
/// absent value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub place: Place,
    /// By the name of the field, from the first row to the last one.
    pub fields: BTreeMap<String, Vec<f32>>,
}

/// What one product shows inside of the area.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Sight {
    /// All pixels whose centres are in the area.
    pub pixels: usize,
    /// Of them those moved to the true place of the cloud.
    pub corrected: usize,
    /// Those with a good quality only: a class of the mask or of the phase, a height above
    /// the sea in metres or a part of the pixel under snow from 0 to 1.
    pub values: Vec<f64>,
}

impl Window {
    fn field(&self, field: &Field) -> Result<&[f32], ViirsError> {
        let values = self.fields.get(field.name).map(Vec::as_slice);
        values
            .filter(|values| Some(values.len()) == self.place.rows.checked_mul(self.place.cols))
            .ok_or(ViirsError::Field(field.name))
    }

    pub fn sight(&self, product: Product, area: Area) -> Result<Sight, ViirsError> {
        let value = |field: Field| {
            let values = self.field(&field)?;
            Ok(move |index: usize| values.get(index).and_then(|raw| field.value(*raw)))
        };
        let (lat, lon) = (self.field(&LATITUDE)?, self.field(&LONGITUDE)?);
        let (main, quality) = match product {
            Product::CloudMask => (MASK, MASK_QUALITY),
            Product::CloudHeight => (TOP, TOP_QUALITY),
            Product::CloudBase => (BASE, BASE_SUMMARY),
            Product::CloudPhase => (PHASE, PHASE_QUALITY),
            Product::SnowCover => (SNOW, SNOW_QUALITY),
        };
        let (main, quality) = (value(main)?, value(quality)?);
        let moved = match product {
            Product::CloudHeight => Some((value(TRUE_LATITUDE)?, value(TRUE_LONGITUDE)?)),
            _ => None,
        };
        let detail = match product {
            Product::CloudBase => Some(value(BASE_QUALITY)?),
            _ => None,
        };
        let mut sight = Sight::default();
        for (index, (lat, lon)) in lat.iter().zip(lon).enumerate() {
            let truly = moved.as_ref().and_then(|(lat, lon)| {
                Some(LonLat {
                    lat: lat(index)?,
                    lon: lon(index)?,
                })
            });
            let Some(place) = truly.or_else(|| position(*lat, *lon)) else {
                continue;
            };
            if !area.has(place) {
                continue;
            }
            sight.pixels += 1;
            sight.corrected += usize::from(truly.is_some());
            let is_good = quality(index) == Some(0.0)
                && detail.as_ref().is_none_or(|detail| detail(index).is_some());
            sight
                .values
                .extend(main(index).filter(|_| is_good).map(|value| match product {
                    Product::SnowCover => value / 100.0,
                    _ => value,
                }));
        }
        Ok(sight)
    }
}
