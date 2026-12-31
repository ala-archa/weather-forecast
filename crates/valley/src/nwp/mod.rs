//! Files of numerical models: where a field lies in them and what it holds.
//!
//! Decoding works on bytes that are already here, the sizes of an index and of a message are limited by
//! whoever receives them.

mod grib;
pub mod icon;
mod index;
mod load;
pub mod open_meteo;
mod product;

#[cfg(test)]
pub use self::grib::read_message;
#[cfg(test)]
pub(crate) use self::load::tests as emulator;
pub use self::load::{Cost, FieldError, LeftOut, LoadError, Loader, Now, Plan, Report};
#[cfg(test)]
pub use self::product::Product;
pub use self::product::{LAST_LEAD_H, all as products, product};

use std::sync::Arc;

use ala::store::Channel;

use crate::download::Provider;

/// Requests at once and starts per second that a provider allows.
pub fn limits(provider: &str) -> (usize, u32) {
    match provider {
        DWD => (icon::IN_FLIGHT, icon::STARTS_PER_SECOND),
        OPEN_METEO => (open_meteo::IN_FLIGHT, open_meteo::STARTS_PER_SECOND),
        _ => (load::IN_FLIGHT, load::STARTS_PER_SECOND),
    }
}

/// Keeps the limits of a provider. All its sources have to share one.
pub fn provider(name: &str) -> Arc<Provider> {
    let (in_flight, starts_per_second) = limits(name);
    Arc::new(Provider::new(
        name,
        Channel::Nwp,
        in_flight,
        starts_per_second,
    ))
}

pub const DWD: &str = "dwd";
pub const OPEN_METEO: &str = "open_meteo";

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
