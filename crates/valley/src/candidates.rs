//! Candidates of the temperature at the hut and the uncorrected ones of the stations
//! around it. They are kept beside the forecast in the same journal, nothing that is
//! published depends on them.
//!
//! They are calculated on their own thread after the forecast: an error here, or a long
//! queue, must hold back neither the server nor the forecast itself.

mod corrected;
pub mod history;

use std::error::Error;
use std::path::PathBuf;
use std::sync::mpsc::{self, Sender};
use std::thread;

use serde::Serialize;

use ala::config::{Loaded, Station, ValleySettings};
use ala::core::{Grid, Mix, Shift, Told, Untold, told};
use ala::domain::{Mode, Sha256Digest, StreamId, UtcHour, UtcInstant, UtcSecond};
use ala::geo::{self, LonLat, ProjectionError};
use ala::ingest::isoc::{ADYGENE, BIG_ALA_ARCHA, GOLUBIN, ISOC, Site};
use ala::ingest::{RunOrigin, SourceRuns, Thermometer, read_source, thermometers};
use ala::node::{SharedClock, log};
use ala::store::{Admission, Catalog, ForecastLog, FrozenHour, SnapshotStore, is_in_time};
use ala::wire::Moment;

use crate::hut::{self, RunDetails};
use crate::nwp::Area;

/// Of the method, results of another one must not be mixed with these.
const PROTOCOL: &str = "T1.2";
/// The common way, only its temperatures are mixed.
const COMMON: Shift = Shift::K65;

/// Stations of the neighbourhood that get columns of their own.
const NEIGHBOURS: [Site; 3] = [GOLUBIN, BIG_ALA_ARCHA, ADYGENE];

/// Those that the fields of the models around an area reach. Another area far away has none,
/// every hour would only tell that there is no forecast for them.
pub fn neighbours(grid: geo::Grid) -> Result<Vec<Site>, ProjectionError> {
    let area = Area::of(grid)?;
    let is_near = |site: &Site| {
        area.takes(LonLat {
            lon: site.longitude,
            lat: site.latitude,
        })
    };
    Ok(NEIGHBOURS.into_iter().filter(is_near).collect())
}

/// Closed hour with the digest of its snapshot.
pub type Closed = (UtcHour, Sha256Digest);

/// Starts the thread, it takes the closed hours in their order.
pub fn start(
    config: &Loaded<ValleySettings>,
    experiment: String,
) -> Result<Sender<Closed>, Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let worker = Worker::new(config, experiment)?;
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

pub struct Worker {
    root: PathBuf,
    stream: StreamId,
    mode: Mode,
    station: Station,
    neighbours: Vec<Station>,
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

/// Hour of a mix, its members are in the order of the sources.
#[derive(Serialize)]
struct MixDetails<'a> {
    parts: [MemberDetails<'a>; 3],
}

#[derive(Serialize)]
#[serde(untagged)]
enum MemberDetails<'a> {
    Present { run: usize, temperature: f64 },
    Absent { missing: &'a str },
}

/// What one source gives with one grid.
struct Single {
    grid: Grid,
    details: SourceDetails,
    /// The common way at every hour with the run.
    common: Vec<Common>,
}

/// Run with its temperature or the reason why there is none.
type Common = Result<(usize, f64), String>;

/// Hours of one source in the order of [`Shift::ALL`].
type Ways = [Vec<FrozenHour>; 6];

/// How many forecasts were fixed.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Count {
    new: usize,
    /// Of them those that are only for the history.
    late: usize,
}

impl Worker {
    pub fn new(
        config: &Loaded<ValleySettings>,
        experiment: String,
    ) -> Result<Self, ProjectionError> {
        let clock = &config.project.clock;
        let station = &config.project.station;
        let near = neighbours(config.project.area.grid())?;
        Ok(Self {
            root: config.node.root.clone(),
            stream: config.node.state_stream.clone(),
            mode: config.node.mode,
            station: station.clone(),
            neighbours: near
                .into_iter()
                .map(|one| neighbour(station, one))
                .collect(),
            max_init_age_h: config.project.forecast.max_init_age_h,
            hours: clock.publish_hours + clock.reserve_hours,
            experiment,
        })
    }

    fn report(&self, closed: Closed, now: impl Fn() -> Option<UtcInstant>) {
        let cutoff = closed.0;
        match self.freeze(closed, now) {
            Ok(Count { new: 0, .. }) => {}
            Ok(Count { new, late }) => log(
                "valley",
                format_args!("candidates of the temperature for {cutoff}: {new}, late {late}"),
            ),
            Err(error) => log(
                "valley",
                format_args!("no candidates of the temperature for {cutoff}: {error}"),
            ),
        }
    }

