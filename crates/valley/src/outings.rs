//! Forecasts for whole outings: wind at Adygene, cold at the hut and both of them in the
//! members of one run, and what simple rules would choose among the next dates. An
//! experiment in shadow, nothing that is published depends on it.
//!
//! It runs on its own thread with its own directory: an error here, a full quota or a
//! calculation that never ends must hold back nothing else.

mod evening;
mod rain;
mod report;

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Sender};
use std::{fs, io, thread};

use ala::config::{Loaded, ValleySettings, WindowEval};
use ala::core::PastError;
use ala::domain::{
    Geometry, Mode, Sha256Digest, StreamId, Timing, UtcHour, UtcInstant, UtcOffset, UtcSecond,
};
use ala::ingest::{
    ControlPoint, IFS_COLUMN, IFS_ENSEMBLE, Kept, LabelError, OutingError, OutingInputs,
    OutingQuantity, label_window, past_errors, temperatures,
};
use ala::node::{SharedClock, log};
use ala::store::{
    Admission, Archive, Available, Basis, Catalog, Evening, Fixed, ForecastLog, OutingEntry,
    OutingLog, SnapshotStore, StoreError,
};

pub use self::evening::events_of;
use self::evening::{COLD_PLACE, Plan, check_zone, trial_of};
pub use self::rain::{Step, rain_trial};
pub use self::report::report;

/// Below the state directory.
const DIRECTORY: &str = "outings";
/// The whole experiment stops here. A day takes about 1 MiB.
const QUOTA_BYTES: u64 = 512 << 20;
const DAY_H: i64 = 24;
/// Evenings whose forecasts can have a pair for the correction: 21 dates before the run
/// for an outing on the third day.
const PAST_EVENINGS: i64 = 24;
/// Place of the only node that the experiment is about.
const NODE: [f64; 2] = [42.5, 74.5];

/// Closed hour with the digest of its snapshot.
type Closed = (UtcHour, Sha256Digest);

/// Starts the thread, it needs every closed hour and looks for the evenings itself.
pub fn start(
    config: &Loaded<ValleySettings>,
    settings: (WindowEval, Sha256Digest),
) -> Result<Sender<Closed>, Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let worker = Worker::new(config, settings)?;
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("outings".to_owned())
        .spawn(move || {
            for closed in receiver {
                worker.report(closed, || clock.trusted());
            }
        })?;
    Ok(sender)
}

struct Worker {
    root: PathBuf,
    mode: Mode,
    settings: WindowEval,
    settings_digest: Sha256Digest,
    trial: String,
    local: UtcOffset,
    /// Of the measurements of the hut.
    stream: StreamId,
    /// Where the temperature is measured.
    hut: ControlPoint,
    quota_bytes: u64,
}

/// How many forecasts of an evening were fixed now.
#[derive(Debug, Default, PartialEq, Eq)]
struct Count {
    new: usize,
    /// Of them those without a share.
    without_share: usize,
}

/// What was done about an evening, or why it was left out.
type Outcome = (UtcHour, Result<Count, String>);

/// Values of the only run that an evening may use, or the reason why there are none.
type Inputs = Result<Kept, String>;

impl Worker {
    fn new(
        config: &Loaded<ValleySettings>,
        (settings, settings_digest): (WindowEval, Sha256Digest),
    ) -> Result<Self, Box<dyn Error>> {
        let local = config.project.utc_offset()?;
        check_zone(&settings.experiment, local)?;
        let station = &config.project.station;
        Ok(Self {
            root: config.node.root.clone(),
            mode: config.node.mode,
            trial: trial_of(settings.experiment.limits()),
            settings,
            settings_digest,
            stream: config.node.state_stream.clone(),
            hut: ControlPoint::hut(station.location(), station.elevation_m),
            quota_bytes: QUOTA_BYTES,
            local,
        })
    }

    fn report(&self, closed: Closed, now: impl Fn() -> Option<UtcInstant>) {
        match self.catch_up(closed, now) {
            Ok(None) => {}
            Ok(Some((cutoff, Ok(count)))) => log(
                "valley",
                format_args!(
                    "outings after {cutoff}: {} forecasts, {} without a share",
                    count.new, count.without_share
                ),
            ),
            Ok(Some((cutoff, Err(reason)))) => log(
                "valley",
                format_args!("outings after {cutoff} are left out: {reason}"),
            ),
            // Tried again after the next hour, and then its time tells that it is late.
            Err(error) => log("valley", format_args!("no outings: {error}")),
        }
    }

