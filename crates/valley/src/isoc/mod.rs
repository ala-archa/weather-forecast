//! The ISOC network of stations around the area.

mod grafana;
mod poll;
#[cfg(test)]
mod tests;

use std::error::Error;
use std::ffi::OsStr;
use std::process::ExitCode;

use tokio::runtime;

use ala::config::{ConfigError, Loaded, ValleySettings};
use ala::domain::{Origin, UtcHour, UtcSecond};
pub use ala::ingest::isoc::ISOC;
use ala::ingest::isoc::{STREAMS, density};
use ala::node::Node;
use ala::store::{KnownSample, KnownSeries, SnapshotStore, StationWindow, Stations};

use self::poll::{HOST, Poller, Report};
use crate::fetch::downloader;

/// Shown after a poll without a given time.
const SHOWN_S: i64 = 24 * 3600;
const NANOS_PER_MINUTE: f64 = 60e9;

/// Polls the network once or loads a given time, while the server is stopped.
pub fn fetch(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    window: Option<(&OsStr, &OsStr)>,
) -> ExitCode {
    let fetched = config
        .map_err(Into::into)
        .and_then(|config| run(&config, window));
    match fetched {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    config: &Loaded<ValleySettings>,
    window: Option<(&OsStr, &OsStr)>,
) -> Result<bool, Box<dyn Error>> {
    let window = window
        .map(|(from, to)| Ok::<_, Box<dyn Error>>((time(from)?, time(to)?)))
        .transpose()?;
    let mode = config.node.mode;
    if !mode.accepts(Origin::Live) {
        return Err(format!("{mode} mode does not accept real data").into());
    }
    let mut node = Node::start("valley", config)?;
    let (downloader, now) = downloader(config, &mut node)?;
    let root = &config.node.root;
    let mut poller = Poller::new(
        downloader,
        HOST,
        SnapshotStore::open(root, mode)?,
        Stations::open(root, mode)?,
        now,
    )?;
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let (report, shown) = match window {
        Some(window) => (runtime.block_on(poller.load(window)), window),
        None => {
            let report = runtime.block_on(poller.poll());
            let now = node.now()?.second();
            (report, (now.checked_add(-SHOWN_S)?, now))
        }
    };
    tell(&report);
    for line in summary(&poller.loaded(shown)?, shown) {
        println!("{line}");
    }
    Ok(report.is_complete())
}

fn time(text: &OsStr) -> Result<UtcSecond, Box<dyn Error>> {
    Ok(text.to_str().ok_or("a time is not a text")?.parse()?)
}

fn tell(report: &Report) {
    let taken = report.taken;
    println!(
        "{} new measurements, {} corrected, {} withdrawn, {} known before",
        taken.new, taken.revised, taken.withdrawn, taken.known
    );
    for one in &report.failures {
        let (from, to) = one.window;
        eprintln!("{} from {from} to {to}: {}", one.channel, one.reason);
    }
    if report.waiting > 0 {
        eprintln!("{} windows of the past are left", report.waiting);
    }
    if let Some(error) = &report.stopped {
        eprintln!("stopped: {error}");
    }
}

/// Tells how dense every series is, first the approved ones, silent or not, then those
/// that nobody has approved. No values, only their numbers.
fn summary(known: &KnownSeries, window: StationWindow) -> Vec<String> {
    let mut lines = Vec::new();
    // Hours of the clock, the first and the last one may be incomplete.
    let end = window.1.checked_add(-1).unwrap_or(window.1);
    let hours = UtcHour::floor(end).hours_since(UtcHour::floor(window.0)) + 1;
    for stream in STREAMS.iter().filter(|one| one.period.touches(window)) {
        let name = format!(
            "{} {} {} {}",
            stream.site.name, stream.channel, stream.host, stream.field
        );
        let samples = known.iter().find(|(series, _)| stream.is(series));
        let Some((_, samples)) = samples else {
            lines.push(format!("{name}: silent"));
            continue;
        };
        let found = density(samples);
        let read = |one: &KnownSample| stream.quantity.read(one.sample.value);
        let good = samples.iter().filter(|one| read(one).usable().is_some());
        let last = samples.last().map(|one| one.sample.observed_at);
        lines.push(format!(
            "{name}: {} samples, {} without repeats, {} impossible, {} of {} hours, \
             longest pause {}, last {}",
            found.samples,
            found.without_repeats,
            found.samples - good.count(),
            found.hours,
            hours,
            found
                .longest_pause_ns
                .map_or("unknown".to_owned(), |pause| {
                    format!("{:.1} min", pause as f64 / NANOS_PER_MINUTE)
                }),
            last.map_or("unknown".to_owned(), |last| last.second().to_string()),
        ));
    }
    let foreign = known
        .iter()
        .filter(|(series, _)| !STREAMS.iter().any(|stream| stream.is(series)));
    for (series, samples) in foreign {
        lines.push(format!(
            "{} {} {} {} {}: not approved, {} samples are kept apart",
            series.station,
            series.channel,
            series.host,
            series.device,
            series.field,
            samples.len()
        ));
    }
    lines
}
