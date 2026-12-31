//! Report on how well 650 and 550 hPa of GFS follow from the levels around them, out of
//! the runs that are already in the catalog. Changes nothing and asks nobody for data.
//!
//! withheld_levels <root of the valley> <closed cutoff> <first run> <last run>

use std::error::Error;
use std::path::Path;

use ala::core::{ErrorSizes, WITHHELD};
use ala::domain::{Mode, UtcHour, UtcSecond};
use ala::ingest::{GFS_COLUMN, restore_levels};
use ala::store::{Catalog, SnapshotStore};

/// The hut.
const PLACE: (f64, f64) = (42.534_94, 74.528_937);

/// Matters only for what is written, and nothing is written here.
const MODE: Mode = Mode::Shadow;

fn main() -> Result<(), Box<dyn Error>> {
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    let [root, cutoff, first, last] = arguments.as_slice() else {
        return Err("give the root, a closed cutoff, the first and the last run".into());
    };
    let root = Path::new(root);
    if !root.join("catalog").is_dir() {
        return Err("there is no catalog below the root".into());
    }
    let runs: (UtcSecond, UtcSecond) = (first.parse()?, last.parse()?);
    let catalog = Catalog::open(root, MODE)?;
    let store = SnapshotStore::open(root, MODE)?;
    let source = GFS_COLUMN.source.parse()?;
    let known = catalog.known_at(cutoff.parse::<UtcHour>()?, &source, runs)?;
    let newest = known.iter().max_by_key(|one| one.record.key.run);
    let newest = newest.ok_or("no fields of GFS were known at the cutoff")?;
    let geometry = catalog.geometry(newest.record.geometry)?;
    let node = geometry.nearest(PLACE.0, PLACE.1);
    let node = node.ok_or("the geometry is empty")?;
    println!("node {} at {} {}", node.index, node.lat, node.lon);
    let found = restore_levels(&GFS_COLUMN, &known, (&geometry, node.index), &store)?;
    for ((hidden, around), errors) in WITHHELD.iter().zip(&found) {
        println!("{hidden} hPa out of {around:?}");
        println!("  temperature, C: {}", line(&errors.temperature));
        println!("  speed, m/s: {}", line(&errors.speed));
        println!("  vector, m/s: {}", line(&errors.vector));
        for (what, reasons) in [
            ("temperature", &errors.no_temperature),
            ("wind", &errors.no_wind),
        ] {
            for (reason, count) in reasons {
                println!("  no {what}, {count}: {reason}");
            }
        }
    }
    Ok(())
}

fn line(errors: &ErrorSizes) -> String {
    match errors.mean() {
        Some(mean) => format!(
            "{mean:.3} on average of {}, up to {:.3}",
            errors.count, errors.largest
        ),
        None => "nothing to compare".to_owned(),
    }
}
