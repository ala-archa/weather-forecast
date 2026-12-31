use super::LonLat;
use crate::domain::UtcInstant;

/// 2000-01-01T12:00:00Z.
const EPOCH_S: f64 = 946_728_000.0;

/// Where the sun stands, without the bending of light near the horizon.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Sun {
    /// Of the middle of the disc above the level horizon, negative at night.
    pub elevation_deg: f64,
    /// Clockwise from the true north.
    pub bearing_deg: f64,
}

impl Sun {
    /// Short formulas of the Astronomical Almanac, good to some hundredths of a degree
    /// from 1950 to 2050.
    pub fn at(time: UtcInstant, place: LonLat) -> Self {
        let seconds = time.second().unix() as f64 - EPOCH_S;
        let days = seconds / 86_400.0;
        let anomaly = (357.528 + 0.985_600_3 * days).to_radians();
        let longitude = 280.460
            + 0.985_647_4 * days
            + 1.915 * anomaly.sin()
            + 0.020 * (2.0 * anomaly).sin();
        let longitude = longitude.to_radians();
        let tilt = (23.439 - 4e-7 * days).to_radians();
        let ascension = (tilt.cos() * longitude.sin()).atan2(longitude.cos());
        let declination = (tilt.sin() * longitude.sin()).asin();
        // The turn of the Earth, in degrees.
        let turn = 280.460_618_37 + 360.985_647_366_29 * days + place.lon;
        let hour = turn.to_radians() - ascension;
        let lat = place.lat.to_radians();
        let up = lat.sin() * declination.sin() + lat.cos() * declination.cos() * hour.cos();
        let east = -declination.cos() * hour.sin();
        let north = lat.cos() * declination.sin() - lat.sin() * declination.cos() * hour.cos();
        Self {
            elevation_deg: up.clamp(-1.0, 1.0).asin().to_degrees(),
            bearing_deg: east.atan2(north).to_degrees().rem_euclid(360.0),
        }
    }
}