    /// Calculates the candidates of a closed cutoff out of what was known at it, however
    /// late it is now. Each keeps the time of its own fixing. Returns their number.
    pub fn freeze(
        &self,
        closed: Closed,
        now: impl Fn() -> Option<UtcInstant>,
    ) -> Result<Count, Box<dyn Error>> {
        let mut journal = Journal {
            log: ForecastLog::open(&self.root)?,
            worker: self,
            station: &self.station,
            closed,
            now,
            count: Count::default(),
        };
        let mut is_complete = journal.is_complete(&variants())?;
        for station in &self.neighbours {
            journal.station = station;
            is_complete &= journal.is_complete(&neighbour_variants())?;
        }
        if is_complete {
            return Ok(Count::default());
        }
        let store = SnapshotStore::open(&self.root, self.mode)?;
        let catalog = Catalog::open(&self.root, self.mode)?;
        let models = (&store, &catalog);
        // The hut comes first, the time that is left belongs to the others.
        journal.station = &self.station;
        self.keep_uncorrected(&mut journal, models, &Shift::ALL)?;
        corrected::keep(&mut journal)?;
        for station in &self.neighbours {
            journal.station = station;
            self.keep_uncorrected(&mut journal, models, &[COMMON])?;
        }
        Ok(journal.count)
    }

    /// Everything that is made of the models alone for one station.
    fn keep_uncorrected<N: Fn() -> Option<UtcInstant>>(
        &self,
        journal: &mut Journal<'_, N>,
        (store, catalog): (&SnapshotStore, &Catalog),
        wanted: &[Shift],
    ) -> Result<(), Box<dyn Error>> {
        let (cutoff, station) = (journal.closed.0, journal.station);
        let is_neighbour = station.id != self.station.id;
        let mut singles = Vec::new();
        for source in thermometers() {
            let place = station.location();
            let age = self.max_init_age_h;
            let read = read_source(catalog, store, &source, age, cutoff, place);
            // The others do not need it, and the gap is kept with its reason.
            let (mut read, failure) = match read {
                Ok(read) => (read, None),
                Err(error) => (SourceRuns::default(), Some(error.to_string())),
            };
            if is_neighbour {
                leave_covered(&mut read);
            }
            for grid in Grid::ALL {
                let details = source_details(&source, grid, &read, failure.as_ref());
                let (hours, common) =
                    self.single((cutoff, station), grid, &read, failure.as_ref())?;
                for (way, hours) in Shift::ALL.into_iter().zip(&hours) {
                    if wanted.contains(&way) && is_possible(&source, way) {
                        journal.keep(variant(source.source, grid, way), &[&details], hours)?;
                    }
                }
                singles.push(Single {
                    grid,
                    details,
                    common,
                });
            }
        }
        for grid in Grid::ALL {
            for mix in Mix::ALL {
                let of = |source| {
                    let is_it = |one: &&Single| one.grid == grid && one.details.source == source;
                    let single = singles.iter().find(is_it);
                    single.ok_or("a mix of an unknown source")
                };
                let [one, two, three] = mix.sources().map(of);
                let members = [one?, two?, three?];
                let hours = cutoff.range(self.hours)?.enumerate();
                let hours = hours
                    .map(|(number, hour)| mixed(members, number, hour))
                    .collect::<Result<Vec<_>, _>>()?;
                let sources = members.map(|one| &one.details);
                journal.keep(variant(mix.id(), grid, COMMON), &sources, &hours)?;
            }
        }
        Ok(())
    }

    /// All hours of one source, for every way and once more for the common one.
    fn single(
        &self,
        (cutoff, station): (UtcHour, &Station),
        grid: Grid,
        read: &SourceRuns,
        failure: Option<&String>,
    ) -> Result<(Ways, Vec<Common>), Box<dyn Error>> {
        let mut hours = Shift::ALL.map(|_| Vec::new());
        let mut common = Vec::new();
        for hour in cutoff.range(self.hours)? {
            let at = (hour.start(), station.elevation_m);
            let ways = Shift::ALL.into_iter().zip(&mut hours);
            for ((way, hours), found) in ways.zip(told(&read.runs, grid, at)) {
                let details = hour_details(&found, &read.origins)?;
                let reason = |reason: Untold| failure.cloned().unwrap_or(reason.to_string());
                let found = found.map(|told| (told.run, told.temperature));
                let found = found.map_err(reason);
                hours.push(FrozenHour {
                    start: hour.start(),
                    temperature: found.clone().map(|(_, temperature)| temperature),
                    details,
                });
                if way == COMMON {
                    common.push(found);
                }
            }
        }
        Ok((hours, common))
    }
}

/// Without levels there is nothing to make a profile of.
fn is_possible(source: &Thermometer, way: Shift) -> bool {
    source.has_levels() || !matches!(way, Shift::Profile | Shift::Free)
}

