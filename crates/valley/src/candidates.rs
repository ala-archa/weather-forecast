//! Candidates of the temperature at the hut. They are kept beside the forecast in the same
//! journal, nothing that is published depends on them.
//!
//! They are calculated on their own thread after the forecast: an error here, or a long
//! queue, must hold back neither the server nor the forecast itself.

use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;

use serde::Serialize;

use ala::config::{Loaded, Station, ValleySettings};
use ala::core::{Grid, Shift, Told, Untold, told};
use ala::domain::{Mode, Sha256Digest, UtcHour, UtcInstant, UtcSecond};
use ala::ingest::{AIFS, RunOrigin, SourceRuns, Thermometer, read_source};
use ala::node::{SharedClock, log};
use ala::store::{Admission, Catalog, ForecastLog, FrozenHour, SnapshotStore};
use ala::wire::Moment;

use crate::hut::{self, RunDetails};

/// Of the method, results of another one must not be mixed with these.
const PROTOCOL: &str = "T1.2";

/// Closed hour with the digest of its snapshot.
pub type Closed = (UtcHour, Sha256Digest);

/// Starts the thread, it takes the closed hours in their order.
pub fn start(
    config: &Loaded<ValleySettings>,
    experiment: String,
) -> Result<Sender<Closed>, Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let worker = Worker::new(config, experiment);
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("candidates".to_owned())
        .spawn(move || {
            for closed in receiver {
                worker.report(closed, || match clock.moment() {
                    Ok(Moment::Trusted(now)) => Some(now),
                    Ok(Moment::Untrusted(_)) | Err(_) => None,
                });
            }
        })?;
    Ok(sender)
}

struct Worker {
    root: PathBuf,
    mode: Mode,
    station: Station,
    max_init_age_h: u32,
    hours: u32,
    experiment: String,
}

#[derive(Serialize)]
struct Details<'a> {
    format: &'static str,
    protocol: &'static str,
    experiment: &'a str,
    mode: String,
    lat: f64,
    lon: f64,
    /// Of the ground, the temperature belongs to 2 m above it.
    height_m: f64,
    max_init_age_h: u32,
    sources: &'a [&'a SourceDetails],
}

/// Inputs from one source. The hours name the runs by their positions in it.
#[derive(Serialize)]
struct SourceDetails {
    source: &'static str,
    runs: Vec<RunDetails>,
    refused: Vec<String>,
}

#[derive(Serialize)]
struct HourDetails {
    run: usize,
    /// Of the moments that the temperature lies between, the same one twice for an exact match.
    leads_h: [i64; 2],
    /// Indexes of the nodes that have taken part.
    nodes: Vec<u32>,
    /// Of the profile in °C per km, for every node. Absent for the ways without a profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    gradients: Option<Vec<Option<f64>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    excluded_levels: Option<Vec<usize>>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    extrapolated: bool,
}

impl Worker {
    fn new(config: &Loaded<ValleySettings>, experiment: String) -> Self {
        let clock = &config.project.clock;
        Self {
            root: config.node.root.clone(),
            mode: config.node.mode,
            station: config.project.station.clone(),
            max_init_age_h: config.project.forecast.max_init_age_h,
            hours: clock.publish_hours + clock.reserve_hours,
            experiment,
        }
    }

    fn report(&self, closed: Closed, now: impl Fn() -> Option<UtcInstant>) {
        let cutoff = closed.0;
        match self.freeze(closed, now) {
            Ok(0) => {}
            Ok(count) => log(
                "valley",
                format_args!("candidates of the temperature for {cutoff}: {count}"),
            ),
            Err(error) => log(
                "valley",
                format_args!("no candidates of the temperature for {cutoff}: {error}"),
            ),
        }
    }

    /// Calculates the candidates of a closed cutoff out of what was known at it, however
    /// late it is now. Each keeps the time of its own fixing. Returns how many are new.
    fn freeze(
        &self,
        closed: Closed,
        now: impl Fn() -> Option<UtcInstant>,
    ) -> Result<usize, Box<dyn Error>> {
        let cutoff = closed.0;
        let mut journal = Journal {
            log: ForecastLog::open(&self.root)?,
            worker: self,
            closed,
            now,
            count: 0,
        };
        if journal.is_complete()? {
            return Ok(0);
        }
        let store = SnapshotStore::open(&self.root, self.mode)?;
        let catalog = Catalog::open(&self.root, self.mode)?;
        for source in sources() {
            let place = self.station.location();
            let age = self.max_init_age_h;
            let read = read_source(&catalog, &store, &source, age, cutoff, place);
            // The others do not need it, and the gap is kept with its reason.
            let (read, failure) = match read {
                Ok(read) => (read, None),
                Err(error) => (SourceRuns::default(), Some(error.to_string())),
            };
            for grid in Grid::ALL {
                let details = source_details(&source, grid, &read, failure.as_ref());
                let mut hours = Shift::ALL.map(|_| Vec::new());
                for hour in cutoff.range(self.hours)? {
                    let at = (hour.start(), self.station.elevation_m);
                    for (hours, found) in hours.iter_mut().zip(told(&read.runs, grid, at)) {
                        hours.push(FrozenHour {
                            start: hour.start(),
                            details: hour_details(&found, &read.origins)?,
                            temperature: temperature(&found, failure.as_ref()),
                        });
                    }
                }
                for (way, hours) in Shift::ALL.into_iter().zip(&hours) {
                    journal.keep(variant(source.source, grid, way), &[&details], hours)?;
                }
            }
        }
        Ok(journal.count)
    }
}

