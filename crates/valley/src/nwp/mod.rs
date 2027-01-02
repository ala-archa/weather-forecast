//! Files of numerical models: where a field lies in them and what it holds.
//!
//! Decoding works on bytes that are already here, the sizes of an index and of a message are limited by
//! whoever receives them.

mod grib;
pub mod icon;
mod index;
mod load;
mod om;
pub mod open_meteo;
mod product;

pub use self::grib::Area;
#[cfg(test)]
pub use self::grib::read_message;
#[cfg(test)]
pub(crate) use self::load::tests as emulator;
pub use self::load::{Cost, FieldError, LeftOut, LoadError, Loader, Now, Plan, Report};
pub use self::product::Product;
pub use self::product::{LAST_LEAD_H, all as products, product};

use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

use url::Url;

use ala::config::{Mirrors, ValleySources};
use ala::store::{Catalog, Channel, SnapshotStore};

use self::open_meteo::storage;
use self::product::Members;
use crate::download::{Downloader, Provider, Route};

/// Addresses with the files of a product, the first one is asked first.
fn bases(mirrors: &Mirrors, product: &Product) -> Vec<String> {
    let named = match (product.provider, product.members) {
        (ECMWF, _) => &mirrors.ecmwf,
        (_, Members::None) => &mirrors.gfs,
        _ => &mirrors.gefs,
    };
    named_or(named, product.bases)
}

/// The same for ICON.
pub fn icon_bases(mirrors: &Mirrors) -> Vec<String> {
    named_or(&mirrors.dwd, &[icon::HOST])
}

fn named_or(named: &Option<Vec<String>>, built_in: &[&str]) -> Vec<String> {
    let built_in = || built_in.iter().map(|one| (*one).to_owned()).collect();
    named.clone().unwrap_or_else(built_in)
}

/// Loaders of a product in the order of the attempts: the service with the windows, when
/// it is switched on, and then every host that has the whole files.
pub fn loaders(
    sources: &ValleySources,
    (product, area): (&'static Product, Area),
    (downloader, files): (&Arc<Downloader>, &Arc<Provider>),
    open: impl Fn() -> Result<(SnapshotStore, Catalog), Box<dyn Error>>,
    now: &Now,
) -> Result<Vec<Arc<Loader>>, Box<dyn Error>> {
    let load = |provider: Arc<Provider>, base: &str| {
        let route = Route {
            downloader: Arc::clone(downloader),
            provider,
            base: Url::parse(base)?,
        };
        let (store, catalog) = open()?;
        let now = Arc::clone(now);
        let loader = Loader::new(route, (product, area), LAST_LEAD_H, store, catalog, now)?;
        Ok::<_, Box<dyn Error>>(if sources.ensemble_wind {
            loader
        } else {
            loader.without_wind()
        })
    };
    let mut hosts = Vec::new();
    if let (true, Some(window)) = (sources.gfs_window, &product.window) {
        hosts.push(load(provider(NOMADS), window.url)?.by_window());
    }
    for base in bases(&sources.mirrors, product) {
        hosts.push(load(Arc::clone(files), &base)?);
    }
    Ok(hosts.into_iter().map(Arc::new).collect())
}

/// Requests at once and starts per second that a provider allows.
pub fn limits(provider: &str) -> (usize, u32) {
    match provider {
        DWD => (icon::IN_FLIGHT, icon::STARTS_PER_SECOND),
        OPEN_METEO => (open_meteo::IN_FLIGHT, open_meteo::STARTS_PER_SECOND),
        OPEN_METEO_STORAGE => (storage::IN_FLIGHT, storage::STARTS_PER_SECOND),
        _ => (load::IN_FLIGHT, load::STARTS_PER_SECOND),
    }
}

/// Keeps the limits of a provider. All its sources have to share one.
pub fn provider(name: &str) -> Arc<Provider> {
    if name == NOMADS {
        return Arc::new(Provider::patient(name, Channel::Nwp, NOMADS_PAUSE));
    }
    let (in_flight, starts_per_second) = limits(name);
    Arc::new(Provider::new(
        name,
        Channel::Nwp,
        in_flight,
        starts_per_second,
    ))
}

pub const DWD: &str = "dwd";
const ECMWF: &str = "ecmwf";
/// The service of NOAA that cuts the files to an area. It is not that of their copies, so
/// its limits, its refusals and its bytes are counted apart.
pub const NOMADS: &str = "nomads";
/// It blocks those who ask too often.
const NOMADS_PAUSE: Duration = Duration::from_secs(10);
pub const OPEN_METEO: &str = "open_meteo";
/// Its files at AWS. A pause that one of the two asks for does not concern the other.
pub const OPEN_METEO_STORAGE: &str = "open_meteo_storage";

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
