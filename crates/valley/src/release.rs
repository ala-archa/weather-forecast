//! A release out of the known fields: all cells of the grid, the checks and the manifest.

mod cells;
pub mod hourly;

use std::collections::{BTreeMap, HashMap};
use std::error::Error;
use std::ffi::OsStr;
use std::fmt;
use std::fs;
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use thiserror::Error;

use ala::config::{ConfigError, Loaded, ReliefWind, Terrain, ValleySettings};
use ala::core::{Anchor, Relief, Thresholds};
use ala::domain::{Mode, Seq, Sha256Digest, UtcHour, UtcInstant};
use ala::geo::CELLS;
use ala::ingest::{Arrivals, Choice, Models, RunOrigin, read_models};
use ala::node::{Node, log};
use ala::store::{Catalog, SnapshotStore, read_bounded};
use ala::wire::{
    Draft, Manifest, ObjectEntry, ObjectId, Packed, PlaneField, SourceRun, VerifiedRelease,
};

use self::cells::{Done, Ground, REQUIRED, Surroundings, Used, calculate, centres};
use crate::fetch::time;
use crate::geodata::Geodata;

/// Digits of the digest that tell one version of the ground from another.
const VERSION_LEN: usize = 12;
const MANIFEST: &str = "manifest.json";
/// Larger than any library with the most directions.
const MAX_RELIEF_BYTES: u64 = 256 << 20;

/// Share of the grid in thousandths that must have a height.
const MIN_GROUND: usize = 995;
/// Share of the cells with a height that must have every required value.
const MIN_KNOWN: usize = 990;
/// Without a new run for so long the same inputs must not look like a fresh forecast.
const MAX_SILENCE_H: i64 = 12;

/// Why there is nothing to publish.
#[derive(Debug, PartialEq, Eq, Error)]
pub enum NotReady {
    #[error("only {0} cells of {CELLS} have a height")]
    Ground(usize),
    #[error("{field} of hour {hour} is known in {known} cells of {all}")]
    Hour {
        hour: usize,
        field: &'static str,
        known: usize,
        all: usize,
    },
    #[error("no run of the models is known")]
    NoRuns,
    #[error("no new run of the models has come for {MAX_SILENCE_H} hours, the last one at {0}")]
    Silence(UtcInstant),
}

/// Calculates a release by hand into a new directory, the server must be stopped.
///
/// It has the next free number, but nothing is taken until the release is imported.
pub fn forecast(
    config: Result<Loaded<ValleySettings>, ConfigError>,
    (geodata, cutoff, new_dir): (&Path, &OsStr, &Path),
) -> ExitCode {
    let made = config
        .map_err(Into::into)
        .and_then(|config| make(&config, geodata, cutoff, new_dir));
    match made {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("valley: {error}");
            ExitCode::FAILURE
        }
    }
}

fn make(
    config: &Loaded<ValleySettings>,
    geodata: &Path,
    cutoff: &OsStr,
    new_dir: &Path,
) -> Result<(), Box<dyn Error>> {
    let cutoff: UtcHour = time(cutoff)?.try_into()?;
    let mut node = Node::start("valley", config)?;
    if node.now()? < cutoff.start().into() {
        return Err(format!("the cutoff {cutoff} has not come yet").into());
    }
    let (root, mode) = (&config.node.root, config.node.mode);
    let store = SnapshotStore::open(root, mode)?;
    let catalog = Catalog::open(root, mode)?;
    catalog.close(cutoff)?;
    let next = crate::open_outbox(config)?.state()?.high_water + 1;

    let ground = ground(geodata, config)?;
    let relief = relief(config)?;
    let around = Surroundings {
        ground: &ground,
        relief: relief.as_ref(),
    };
    let last = || Ok((Seq::try_from(next)?, node.now()?));
    let built = build(config, (&store, &catalog), around, cutoff, new_dir, last)?;
    println!("{built}");
    println!(
        "{} threads, {} of memory at most",
        config.node.threads,
        peak_memory()
    );
    Ok(())
}

/// The surface of a real node, out of files that pass all checks.
fn ground(geodata: &Path, config: &Loaded<ValleySettings>) -> Result<Ground, Box<dyn Error>> {
    let geodata = Geodata::open(geodata, config)?;
    let heights = geodata.heights.values().iter();
    let heights =
        heights.map(|&height| (!geodata.heights.is_no_data(height)).then_some(height.into()));
    Ok(Ground::new(heights, &geodata.ice.shares)?)
}

