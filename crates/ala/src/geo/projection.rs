use std::fmt;
use std::str::FromStr;

use serde::Deserialize;
use thiserror::Error;

/// EPSG codes of the northern zones are this number and that of the zone.
const NORTHERN: u32 = 32_600;
const SOUTHERN: u32 = 32_700;
const ZONES: u32 = 60;
/// How far from its central meridian a zone is used, in degrees. It is wider than the zone
/// itself: an area near its edge has surroundings.
const REACH: f64 = 4.5;
/// The same for the nodes of a model, of which only the distances between them matter. They
/// lie some degrees around the area and need not be in one zone with it.
const MESH_REACH: f64 = 12.0;
const MAX_LATITUDE: f64 = 84.0;
const FALSE_EASTING: f64 = 500_000.0;
const SCALE: f64 = 0.9996;

// WGS84.
const SEMI_MAJOR_AXIS: f64 = 6_378_137.0;
const FLATTENING: f64 = 1.0 / 298.257_223_563;

/// Third flattening and its powers, the small parameter of the series.
const N1: f64 = FLATTENING / (2.0 - FLATTENING);
const N2: f64 = N1 * N1;
const N3: f64 = N2 * N1;
const N4: f64 = N3 * N1;

/// Metres of the projection in one radian of the meridian.
const RADIUS: f64 = SCALE * SEMI_MAJOR_AXIS / (1.0 + N1) * (1.0 + N2 / 4.0 + N4 / 64.0);

// Krueger series up to the fourth order, below a micrometre wherever a zone is used.
const FORWARD: [f64; 4] = [
    N1 / 2.0 - 2.0 / 3.0 * N2 + 5.0 / 16.0 * N3 + 41.0 / 180.0 * N4,
    13.0 / 48.0 * N2 - 3.0 / 5.0 * N3 + 557.0 / 1440.0 * N4,
    61.0 / 240.0 * N3 - 103.0 / 140.0 * N4,
    49_561.0 / 161_280.0 * N4,
];
const INVERSE: [f64; 4] = [
    N1 / 2.0 - 2.0 / 3.0 * N2 + 37.0 / 96.0 * N3 - N4 / 360.0,
    N2 / 48.0 + N3 / 15.0 - 437.0 / 1440.0 * N4,
    17.0 / 480.0 * N3 - 37.0 / 840.0 * N4,
    4397.0 / 161_280.0 * N4,
];
/// Each step of the Newton method doubles the number of correct digits.
const NEWTON_STEPS: usize = 4;

/// Northern zone of UTM on WGS84, the projection of a grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(try_from = "String")]
pub struct Zone(u8);

impl Zone {
    /// Zone of the first area. Files from before there was a choice do not name it.
    pub const DEFAULT: Self = Self(43);

    pub fn from_epsg(code: u32) -> Option<Self> {
        let number = code.checked_sub(NORTHERN)?;
        let number = (1..=ZONES).contains(&number).then_some(number)?;
        u8::try_from(number).ok().map(Self)
    }

    /// The zone that a longitude belongs to. The exceptions of Norway are left out.
    pub fn containing(lon: f64) -> Self {
        let zone = ((lon + 180.0) / 6.0).floor().rem_euclid(f64::from(ZONES));
        Self(zone as u8 + 1)
    }

    pub fn number(self) -> u8 {
        self.0
    }

    pub fn epsg(self) -> u32 {
        NORTHERN + u32::from(self.0)
    }

    fn central_meridian(self) -> f64 {
        f64::from(self.0) * 6.0 - 183.0
    }

    /// Degrees from the central meridian to the east, over the date line as well.
    pub fn from_meridian(self, lon: f64) -> f64 {
        around(lon - self.central_meridian())
    }
}

/// The same angle from -180 to 180 degrees, one that is there already is not changed.
fn around(degrees: f64) -> f64 {
    if degrees > 180.0 {
        degrees - 360.0
    } else if degrees < -180.0 {
        degrees + 360.0
    } else {
        degrees
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ZoneError {
    #[error(
        "{0} is a UTM zone of the southern hemisphere, only EPSG:32601 to EPSG:32660 are possible"
    )]
    Southern(String),
    #[error("{0} is not a UTM zone, it must be one of EPSG:32601 to EPSG:32660")]
    NotUtm(String),
}

impl FromStr for Zone {
    type Err = ZoneError;

    fn from_str(text: &str) -> Result<Self, ZoneError> {
        let code = text
            .strip_prefix("EPSG:")
            .and_then(|code| code.parse().ok());
        match code.and_then(Self::from_epsg) {
            // One zone has only one name, unlike a number with a sign or with zeros.
            Some(zone) if zone.to_string() == text => Ok(zone),
            _ if code.is_some_and(|code| (1..=ZONES).contains(&code.saturating_sub(SOUTHERN))) => {
                Err(ZoneError::Southern(text.to_owned()))
            }
            _ => Err(ZoneError::NotUtm(text.to_owned())),
        }
    }
}

