//! Files of numerical models: where a field lies in them and what it holds.
//!
//! Works on bytes that are already here, the sizes of an index and of a message are limited by
//! whoever receives them.

mod grib;
mod index;

#[cfg(test)]
pub use self::grib::read_message;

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