fn mixed(
    members: [&Single; 3],
    number: usize,
    hour: UtcHour,
) -> Result<FrozenHour, Box<dyn Error>> {
    let found = members.map(|one| (one.details.source, one.common.get(number)));
    let known = found.map(|(_, one)| Some(one?.as_ref().ok()?.1));
    let missing = found.iter().filter_map(|(source, one)| {
        let reason = one.as_ref()?.as_ref().err()?;
        Some(format!("{source}: {reason}"))
    });
    let reasons = || missing.collect::<Vec<_>>().join("; ");
    let details = MixDetails {
        parts: found.map(|(_, one)| match one {
            Some(Ok((run, temperature))) => MemberDetails::Present {
                run: *run,
                temperature: *temperature,
            },
            Some(Err(missing)) => MemberDetails::Absent { missing },
            None => MemberDetails::Absent { missing: "no hour" },
        }),
    };
    Ok(FrozenHour {
        start: hour.start(),
        temperature: Mix::mean(known).ok_or_else(reasons),
        details: serde_json::to_string(&details)?,
    })
}

fn variant(name: &str, grid: Grid, way: Shift) -> String {
    format!("{name}/{}/{}", grid.id(), way.id())
}

/// Another place with the settings of the hut.
fn neighbour(hut: &Station, site: Site) -> Station {
    Station {
        id: format!("{ISOC}/{}", site.name),
        lat: site.latitude,
        lon: site.longitude,
        elevation_m: site.height_m,
        ..hut.clone()
    }
}

/// Takes the nodes away that do not stand around the place: the nearest one of a cut-out
/// that ends before it says nothing about it.
fn leave_covered(read: &mut SourceRuns) {
    for run in &mut read.runs {
        if run.footprint(Grid::Native).is_none() {
            run.footprints = [None, None];
        }
    }
}

/// Uncorrected forecasts of the other stations: all sources and mixes in the common way.
pub fn neighbour_variants() -> Vec<String> {
    let sources = || thermometers().map(|source| source.source);
    let names = || sources().chain(Mix::ALL.map(Mix::id));
    let of_grid = |grid| names().map(move |name| variant(name, grid, COMMON));
    Grid::ALL.into_iter().flat_map(of_grid).collect()
}

fn variants() -> Vec<String> {
    let mut all = Vec::new();
    for grid in Grid::ALL {
        for source in thermometers() {
            let ways = Shift::ALL.into_iter();
            let ways = ways.filter(|way| is_possible(&source, *way));
            all.extend(ways.map(|way| variant(source.source, grid, way)));
        }
        all.extend(Mix::ALL.map(|mix| variant(mix.id(), grid, COMMON)));
    }
    all.extend(corrected::variants());
    all
}

struct Journal<'a, N> {
    log: ForecastLog,
    worker: &'a Worker,
    /// The one whose forecasts are kept now.
    station: &'a Station,
    closed: Closed,
    now: N,
    count: Count,
}

impl<N: Fn() -> Option<UtcInstant>> Journal<'_, N> {
    fn is_complete(&self, variants: &[String]) -> Result<bool, Box<dyn Error>> {
        for variant in variants {
            let key = hut::key(self.station, self.closed.0, variant.clone());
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
        let worker = self.worker;
        let details = serde_json::to_string(&Details {
            format: "ala-candidate-1",
            protocol: PROTOCOL,
            experiment: &worker.experiment,
            mode: worker.mode.to_string(),
            lat: self.station.lat,
            lon: self.station.lon,
            height_m: self.station.elevation_m,
            max_init_age_h: worker.max_init_age_h,
            sources,
        })?;
        self.fix(variant, &details, hours)
    }

    fn fix(
        &mut self,
        variant: String,
        details: &str,
        hours: &[FrozenHour],
    ) -> Result<(), Box<dyn Error>> {
        let (cutoff, snapshot) = self.closed;
        let key = hut::key(self.station, cutoff, variant);
        let mut frozen_at = None;
        let now = || {
            frozen_at = (self.now)();
            frozen_at
        };
        let kept = self.log.freeze(&key, snapshot, (details, hours), now)?;
        match kept {
            Admission::New(_) => {
                // The hour of the cutoff itself is not a forecast.
                let first = cutoff.checked_add(1)?.start();
                self.count.new += 1;
                let is_late = !frozen_at.is_some_and(|time| is_in_time(cutoff, time, first));
                self.count.late += usize::from(is_late);
            }
            // An interrupted calculation has left it.
            Admission::Repeated(_) => {}
            // The first one stays, the others are still needed.
            Admission::Conflict => log(
                "valley",
                format_args!(
                    "another {} of {} for {cutoff} is already here",
                    key.variant, key.site
                ),
            ),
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
