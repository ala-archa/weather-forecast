//! Loading from external sources by the running server.
//!
//! It has a thread of its own: neither the hours nor the forecast nor the delivery wait
//! for it. Every provider goes its own way there, so one that does not answer delays no
//! other. What has come is ready only when it is kept, never in a closed hour.

mod models;
#[cfg(test)]
mod tests;

use std::error::Error;
use std::fmt;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use tokio::runtime;
use tokio::task::{JoinSet, LocalSet};
use tokio::time;
use url::Url;

use ala::config::{Loaded, ValleySettings};
use ala::domain::Origin;
use ala::node::{SharedClock, log};
use ala::store::{Scenes, SnapshotStore, Stations};

use crate::fetch::open;
use crate::nwp::Now;
use crate::stations::{Network, PollError, Poller};
use crate::{isoc, satellite, wis2};

const NAME: &str = "loading";
/// How soon a run that is due or a clock that is trusted again is noticed.
const LOOK_PERIOD: Duration = Duration::from_secs(30);
/// Pictures taken so long ago are looked for. Two passes of every satellite, a picture may
/// come or be processed anew days later.
const PICTURES_S: i64 = 10 * 24 * 3600;

/// Starts the thread, unless every source is switched off.
pub fn start(config: &Loaded<ValleySettings>) -> Result<(), Box<dyn Error>> {
    let sources = &config.node.sources;
    let has_models = !models::switched_on(sources).is_empty();
    if !has_models && !sources.isoc && !sources.wis2 && !sources.sentinel2 {
        return Ok(());
    }
    if !config.node.mode.accepts(Origin::Live) {
        return Err("the sources are real, switch them off in this mode".into());
    }
    let clock = SharedClock::open(config)?;
    let config = config.clone();
    thread::Builder::new()
        .name(NAME.to_owned())
        .spawn(move || {
            // The hours do not begin without it either.
            while clock.trusted().is_none() {
                thread::sleep(LOOK_PERIOD);
            }
            if let Err(error) = work(&config) {
                log(NAME, format_args!("nothing is loaded: {error}"));
            }
        })?;
    Ok(())
}

/// Opens everything that is switched on and polls it as long as the server works.
fn work(config: &Loaded<ValleySettings>) -> Result<(), Box<dyn Error>> {
    let sources = &config.node.sources;
    let models = models::switched_on(sources);
    let (root, mode) = (&config.node.root, config.node.mode);
    let (downloader, now) = open(config)?;
    let lanes = models::lanes(config, &models, &downloader, &now)?;
    let minutes = |count: u32| Duration::from_secs(60 * u64::from(count));
    let stations = || {
        let store = SnapshotStore::open(root, mode)?;
        Ok::<_, Box<dyn Error>>((store, Stations::open(root, mode)?))
    };
    let isoc = if sources.isoc {
        let (store, stations) = stations()?;
        let panel = isoc::Panel::new(isoc::HOST)?;
        let (downloader, now) = (Arc::clone(&downloader), Arc::clone(&now));
        let poller = Poller::new(panel, downloader, store, stations, now)?;
        Some((poller, minutes(sources.isoc_poll_minutes)))
    } else {
        None
    };
    let wis2 = if sources.wis2 {
        let (store, stations) = stations()?;
        let node = wis2::Node::new(wis2::HOST, wis2::stations(sources.wis2_stations.as_deref()))?;
        let (downloader, now) = (Arc::clone(&downloader), Arc::clone(&now));
        let poller = Poller::new(node, downloader, store, stations, now)?;
        Some((poller, minutes(sources.wis2_poll_minutes)))
    } else {
        None
    };
    let sentinel2 = if sources.sentinel2 {
        let loader = satellite::Loader::new(
            Arc::clone(&downloader),
            (
                Url::parse(satellite::SEARCH)?,
                Url::parse(satellite::FILES)?,
            ),
            config.project.area.grid(),
            SnapshotStore::open(root, mode)?,
            Scenes::open(root, mode)?,
            Arc::clone(&now),
        );
        Some((loader, 60 * minutes(sources.sentinel2_poll_hours)))
    } else {
        None
    };
    let runtime = runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    LocalSet::new().block_on(&runtime, async {
        let mut all = JoinSet::new();
        for lane in lanes {
            all.spawn_local(lane.run());
        }
        if let Some((poller, period)) = isoc {
            all.spawn_local(poll_stations(poller, period));
        }
        if let Some((poller, period)) = wis2 {
            all.spawn_local(poll_stations(poller, period));
        }
        if let Some((loader, period)) = sentinel2 {
            all.spawn_local(poll_pictures(loader, period, now));
        }
        // None of them ends by itself.
        while let Some(ended) = all.join_next().await {
            if let Err(error) = ended {
                log(NAME, format_args!("a source is left alone: {error}"));
            }
        }
    });
    Ok(())
}

fn say(source: &str, what: impl fmt::Display) {
    log(NAME, format_args!("{source}: {what}"));
}

/// Says something about a source, but not the same twice in a row.
#[derive(Default)]
struct Voice(String);

impl Voice {
    fn say(&mut self, source: &str, what: impl fmt::Display) {
        let what = what.to_string();
        if self.0 != what {
            say(source, &what);
            self.0 = what;
        }
    }
}

async fn poll_stations<N: Network>(mut poller: Poller<N>, period: Duration) {
    let mut voice = Voice::default();
    loop {
        let report = poller.poll().await;
        let taken = report.taken;
        let mut text = format!(
            "{} new measurements, {} corrected, {} withdrawn",
            taken.new, taken.revised, taken.withdrawn
        );
        for one in &report.failures {
            let (from, to) = one.window;
            text += &format!("; {} from {from} to {to}: {}", one.channel, one.reason);
        }
        if report.waiting > 0 {
            text += &format!("; {} windows of the past are left", report.waiting);
        }
        let mut pause = period;
        if let Some(error) = &report.stopped {
            text += &format!("; stopped: {error}");
            if let PollError::Download(failed) = error {
                pause = pause.max(failed.poll_after.unwrap_or_default());
            }
        }
        voice.say(N::RULES.source, text);
        time::sleep(pause).await;
    }
}

async fn poll_pictures(mut loader: satellite::Loader, period: Duration, now: Now) {
    let mut voice = Voice::default();
    loop {
        let since = now().and_then(|now| now.second().checked_add(-PICTURES_S).ok());
        let Some(since) = since else {
            time::sleep(LOOK_PERIOD).await;
            continue;
        };
        let text = match loader.load(since).await {
            Ok(report) => {
                let mut text = format!(
                    "{} new pictures, {} of them rejected",
                    report.new, report.rejected
                );
                for (name, reason) in &report.failures {
                    text += &format!("; {name}: {reason}");
                }
                text
            }
            Err(error) => format!("stopped: {error}"),
        };
        voice.say(satellite::SOURCE, text);
        time::sleep(period).await;
    }
}