/// The wind over the relief, when the settings name a file with it.
fn relief(config: &Loaded<ValleySettings>) -> Result<Option<Relief>, Box<dyn Error>> {
    let Some(wind) = &config.node.terrain.wind else {
        return Ok(None);
    };
    let fail = |reason: &dyn fmt::Display| format!("{}: {reason}", wind.file.display());
    let bytes = read_bounded(&wind.file, MAX_RELIEF_BYTES).map_err(|error| fail(&error))?;
    let found = Sha256Digest::of(&bytes);
    if found != wind.sha256 {
        return Err(fail(&format_args!("its SHA-256 is {found}, not {}", wind.sha256)).into());
    }
    let anchor = Anchor {
        height_m: wind.height_m,
        from_ms: wind.from_ms,
        full_ms: wind.full_ms,
    };
    let relief = Relief::read(&bytes, config.project.area.grid(), anchor);
    let relief = relief.map_err(|error| fail(&error))?;
    if relief.is_trial() && config.node.mode != Mode::Synthetic {
        return Err(fail(&"it is a trial library, only for synthetic data").into());
    }
    log("forecast", format_args!("the wind is {}", relief_id(wind)));
    Ok(Some(relief))
}

/// Name of the way that the wind is calculated in, any other library gives another one.
fn relief_id(wind: &ReliefWind) -> String {
    format!("relief-{}", short(&wind.sha256))
}

fn short(digest: &Sha256Digest) -> String {
    digest.to_string().chars().take(VERSION_LEN).collect()
}

/// A calculated release and how long it took.
struct Built {
    manifest: Manifest,
    read: Duration,
    calculated: Duration,
}

impl fmt::Display for Built {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let release = self.manifest.release();
        let objects = self.manifest.objects().iter();
        let bytes: u64 = objects.map(|one| u64::from(one.bytes)).sum();
        write!(
            f,
            "release {} from {}: {} hours, {} sources, {bytes} bytes, \
             fields read in {:.1} s, calculated in {:.1} s, wind {}",
            release.seq,
            release.anchor,
            self.manifest.hours(),
            release.sources.len(),
            self.read.as_secs_f64(),
            self.calculated.as_secs_f64(),
            release.wind.as_deref().unwrap_or("without the relief")
        )
    }
}

/// Calculates a release of a closed cutoff into a new directory. After an error nothing is
/// left there.
///
/// The number and the time are asked for at the end, when everything else is ready.
fn build(
    config: &Loaded<ValleySettings>,
    inputs: (&SnapshotStore, &Catalog),
    around: Surroundings<'_>,
    cutoff: UtcHour,
    new_dir: &Path,
    last: impl FnOnce() -> Result<(Seq, UtcInstant), Box<dyn Error>>,
) -> Result<Built, Box<dyn Error>> {
    fs::create_dir(new_dir).map_err(|error| format!("{}: {error}", new_dir.display()))?;
    let made = (|| {
        let started = Instant::now();
        let models = models(config, inputs, cutoff)?;
        let read = started.elapsed();
        for reason in &models.refused {
            log("forecast", format_args!("refused: {reason}"));
        }
        require_news(&models, cutoff)?;
        let started = Instant::now();
        let release = Release {
            config,
            models: &models,
            around,
        };
        let manifest = release.write(cutoff, new_dir, last)?;
        Ok(Built {
            manifest,
            read,
            calculated: started.elapsed(),
        })
    })();
    if made.is_err() {
        // Without a manifest it is not a release, but it would block the next attempt.
        let _ = fs::remove_dir_all(new_dir);
    }
    made
}

