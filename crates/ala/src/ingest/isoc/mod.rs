//! Stations of the ISOC network: which of their series may be used and how.

mod label;
mod series;
mod streams;

pub use self::label::{NoLabel, StationLabel, station_label};
pub use self::series::{Density, density, without_repeats};
pub use self::streams::{
    ADYGENE, BAITIK, BIG_ALA_ARCHA, GOLUBIN, ISOC, Quantity, STREAMS, Site, Stream, StreamPeriod,
    TATYR,
};
