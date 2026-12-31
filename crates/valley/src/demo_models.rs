//! Synthetic runs of a model on the test stand. They come with the delay of the real ones
//! and are kept in the same catalog, so the forecast does not know the difference.

use std::error::Error;
use std::path::Path;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use ala::config::{Loaded, ValleySettings};
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Message, Origin, SurfaceNode,
    UtcInstant, UtcSecond,
};
use ala::ingest::{Decoder, DemoDecoder, Excerpt, LocalItem, LocalSource};
use ala::node::{SharedClock, log};
use ala::store::{Catalog, SnapshotStore};

/// Between the start of a run and its arrival.
const DELAY_S: i64 = 5 * 3600;
const PERIOD: Duration = Duration::from_secs(1);
/// Height of the model surface at the nodes of all other fields.
const SURFACE: &str = "orog";
const NAME: &str = "demo-models";

/// Starts the thread. Without the files there are no runs, and nothing else is wrong.
pub fn start(config: &Loaded<ValleySettings>, dir: &Path) -> Result<(), Box<dyn Error>> {
    let read = || -> Result<Vec<(UtcSecond, LocalItem)>, Box<dyn Error>> {
        let items = LocalSource::new(dir).read()?.into_iter();
        // The key of a run is its start.
        items
            .map(|item| Ok((item.record.key.to_string().parse()?, item)))
            .collect()
    };
    let mut runs = match read() {
        Ok(runs) => runs,
        Err(error) => {
            log(NAME, format_args!("there are no runs: {error}"));
            return Ok(());
        }
    };
    let mut store = Store {
        objects: SnapshotStore::open(&config.node.root, config.node.mode)?,
        catalog: Catalog::open(&config.node.root, config.node.mode)?,
        clock: SharedClock::open(config)?,
    };
    thread::Builder::new()
        .name(NAME.to_owned())
        .spawn(move || {
            while !runs.is_empty() {
                runs.retain(|(run, item)| !store.take_if_due(*run, item));
                thread::sleep(PERIOD);
            }
        })?;
    Ok(())
}

struct Store {
    objects: SnapshotStore,
    catalog: Catalog,
    clock: Arc<SharedClock>,
}

impl Store {
    /// Tells whether nothing is left to do for the run.
    fn take_if_due(&mut self, run: UtcSecond, item: &LocalItem) -> bool {
        let Some(now) = self.clock.trusted() else {
            return false;
        };
        if run.checked_add(DELAY_S).is_ok_and(|due| now < due.into()) {
            return false;
        }
        let source = &item.record.source;
        match self.take(run, item, now) {
            Ok(count) => log(NAME, format_args!("{source} of {run}: {count} fields")),
            Err(error) => log(NAME, format_args!("{source} of {run} is refused: {error}")),
        }
        true
    }

    fn take(
        &mut self,
        run: UtcSecond,
        item: &LocalItem,
        received_at: UtcInstant,
    ) -> Result<usize, Box<dyn Error>> {
        let messages = DemoDecoder.decode(&item.content)?;
        let (surface, fields): (Vec<_>, Vec<_>) = messages
            .iter()
            .partition(|message| message.variable == SURFACE);
        let geometry = geometry(surface.first().ok_or("the surface is absent")?)?;
        let mut records = Vec::with_capacity(fields.len());
        for message in fields {
            if message.run != run {
                return Err("a field belongs to another run".into());
            }
            let contents = Excerpt::new(0.0, values(message, &geometry)?)?.encode()?;
            records.push(FieldRecord {
                key: FieldKey {
                    source: item.record.source.clone(),
                    access: Access::NativeGrib,
                    grid: "demo".to_owned(),
                    place: geometry.place(),
                    run,
                    member: message.member,
                    variable: message.variable.clone(),
                    level: message.level,
                    timing: message.timing,
                },
                geometry: geometry.id(),
                unit: message.unit,
                model_version: None,
                parser: "demo-1".to_owned(),
                uri: "demo:models".to_owned(),
                published_at: None,
                first_seen: received_at,
                received_at,
                decoded_at: self.clock.trusted().ok_or("the time is not known")?,
                sha256: self.objects.put_object(&contents)?,
                bytes: contents.len() as u64,
                rejection: None,
            });
        }
        self.catalog.put_geometry(&geometry)?;
        let clock = &self.clock;
        self.catalog
            .admit(Origin::Demo, &records, || clock.trusted())?;
        Ok(records.len())
    }
}

fn geometry(surface: &Message) -> Result<Geometry, Box<dyn Error>> {
    let nodes = surface.nodes.iter().map(|node| SurfaceNode {
        index: node.index,
        lat: node.lat,
        lon: node.lon,
        surface_m: node.value.usable().copied(),
    });
    Ok(Geometry::new(nodes.collect(), HeightCorrection::None)?)
}

/// Values of a field in the order of the nodes.
fn values(message: &Message, geometry: &Geometry) -> Result<Vec<Option<f32>>, String> {
    let is_same = message.nodes.len() == geometry.nodes().len()
        && message
            .nodes
            .iter()
            .zip(geometry.nodes())
            .all(|(one, other)| {
                (one.index, one.lat, one.lon) == (other.index, other.lat, other.lon)
            });
    if !is_same {
        return Err(format!("{} has other nodes", message.variable));
    }
    let values = message.nodes.iter();
    let values = values.map(|node| node.value.usable().map(|value| *value as f32));
    Ok(values.collect())
}
