//! The projection of version 0.7.0, word for word. What is calculated for the first area must
//! not change by a single bit.

use thiserror::Error;

/// Code of the projection of [`Utm43`].
pub const EPSG: u32 = 32643;

const CENTRAL_MERIDIAN: f64 = 75.0;
const HALF_WIDTH: f64 = 3.0;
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

// Krueger series up to the fourth order, below a micrometre inside of the zone.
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

#[derive(Debug, Clone, Copy, PartialEq, Error)]
pub enum ProjectionError {
    #[error("longitude {lon}, latitude {lat} is outside of the northern UTM zone 43")]
    OutsideZone { lon: f64, lat: f64 },
    #[error("easting {east}, northing {north} is outside of the northern UTM zone 43")]
    NotInZone { east: f64, north: f64 },
}

/// Point on WGS84 in degrees.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

/// Point in EPSG:32643 in metres.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Utm43 {
    pub east: f64,
    pub north: f64,
}

fn eccentricity() -> f64 {
    (FLATTENING * (2.0 - FLATTENING)).sqrt()
}

impl TryFrom<LonLat> for Utm43 {
    type Error = ProjectionError;

    fn try_from(point: LonLat) -> Result<Self, ProjectionError> {
        let LonLat { lon, lat } = point;
        // Written so that NaN is refused as well.
        let in_zone =
            (lon - CENTRAL_MERIDIAN).abs() <= HALF_WIDTH && (0.0..=MAX_LATITUDE).contains(&lat);
        if !in_zone {
            return Err(ProjectionError::OutsideZone { lon, lat });
        }
        let e = eccentricity();
        let (sin_lon, cos_lon) = (lon - CENTRAL_MERIDIAN).to_radians().sin_cos();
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
        Ok(Self {
            east: FALSE_EASTING + RADIUS * east,
            north: RADIUS * north,
        })
    }
}

impl TryFrom<Utm43> for LonLat {
    type Error = ProjectionError;

    fn try_from(point: Utm43) -> Result<Self, ProjectionError> {
        let Utm43 { east, north } = point;
        // The zone is never wider than at the equator nor longer than to its last parallel.
        if !(166_000.0..=834_000.0).contains(&east) || !(0.0..=9_330_000.0).contains(&north) {
            return Err(ProjectionError::NotInZone { east, north });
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
            lon: CENTRAL_MERIDIAN + eta.sinh().atan2(xi.cos()).to_degrees(),
            lat: tan.atan().to_degrees(),
        })
    }
}