    /// Fixes everything about the last evening, unless it is there. The evenings before it
    /// that have nothing are written down as left out.
    fn catch_up(
        &self,
        (closed, digest): Closed,
        now: impl Fn() -> Option<UtcInstant>,
    ) -> Result<Option<Outcome>, Box<dyn Error>> {
        let anchor = i64::from(self.settings.experiment.anchor_utc_hour);
        let since = (closed.start().unix() / 3600 - anchor).rem_euclid(DAY_H);
        let cutoff = closed.checked_add(-since)?;
        let dir = self.root.join(DIRECTORY);
        let mut outings = OutingLog::open(&dir)?;
        let last = outings.last_evening()?;
        if last >= Some(cutoff) {
            return Ok(None);
        }
        // Before its first evening the trial had not begun, whatever another one did.
        let last = match last {
            Some(last) if is_ours(&outings.read(last)?, &self.trial) => Some(last),
            _ => None,
        };
        let store = SnapshotStore::open(&self.root, self.mode)?;
        let snapshot = if cutoff == closed {
            Some(digest)
        } else {
            snapshot_of(&store, cutoff)?
        };
        let mut left_out = |cutoff, reason: &str| {
            let evening = Evening {
                trial: self.trial.clone(),
                cutoff,
                basis: Err(reason.to_owned()),
            };
            outings.freeze(&[OutingEntry::Evening(evening)], &now)
        };
        if let Some(last) = last {
            let mut missed = last.checked_add(DAY_H)?;
            while missed < cutoff {
                left_out(missed, "nothing was calculated until the next evening")?;
                missed = missed.checked_add(DAY_H)?;
            }
        }
        let reason = if snapshot.is_none() {
            Some("the server did not work at that hour")
        } else if size(&dir)? >= self.quota_bytes {
            Some("the quota of the experiment is used up")
        } else {
            None
        };
        let (Some(snapshot), None) = (snapshot, reason) else {
            let Some(reason) = reason.filter(|_| last.is_some() || snapshot.is_some()) else {
                return Ok(None);
            };
            left_out(cutoff, reason)?;
            return Ok(Some((cutoff, Err(reason.to_owned()))));
        };
        let count = self.fix((cutoff, snapshot), &store, &mut outings, &now)?;
        Ok(Some((cutoff, Ok(count))))
    }

    /// Writes down the inputs, then every candidate with its own time, and in the end that
    /// the evening is complete. After an interruption the same is calculated again.
    fn fix(
        &self,
        (cutoff, snapshot): Closed,
        store: &SnapshotStore,
        outings: &mut OutingLog,
        now: &impl Fn() -> Option<UtcInstant>,
    ) -> Result<Count, Box<dyn Error>> {
        let catalog = Catalog::open(&self.root, self.mode)?;
        let mut kept = ForecastLog::open(&self.root.join(DIRECTORY))?;
        let age = self.settings.experiment.anchor_utc_hour - self.settings.experiment.init_utc_hour;
        let run = cutoff.checked_add(-i64::from(age))?.start();
        let closed = ((cutoff, snapshot), self.local);
        let inputs = inputs(closed, run, (&catalog, store), &mut kept, now)?;
        let past = match &inputs {
            Ok(inputs) => self.past(&inputs.inputs, &catalog, &kept)?,
            Err(_) => Vec::new(),
        };
        let before = outings.read(cutoff.checked_add(-DAY_H)?)?;
        let plan = Plan {
            cutoff,
            local: self.local,
            settings: &self.settings.experiment,
            inputs: inputs.as_ref(),
            past: &past,
            before: &before,
        };
        let mut count = Count::default();
        for entries in plan.candidates() {
            match outings.freeze(&entries, now)? {
                Admission::New(_) => {}
                Admission::Repeated(_) => continue,
                Admission::Conflict => {
                    log(
                        "valley",
                        format_args!("other outings after {cutoff} are already here"),
                    );
                    continue;
                }
            }
            for entry in &entries {
                if let OutingEntry::Forecast(one) = entry {
                    count.new += 1;
                    count.without_share += usize::from(one.share.is_err());
                }
            }
        }
        let basis = Basis {
            snapshot,
            settings: self.settings_digest,
            program: env!("CARGO_PKG_VERSION").to_owned(),
            mode: self.mode.to_string(),
            run,
        };
        let evening = Evening {
            trial: self.trial.clone(),
            cutoff,
            basis: Ok(basis),
        };
        outings.freeze(&[OutingEntry::Evening(evening)], now)?;
        Ok(count)
    }