/// The latest run of at least one source must have appeared not long ago. Older runs that
/// come late are not news. Neither is a run that only the temperature is taken from: all the
/// rest of the map would be old.
fn require_news(models: &Models, cutoff: UtcHour) -> Result<(), Box<dyn Error>> {
    let mut latest = HashMap::new();
    let runs = models.inputs.runs().iter().zip(&models.origins);
    let runs = runs.filter(|(run, _)| !run.is_thermometer);
    let runs = runs.map(|(_, origin)| origin);
    for one in runs.chain(&models.ensemble_origins) {
        let run = latest
            .entry(&one.series.source)
            .or_insert((one.start, one.appeared_at));
        if one.start > run.0 {
            *run = (one.start, one.appeared_at);
        } else if one.start == run.0 {
            // The same run may have come in two ways.
            run.1 = run.1.min(one.appeared_at);
        }
    }
    let last = latest.into_values().map(|(_, appeared_at)| appeared_at);
    let last = last.max().ok_or(NotReady::NoRuns)?;
    if last < cutoff.checked_add(-MAX_SILENCE_H)?.start().into() {
        return Err(NotReady::Silence(last).into());
    }
    Ok(())
}

/// The most that the process has held at once, as Linux tells it.
fn peak_memory() -> String {
    let status = fs::read_to_string("/proc/self/status").unwrap_or_default();
    let mut lines = status.lines();
    let peak = lines.find_map(|line| line.strip_prefix("VmHWM:"));
    peak.map_or("unknown", str::trim).to_owned()
}

fn models(
    config: &Loaded<ValleySettings>,
    (store, catalog): (&SnapshotStore, &Catalog),
    cutoff: UtcHour,
) -> Result<Models, Box<dyn Error>> {
    let (clock, forecast) = (&config.project.clock, &config.project.forecast);
    let choice = Choice {
        families: &forecast.primary_families,
        ensembles: &forecast.ensembles,
        thresholds: Thresholds {
            wet: forecast.threshold_wet_mm,
            gust: forecast.threshold_gust_ms,
        },
        has_aifs_temperature: config.node.sources.aifs_temperature,
        max_age_h: forecast.max_init_age_h,
        arrivals: Arrivals::Kept,
    };
    let hours = clock.publish_hours + clock.reserve_hours;
    let places = centres(config.project.area.grid())?;
    Ok(read_models(
        catalog,
        store,
        &choice,
        (cutoff, hours),
        &places,
    )?)
}

/// Everything that a release is made of.
struct Release<'a> {
    config: &'a Loaded<ValleySettings>,
    models: &'a Models,
    around: Surroundings<'a>,
}

impl Release<'_> {
    /// Writes the objects into an empty directory and the manifest after them.
    fn write(
        &self,
        cutoff: UtcHour,
        dir: &Path,
        last: impl FnOnce() -> Result<(Seq, UtcInstant), Box<dyn Error>>,
    ) -> Result<Manifest, Box<dyn Error>> {
        let (project, node) = (&self.config.project, &self.config.node);
        let known = self.around.ground.known();
        if known * 1000 < CELLS * MIN_GROUND {
            return Err(NotReady::Ground(known).into());
        }
        let grid = project.area.grid();
        let path = |id: ObjectId| dir.join(format!("{id}.zst"));
        let keep = |packed: &Packed| fs::write(path(packed.entry.id), &packed.bytes);
        let ground = &self.around.ground.planes;
        let terrain = Packed::of_static(ground)?;
        keep(&terrain)?;
        let mut done = calculate(
            self.models,
            self.around,
            (grid, node.mode),
            node.threads,
            keep,
        )?;

        let hours = ready_hours(&done, known, project.clock.publish_hours as usize)?;
        for spare in done.drain(hours..) {
            fs::remove_file(path(spare.entry.id))?;
        }
        for (hour, one) in done.iter().enumerate() {
            if let Some(first) = &one.lost.first {
                let count = one.lost.count;
                log(
                    "forecast",
                    format_args!("hour {hour}: {count} values do not fit, the first one: {first}"),
                );
            }
        }

        let wind = self.around.relief.and(node.terrain.wind.as_ref());
        if wind.is_some() {
            let full = done.iter().filter(|one| one.over_relief > 0).count();
            let cells: usize = done.iter().map(|one| one.over_relief).sum();
            let back: usize = done.iter().map(|one| one.flowing_back).sum();
            log(
                "forecast",
                format_args!(
                    "the wind is over the relief alone in {full} hours of {hours}, \
                     in {} cells of such an hour on average, in {} of them the air goes back",
                    cells / full.max(1),
                    back / full.max(1)
                ),
            );
        }

        let (seq, generated) = last()?;
        let release = Draft {
            mode: node.mode,
            stream: node.stream.clone(),
            seq,
            anchor: cutoff,
            generated,
            grid,
            algorithm: project.forecast.algorithm.id().to_owned(),
            terrain: version(project.area.terrain, ground),
            wind: wind.map(relief_id),
            sources: sources(self.models, done.iter().map(|one| &one.used)),
        };
        let mut entries = vec![terrain.entry];
        entries.extend(done.into_iter().map(|one| one.entry));
        let manifest = Manifest::build(release, entries)?;
        // The hut checks the same rules, a mistake must not leave the valley.
        let read = |entry: &ObjectEntry| read_bounded(&path(entry.id), entry.bytes.into());
        let verified = VerifiedRelease::check(manifest, read)?;
        fs::write(dir.join(MANIFEST), verified.manifest().body())?;
        Ok(verified.manifest().clone())
    }
}

