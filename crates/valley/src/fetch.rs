//! Loads one run of a model or new satellite pictures by hand, while the server is stopped.

use std::error::Error;
use std::ffi::OsStr;
use std::process::ExitCode;
use std::sync::Arc;

use tokio::runtime;
use url::Url;

use ala::config::{ConfigError, Loaded, ValleySettings};
use ala::domain::{Origin, UtcSecond};
use ala::node::{Node, SharedClock};
use ala::store::{Catalog, Limits, Scenes, SnapshotStore, Traffic};
use ala::wire::Moment;

use crate::download::{Downloader, Route};
use crate::nwp::{
    DWD, LAST_LEAD_H, Loader, Now, OPEN_METEO, Report, icon, open_meteo, product, products,
    provider as provider_of,
};
use crate::satellite::{self, viirs};

/// Kept for indexes and repeated requests, less when the whole budget is small.
const SERVICE_BYTES: u64 = 2_500_000_000;
const BITS_PER_MBIT: u32 = 1_000_000;
/// A broken file repeats the same words for all its fields.
const SHOWN_FAILURES: usize = 20;

pub fn fetch(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    source: &OsStr,
    run: &OsStr,
) -> ExitCode {
    let loaded = config.map_err(Into::into).and_then(|config| {
        if source == satellite::SOURCE {
            return load_scenes(&config, run);
        }
        if source == viirs::SOURCE {
            return load_granules(&config, run);
        }
        let report = load(&config, source, run)?;
        tell(&report);
        Ok(report.is_complete())
    });
    match loaded {
        Ok(is_complete) => {
            if is_complete {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            }
        }
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

fn load(
    config: &Loaded<ValleySettings>,
    source: &OsStr,
    run: &OsStr,
) -> Result<Report, Box<dyn Error>> {
    let source = source.to_str().unwrap_or_default();
    let product = product(source);
    if product.is_none() && ![icon::SOURCE, open_meteo::SOURCE].contains(&source) {
        let known = products().map(|one| one.source).join(", ");
        let known = format!("{known}, {}, {}", icon::SOURCE, open_meteo::SOURCE);
        let known = format!("{known}, {} and {}", satellite::SOURCE, viirs::SOURCE);
        return Err(format!("only the sources {known} are known yet").into());
    }
    let run = time(run)?;
    let (_node, downloader, now) = start(config)?;
    let route = |provider: &str, base: &str| {
        Ok::<_, url::ParseError>(Route {
            downloader,
            provider: provider_of(provider),
            base: Url::parse(base)?,
        })
    };
    let (root, mode) = (&config.node.root, config.node.mode);
    let store = SnapshotStore::open(root, mode)?;
    let catalog = Catalog::open(root, mode)?;
    let runtime = runtime::Builder::new_multi_thread().enable_all().build()?;
    let (report, spent) = if let Some(product) = product {
        let route = route(product.provider, product.bases[0])?;
        let loader = Loader::new(route, product, LAST_LEAD_H, store, catalog, now)?;
        let loader = Arc::new(loader);
        let report = runtime.block_on(loader.load(run));
        let spent = loader.spent().map_err(|error| error.to_string());
        (report.map_err(Into::into), spent)
    } else if source == icon::SOURCE {
        let route = route(DWD, icon::HOST)?;
        let loader = Arc::new(icon::loader(route, store, catalog, now)?);
        let report = runtime.block_on(icon::load(&loader, run));
        let spent = loader.spent().map_err(|error| error.to_string());
        (report.map_err(Into::into), spent)
    } else {
        let route = route(OPEN_METEO, open_meteo::URL)?;
        let loader = open_meteo::Loader::new(route, source.parse()?, store, catalog, now);
        let report = runtime.block_on(loader.load(run));
        let spent = loader.spent().map_err(|error| error.to_string());
        (report.map_err(Into::into), spent)
    };
    match spent {
        Ok(spent) => println!("{spent} bytes of the models in the last 24 hours"),
        Err(error) => eprintln!("valley: traffic is not known: {error}"),
    }
    report
}

/// Lets a host be asked again after it has refused access, when the reason is known and
/// gone. The server must be stopped.
pub fn allow(config: Result<Loaded<ValleySettings>, ConfigError>, host: &OsStr) -> ExitCode {
    let allowed = config.map_err(Into::into).and_then(|config| {
        let host = host.to_str().ok_or("the host is not a text")?;
        let (_node, downloader, _) = start(&config)?;
        let mut traffic = downloader.traffic();
        let refusal = traffic.refusal(host)?;
        let refusal = refusal.ok_or_else(|| format!("{host} has refused nothing"))?;
        traffic.allow(host)?;
        Ok::<_, Box<dyn Error>>(refusal)
    });
    match allowed {
        Ok(refusal) => {
            println!(
                "{} is asked again, it has answered with {} at {}",
                refusal.host, refusal.status, refusal.since
            );
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

pub fn time(text: &OsStr) -> Result<UtcSecond, Box<dyn Error>> {
    Ok(text.to_str().ok_or("the time is not a text")?.parse()?)
}

/// The way to the external sources and the clock that it goes by. The node keeps the
/// server from starting meanwhile.
pub fn start(
    config: &Loaded<ValleySettings>,
) -> Result<(Node, Arc<Downloader>, Now), Box<dyn Error>> {
    let mode = config.node.mode;
    if !mode.accepts(Origin::Live) {
        return Err(format!("{mode} mode does not accept real data").into());
    }
    let node = Node::start("valley", config)?;
    let (downloader, now) = open(config)?;
    Ok((node, downloader, now))
}

/// Opens the common budget of all external sources. Only the owner of the node may do it.
pub fn open(config: &Loaded<ValleySettings>) -> Result<(Arc<Downloader>, Now), Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let now: Now = Arc::new(move || match clock.moment() {
        Ok(Moment::Trusted(now)) => Some(now),
        _ => None,
    });
    let network = &config.node.network;
    let limits = Limits {
        all: network.quota_bytes_24h,
        nwp: network.nwp_bytes_24h,
        service: SERVICE_BYTES.min(network.nwp_bytes_24h / 4),
    };
    let traffic = Traffic::open(
        &config.node.root,
        limits,
        now().ok_or("the time is not known")?,
    )?;
    let shared = Arc::clone(&now);
    let downloader = Downloader::new(
        traffic,
        network.all_mbit_s.saturating_mul(BITS_PER_MBIT),
        network.nwp_mbit_s.saturating_mul(BITS_PER_MBIT),
        move || shared(),
    )?;
    Ok((Arc::new(downloader), now))
}

/// Tells whether everything has come.
fn load_scenes(config: &Loaded<ValleySettings>, since: &OsStr) -> Result<bool, Box<dyn Error>> {
    let since = time(since)?;
    let (_node, downloader, now) = start(config)?;
    let (root, mode) = (&config.node.root, config.node.mode);
    let places = (
        Url::parse(satellite::SEARCH)?,
        Url::parse(satellite::FILES)?,
    );
    let mut loader = satellite::Loader::new(
        downloader,
        places,
        config.project.area.grid(),
        SnapshotStore::open(root, mode)?,
        Scenes::open(root, mode)?,
        now,
    );
    let runtime = runtime::Builder::new_multi_thread().enable_all().build()?;
    let report = runtime.block_on(loader.load(since));
    match loader.spent() {
        Ok(spent) => println!("{spent} bytes of all sources in the last 24 hours"),
        Err(error) => eprintln!("valley: traffic is not known: {error}"),
    }
    Ok(tell_pictures(&report?, loader.describe(since)?))
}

/// Tells whether everything has come.
fn load_granules(config: &Loaded<ValleySettings>, since: &OsStr) -> Result<bool, Box<dyn Error>> {
    let since = time(since)?;
    let (_node, downloader, now) = start(config)?;
    let (root, mode) = (&config.node.root, config.node.mode);
    let [first, second] = viirs::ARCHIVES;
    let mut loader = viirs::Loader::new(
        downloader,
        (
            Url::parse(viirs::PASSES)?,
            [Url::parse(first)?, Url::parse(second)?],
        ),
        (
            config.project.area.grid(),
            config.project.station.location(),
        ),
        (SnapshotStore::open(root, mode)?, Scenes::open(root, mode)?),
        now,
    )?;
    let runtime = runtime::Builder::new_multi_thread().enable_all().build()?;
    let report = runtime.block_on(loader.load(since));
    match loader.spent() {
        Ok(spent) => println!("{spent} bytes of all sources in the last 24 hours"),
        Err(error) => eprintln!("valley: traffic is not known: {error}"),
    }
    Ok(tell_pictures(&report?, loader.describe(since)?))
}

/// Returns whether everything has come.
fn tell_pictures(report: &satellite::Report, lines: Vec<String>) -> bool {
    println!(
        "{} new pictures, {} known before, {} new ones rejected",
        report.new, report.known, report.rejected
    );
    for (name, reason) in &report.failures {
        eprintln!("{name}: {reason}");
    }
    for name in &report.absent {
        println!("{name}: the source has none");
    }
    for line in lines {
        println!("{line}");
    }
    report.failures.is_empty() && report.rejected == 0
}

fn tell(report: &Report) {
    println!(
        "{} new fields, {} known before, {} received ones rejected",
        report.new, report.known, report.rejected
    );
    for one in report.failures.iter().take(SHOWN_FAILURES) {
        eprintln!("+{} h {}: {}", one.lead_h, one.field, one.reason);
    }
    let hidden = report.failures.len().saturating_sub(SHOWN_FAILURES);
    if hidden > 0 {
        eprintln!("and {hidden} more failures");
    }
    for (member, lead_h) in &report.unpublished_from {
        let whose = member.map_or(String::new(), |member| format!(" of member {member}"));
        eprintln!("nothing{whose} is published from +{lead_h} h on yet");
    }
    if let Some(error) = &report.stopped {
        eprintln!("stopped: {error}");
    }
}
