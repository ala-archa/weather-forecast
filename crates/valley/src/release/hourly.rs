//! Releases of the running server, one for every closed hour.
//!
//! They are calculated on their own thread, so that neither the hours nor the delivery wait
//! for them. The outbox takes a finished release in one step: whatever happens before it, no
//! part of the release is kept and its number stays free.

use std::error::Error;
use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread;

use ala::config::{LabRun, Loaded, ValleySettings};
use ala::core::Relief;
use ala::domain::{Seq, UtcHour, UtcInstant};
use ala::geo::CELLS;
use ala::node::{SharedClock, log};
use ala::store::{Catalog, ReleaseReader, ReleaseStore, SnapshotStore, read_bounded};

use super::cells::{Ground, Surroundings};
use super::{Built, build, ground, relief};
use crate::diary::Diary;
use crate::outbox_of;

/// Unfinished release, below the state directory.
const UNFINISHED: &str = "calculation";

/// Starts the thread, it takes the closed hours in their order. The numbers of the releases
/// are larger than `node_high_water` as well, that is what the hut has accepted.
pub fn start(
    config: &Loaded<ValleySettings>,
    outbox: ReleaseStore,
    node_high_water: Arc<AtomicU64>,
) -> Result<Sender<UtcHour>, Box<dyn Error>> {
    let (root, mode) = (&config.node.root, config.node.mode);
    let worker = Worker {
        ground: match &config.lab {
            Some(lab) => ground_of_stand(lab)?,
            None => ground(&config.node.terrain.geodata_dir, &config.project)?,
        },
        relief: relief(config)?,
        store: SnapshotStore::open(root, mode)?,
        catalog: Catalog::open(root, mode)?,
        reader: ReleaseReader::new(outbox_of(&config.node)),
        outbox,
        node_high_water,
        diary: Diary::open(root),
        clock: SharedClock::open(config)?,
        unfinished: root.join(UNFINISHED),
        config: config.clone(),
    };
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("releases".to_owned())
        .spawn(move || worker.run(&receiver))?;
    Ok(sender)
}

/// The surface that is prepared for the stand.
fn ground_of_stand(lab: &LabRun) -> Result<Ground, Box<dyn Error>> {
    let read = |path: &PathBuf, bytes: usize| {
        let contents = read_bounded(path, bytes as u64);
        let contents = contents.map_err(|error| format!("{}: {error}", path.display()))?;
        if contents.len() == bytes {
            Ok(contents)
        } else {
            Err(format!("{} does not cover the grid", path.display()))
        }
    };
    let heights = read(&lab.terrain, CELLS * size_of::<f32>())?;
    let heights = heights.as_chunks().0.iter();
    let heights = heights.map(|bytes| f32::from_le_bytes(*bytes));
    let heights = heights.map(|height| height.is_finite().then_some(height.into()));
    Ok(Ground::new(heights, &read(&lab.ice, CELLS)?)?)
}

struct Worker {
    config: Loaded<ValleySettings>,
    ground: Ground,
    relief: Option<Relief>,
    store: SnapshotStore,
    catalog: Catalog,
    outbox: ReleaseStore,
    reader: ReleaseReader,
    node_high_water: Arc<AtomicU64>,
    diary: Diary,
    clock: Arc<SharedClock>,
    unfinished: PathBuf,
}

impl Worker {
    fn run(mut self, closed: &Receiver<UtcHour>) {
        while let Ok(first) = closed.recv() {
            // Only the last hour is worth it when the previous one has taken too long.
            let cutoff = closed.try_iter().last().unwrap_or(first);
            match self.release(cutoff) {
                Ok(Some((built, ready_at))) => {
                    let late = ready_at.nanos_since(cutoff.start().into()) / 1_000_000_000;
                    log(
                        "forecast",
                        format_args!("{built}, ready {late} s after the hour"),
                    );
                }
                Ok(None) => log(
                    "forecast",
                    format_args!("the release from {cutoff} is already there"),
                ),
                // The previous release stays, and its age tells the truth.
                Err(error) => log(
                    "forecast",
                    format_args!("no release from {cutoff}: {error}"),
                ),
            }
        }
    }

    /// Calculates the release of a closed hour and hands it over to the delivery, unless
    /// the hour or a later one has it already.
    fn release(&mut self, cutoff: UtcHour) -> Result<Option<(Built, UtcInstant)>, Box<dyn Error>> {
        // One that has been damaged since the start does not keep the next one away.
        if let Ok(Some(active)) = self.reader.active()
            && active.manifest().release().anchor >= cutoff
        {
            // The server may have stopped between the release and its event.
            self.diary
                .note_release(active.manifest(), now(&self.clock)?);
            return Ok(None);
        }
        // Left by a process that was stopped.
        match fs::remove_dir_all(&self.unfinished) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                return Err(format!("{}: {error}", self.unfinished.display()).into());
            }
            _ => {}
        }
        let last = || {
            let here = self.outbox.state()?.high_water;
            // After the database is lost here, the hut still knows its numbers.
            let there = self.node_high_water.load(Ordering::Relaxed);
            Ok((Seq::try_from(here.max(there) + 1)?, now(&self.clock)?))
        };
        let built = build(
            &self.config,
            (&self.store, &self.catalog),
            Surroundings {
                ground: &self.ground,
                relief: self.relief.as_ref(),
            },
            cutoff,
            &self.unfinished,
            last,
        )?;
        let imported =
            now(&self.clock).and_then(|now| Ok(self.outbox.import(&self.unfinished, now)?));
        // A failure here only leaves the files until the next hour.
        let _ = fs::remove_dir_all(&self.unfinished);
        imported?;
        let ready_at = now(&self.clock)?;
        self.diary.note_release(&built.manifest, ready_at);
        Ok(Some((built, ready_at)))
    }
}

fn now(clock: &SharedClock) -> Result<UtcInstant, Box<dyn Error>> {
    Ok(clock.trusted().ok_or("the time is not known")?)
}