/// How many hours from the first one may be published. All hours of the forecast itself
/// have to be ready, the spare ones end before the first that is not.
fn ready_hours(done: &[Done], cells: usize, publish: usize) -> Result<usize, NotReady> {
    for (hour, one) in done.iter().enumerate() {
        let all = REQUIRED.iter().zip(one.known);
        let mut missing = all.filter(|(_, known)| known * 1000 < cells * MIN_KNOWN);
        let Some((field, known)) = missing.next() else {
            continue;
        };
        if hour >= publish {
            return Ok(hour);
        }
        return Err(NotReady::Hour {
            hour,
            field: field.spec().id,
            known,
            all: cells,
        });
    }
    Ok(done.len())
}

/// Name of the ground with its version, any other height or ice gives another one.
fn version(terrain: Terrain, planes: &ala::wire::Static) -> String {
    let version = short(&Sha256Digest::of(planes.as_bytes()));
    format!("{}-{version}", terrain.id())
}

/// Runs that have given something to the published hours, each once.
fn sources<'a>(models: &Models, used: impl Iterator<Item = &'a Used> + Clone) -> Vec<SourceRun> {
    let of = |origins: &[RunOrigin], number: usize| {
        let origin = origins.get(number)?;
        let key = (origin.series.source.to_string(), origin.start);
        Some((key, origin.series.source.clone(), origin.ready_at))
    };
    let runs = used.clone().flat_map(|used| &used.runs);
    let ensembles = used.flat_map(|used| &used.ensembles);
    let all = runs
        .filter_map(|&run| of(&models.origins, run))
        .chain(ensembles.filter_map(|&run| of(&models.ensemble_origins, run)));
    let mut sources = BTreeMap::new();
    for ((name, start), id, ready) in all {
        // The same run may have come in two ways.
        let source = sources.entry((name, start)).or_insert(SourceRun {
            id,
            init: start.into(),
            ready,
        });
        source.ready = source.ready.max(ready);
    }
    sources.into_values().collect()
}

#[cfg(test)]
mod tests {
    use ala::wire::Hour;

    use super::cells::Lost;
    use super::*;

    fn done(known: &[[usize; REQUIRED.len()]]) -> Vec<Done> {
        let done = |(hour, known): (u32, &[usize; REQUIRED.len()])| Done {
            entry: Packed::of_hour(hour, &Hour::missing()).unwrap().entry,
            known: *known,
            lost: Lost::default(),
            used: Used::default(),
            over_relief: 0,
            flowing_back: 0,
        };
        (0..).zip(known).map(done).collect()
    }

    #[test]
    fn every_required_value_of_every_main_hour_has_to_be_there() {
        let whole = [1000; 4];
        let ready = |known: &[_]| ready_hours(&done(known), 1000, 2);
        assert_eq!(ready(&[whole; 4]), Ok(4));
        assert_eq!(ready(&[[990; 4]; 4]), Ok(4));
        for value in 0..REQUIRED.len() {
            let mut few = whole;
            few[value] = 989;
            assert_eq!(
                ready(&[whole, few, whole, whole]),
                Err(NotReady::Hour {
                    hour: 1,
                    field: REQUIRED[value].spec().id,
                    known: 989,
                    all: 1000,
                })
            );
            // The spare hours end at the first gap, even when the later ones are ready.
            assert_eq!(ready(&[whole, whole, few, whole]), Ok(2));
            assert_eq!(ready(&[whole, whole, whole, few]), Ok(3));
        }
    }
}
