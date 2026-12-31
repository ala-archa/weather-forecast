//! Stations of the ISOC network: which of their series may be used and how.

mod label;
mod series;
mod streams;
mod wind;

pub use self::label::{Between, NoLabel, StationLabel, between, between_window, station_label};
pub use self::series::{Density, density, without_repeats};
pub use self::streams::{
    ADYGENE, BAITIK, BIG_ALA_ARCHA, GOLUBIN, ISOC, Quantity, STREAMS, Site, Stream, StreamPeriod,
    TATYR,
};
pub use self::wind::{WindHour, strongest_gust, wind_hour, wind_window};