    /// Errors of the former evenings at the hut, as they are known at this one.
    fn past(
        &self,
        inputs: &OutingInputs,
        catalog: &Catalog,
        log: &ForecastLog,
    ) -> Result<Vec<PastError>, Box<dyn Error>> {
        let cutoff = inputs.cutoff;
        let place = (inputs.id.geometry, inputs.id.node);
        let (mut past, mut rejected) = (Vec::new(), Vec::new());
        for days in 1..=PAST_EVENINGS {
            let former = cutoff.checked_add(-days * DAY_H)?;
            if let Some(kept) = OutingInputs::kept(log, former, place)? {
                let mut known = known(catalog, cutoff, kept.inputs.id.run)?;
                known.retain(|one| one.record.rejection.is_some());
                rejected.append(&mut known);
                past.push(kept);
            }
        }
        let mut hours = BTreeSet::new();
        for support in past.iter().flat_map(|one| &one.inputs.supports) {
            if let (OutingQuantity::Temperature, Timing::Instant(time)) =
                (support.quantity, support.target)
            {
                hours.insert(UtcHour::try_from(time)?);
            }
        }
        let archive = Archive::open(&self.root, self.stream.clone())?;
        let (hut, none) = (std::slice::from_ref(&self.hut), BTreeMap::new());
        let mut truths = Vec::new();
        for hour in hours.into_iter().filter(|hour| *hour < cutoff) {
            let known = archive.known_at(cutoff, label_window(hour)?)?;
            match temperatures(hour, cutoff, hut, &known, &none) {
                Ok(found) => truths.extend(found),
                Err(LabelError::WindowOpen(_)) => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(past_errors(inputs, COLD_PLACE, &past, &truths, &rejected))
    }
}

/// Whether the evening was written down by this trial and not by another one.
fn is_ours(entries: &[Fixed], trial: &str) -> bool {
    let mut entries = entries.iter().map(|one| &one.entry);
    entries.any(|one| matches!(one, OutingEntry::Evening(one) if one.trial == trial))
}

/// The stores create themselves, a mistake in the path must not leave empty ones.
fn check_state(root: &Path, names: &[&str]) -> Result<(), String> {
    let absent = |name: &&&str| !root.join(name).is_dir();
    let Some(name) = names.iter().find(absent) else {
        return Ok(());
    };
    let dir = root.join(name);
    Err(if *name == DIRECTORY {
        format!(
            "{}: no outings yet, the server calculates them with --window-eval in shadow",
            dir.display()
        )
    } else {
        format!("{}: there is no such state", dir.display())
    })
}

/// Of a closed hour. Nothing when the hour was not closed, and it will not be any more.
fn snapshot_of(store: &SnapshotStore, cutoff: UtcHour) -> Result<Option<Sha256Digest>, StoreError> {
    match store.load(cutoff) {
        Ok(snapshot) => store.save(&snapshot).map(Some),
        Err(StoreError::Io { source, .. }) if source.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Fields of a run of IFS as they are known at a cutoff.
fn known(
    catalog: &Catalog,
    cutoff: UtcHour,
    run: UtcSecond,
) -> Result<Vec<Available>, Box<dyn Error>> {
    let mut known = catalog.known_at(cutoff, &IFS_ENSEMBLE.parse()?, (run, run))?;
    known.append(&mut catalog.known_at(cutoff, &IFS_COLUMN.source.parse()?, (run, run))?);
    Ok(known)
}

/// Keeps the values of the run and reads them back: the first set of the evening counts,
/// even when the same code would find another one now.
fn inputs(
    ((cutoff, snapshot), local): (Closed, UtcOffset),
    run: UtcSecond,
    (catalog, store): (&Catalog, &SnapshotStore),
    log: &mut ForecastLog,
    now: &impl Fn() -> Option<UtcInstant>,
) -> Result<Inputs, Box<dyn Error>> {
    let known = known(catalog, cutoff, run)?;
    let ensemble = IFS_ENSEMBLE.parse()?;
    let first = known.iter().find(|one| one.record.key.source == ensemble);
    let Some(first) = first else {
        return Ok(Err(format!("no fields of the run of {run}")));
    };
    let geometry = catalog.geometry(first.record.geometry)?;
    let Some(node) = node(&geometry) else {
        return Ok(Err("the grid has another node there".to_owned()));
    };
    let found = match OutingInputs::read(&known, (cutoff, local), run, (&geometry, node), store) {
        Ok(found) => found,
        Err(error @ OutingError::UnknownMember(..)) => return Ok(Err(error.to_string())),
        Err(error) => return Err(error.into()),
    };
    found.keep(log, snapshot, now)?;
    let kept = OutingInputs::kept(log, cutoff, (geometry.id(), node))?;
    Ok(Ok(kept.ok_or("the values have not been kept")?))
}

fn node(geometry: &Geometry) -> Option<u32> {
    let is_near = |one: f64, other: f64| (one - other).abs() < 1e-6;
    let mut nodes = geometry.nodes().iter();
    let found = nodes.find(|one| is_near(one.lat, NODE[0]) && is_near(one.lon, NODE[1]));
    found.map(|one| one.index)
}

/// Of the files in a directory and below it.
fn size(dir: &Path) -> io::Result<u64> {
    let mut total = 0;
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let metadata = entry.metadata()?;
        total += if metadata.is_dir() {
            size(&entry.path())?
        } else {
            metadata.len()
        };
    }
    Ok(total)
}

#[cfg(test)]
mod tests;