impl TryFrom<String> for Zone {
    type Error = ZoneError;

    fn try_from(text: String) -> Result<Self, ZoneError> {
        text.parse()
    }
}

/// As the settings have it, `EPSG:32643`.
impl fmt::Display for Zone {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EPSG:{}", self.epsg())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum ProjectionError {
    #[error("longitude {lon}, latitude {lat} is outside of the northern UTM zone {}", zone.0)]
    OutsideZone { lon: f64, lat: f64, zone: Zone },
    #[error("easting {east}, northing {north} is outside of the northern UTM zone {}", zone.0)]
    NotInZone { east: f64, north: f64, zone: Zone },
}

/// Point on WGS84 in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

/// Point of a zone in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Utm {
    pub zone: Zone,
    pub east: f64,
    pub north: f64,
}

fn eccentricity() -> f64 {
    (FLATTENING * (2.0 - FLATTENING)).sqrt()
}

impl LonLat {
    /// The same point in metres of a zone.
    pub fn in_zone(self, zone: Zone) -> Result<Utm, ProjectionError> {
        self.project(zone, (REACH, 0.0))
    }

    /// The same for a node of a model, also far from the zone and south of the equator.
    pub(super) fn in_mesh(self, zone: Zone) -> Result<Utm, ProjectionError> {
        self.project(zone, (MESH_REACH, -MAX_LATITUDE))
    }

    fn project(self, zone: Zone, (reach, south): (f64, f64)) -> Result<Utm, ProjectionError> {
        let Self { lon, lat } = self;
        let from_meridian = zone.from_meridian(lon);
        // Written so that NaN is refused as well.
        let is_near = from_meridian.abs() <= reach && (south..=MAX_LATITUDE).contains(&lat);
        if !is_near {
            return Err(ProjectionError::OutsideZone { lon, lat, zone });
        }
        let e = eccentricity();
        let (sin_lon, cos_lon) = from_meridian.to_radians().sin_cos();
        let sin_lat = lat.to_radians().sin();
        // Tangent of the conformal latitude.
        let tan = (sin_lat.atanh() - e * (e * sin_lat).atanh()).sinh();
        let xi = tan.atan2(cos_lon);
        let eta = (sin_lon / tan.hypot(cos_lon)).asinh();
        let (mut north, mut east) = (xi, eta);
        for (order, factor) in (1..).zip(FORWARD) {
            let double = 2.0 * f64::from(order);
            north += factor * (double * xi).sin() * (double * eta).cosh();
            east += factor * (double * xi).cos() * (double * eta).sinh();
        }
        Ok(Utm {
            zone,
            east: FALSE_EASTING + RADIUS * east,
            north: RADIUS * north,
        })
    }
}

impl TryFrom<Utm> for LonLat {
    type Error = ProjectionError;

    fn try_from(point: Utm) -> Result<Self, ProjectionError> {
        let Utm { zone, east, north } = point;
        // Nothing is wider than at the equator nor longer than to the last parallel.
        if !(-2_000.0..=1_002_000.0).contains(&east) || !(0.0..=9_350_000.0).contains(&north) {
            return Err(ProjectionError::NotInZone { east, north, zone });
        }
        let e = eccentricity();
        let (y, x) = (north / RADIUS, (east - FALSE_EASTING) / RADIUS);
        let (mut xi, mut eta) = (y, x);
        for (order, factor) in (1..).zip(INVERSE) {
            let double = 2.0 * f64::from(order);
            xi -= factor * (double * y).sin() * (double * x).cosh();
            eta -= factor * (double * y).cos() * (double * x).sinh();
        }
        let conformal = xi.sin() / eta.sinh().hypot(xi.cos());
        // Back from the conformal latitude to the geographic one.
        let mut tan = conformal;
        for _ in 0..NEWTON_STEPS {
            let secant = tan.hypot(1.0);
            let sigma = (e * (e * tan / secant).atanh()).sinh();
            let reached = tan * sigma.hypot(1.0) - sigma * secant;
            let slope = (1.0 - e * e) * secant / (1.0 + (1.0 - e * e) * tan * tan);
            tan += (conformal - reached) / (reached.hypot(1.0) * slope);
        }
        Ok(Self {
            lon: around(zone.central_meridian() + eta.sinh().atan2(xi.cos()).to_degrees()),
            lat: tan.atan().to_degrees(),
        })
    }
}
