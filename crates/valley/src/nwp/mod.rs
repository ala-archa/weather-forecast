//! Files of numerical models: where a field lies in them and what it holds.
//!
//! Decoding works on bytes that are already here, the sizes of an index and of a message are limited by
//! whoever receives them.

mod gfs;
mod grib;
pub mod icon;
mod index;
mod load;
pub mod open_meteo;

pub use self::gfs::{HOST, LAST_LEAD_H, SOURCE};
#[cfg(test)]
pub use self::grib::read_message;
pub use self::load::{Loader, Now, Report};

#[cfg(test)]
mod tests;

/// What a value says about the time between the start and the end of its period.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Statistic {
    /// The start and the end are the same moment.
    Instant,
    Sum,
    Mean,
    Max,
    Min,
}