fn sources() -> Vec<Thermometer> {
    vec![AIFS]
}

fn variant(name: &str, grid: Grid, way: Shift) -> String {
    format!("{name}/{}/{}", grid.id(), way.id())
}

fn variants() -> Vec<String> {
    let mut all = Vec::new();
    for grid in Grid::ALL {
        for source in sources() {
            all.extend(Shift::ALL.map(|way| variant(source.source, grid, way)));
        }
    }
    all
}

struct Journal<'a, N> {
    log: ForecastLog,
    worker: &'a Worker,
    closed: Closed,
    now: N,
    count: usize,
}

impl<N: Fn() -> Option<UtcInstant>> Journal<'_, N> {
    fn is_complete(&self) -> Result<bool, Box<dyn Error>> {
        for variant in variants() {
            let key = hut::key(&self.worker.station, self.closed.0, variant);
            if !self.log.has(&key)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn keep(
        &mut self,
        variant: String,
        sources: &[&SourceDetails],
        hours: &[FrozenHour],
    ) -> Result<(), Box<dyn Error>> {
        let (worker, (cutoff, snapshot)) = (self.worker, self.closed);
        let details = serde_json::to_string(&Details {
            format: "ala-candidate-1",
            protocol: PROTOCOL,
            experiment: &worker.experiment,
            mode: worker.mode.to_string(),
            lat: worker.station.lat,
            lon: worker.station.lon,
            height_m: worker.station.elevation_m,
            max_init_age_h: worker.max_init_age_h,
            sources,
        })?;
        let key = hut::key(&worker.station, cutoff, variant);
        let kept = self
            .log
            .freeze(&key, snapshot, (&details, hours), &self.now)?;
        match kept {
            Admission::New(_) => self.count += 1,
            // An interrupted calculation has left it.
            Admission::Repeated(_) => {}
            Admission::Conflict => {
                return Err(format!("another {} is already here", key.variant).into());
            }
        }
        Ok(())
    }
}

fn source_details(
    source: &Thermometer,
    grid: Grid,
    read: &SourceRuns,
    failure: Option<&String>,
) -> SourceDetails {
    let runs = read.runs.iter().zip(&read.origins).map(|(run, origin)| {
        let footprint = run.footprint(grid);
        let nodes = footprint.iter().flat_map(|one| one.nodes.iter().copied());
        RunDetails::new(origin, footprint.map(|one| one.fit), nodes)
    });
    SourceDetails {
        source: source.source,
        runs: runs.collect(),
        refused: read.refused.iter().chain(failure).cloned().collect(),
    }
}

fn temperature(found: &Result<Told, Untold>, failure: Option<&String>) -> Result<f64, String> {
    match found {
        Ok(told) => Ok(told.temperature),
        Err(reason) => Err(failure.cloned().unwrap_or_else(|| reason.to_string())),
    }
}

fn hour_details(
    found: &Result<Told, Untold>,
    origins: &[RunOrigin],
) -> Result<String, Box<dyn Error>> {
    let Ok(told) = found else {
        return Ok("{}".to_owned());
    };
    let origin = origins.get(told.run).ok_or("a run without its origin")?;
    let lead = |time: UtcSecond| (time.unix() - origin.start.unix()) / 3600;
    let index = |position: usize| Some(origin.geometry.nodes().get(position)?.index);
    let parts = &told.parts;
    let excluded: Option<Vec<_>> = parts.iter().map(|part| part.excluded).collect();
    let gradients = || parts.iter().map(|part| part.shifted.gradient).collect();
    Ok(serde_json::to_string(&HourDetails {
        run: told.run,
        leads_h: told.supports.map(lead),
        nodes: parts.iter().filter_map(|part| index(part.node)).collect(),
        gradients: excluded.is_some().then(gradients),
        excluded_levels: excluded,
        extrapolated: parts.iter().any(|part| part.shifted.is_extrapolated),
    })?)
}

#[cfg(test)]
mod tests;
