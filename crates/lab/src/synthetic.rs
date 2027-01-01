//! A whole synthetic release for the grid of the product, by the formulas of the reference
//! generator of the specification.
//!
//! The ready release of the specification has a smaller grid. Cells that both grids share
//! have the same numbers here, a test of the format compares them.

use std::f64::consts::TAU;
use std::fs;
use std::path::Path;

use ala::domain::{Flags, Mode, Phase, Seq, SnowState};
use ala::geo::{CELLS, Cell, Grid, Zone};
use ala::wire::{
    Draft, Hour, HourField, Manifest, Packed, PlaneField, SourceRun, Static, StaticField,
};

use crate::Outcome;

/// Corner of the grid of `config/weather-forecast-project.yaml`.
pub const GRID: (u32, u32) = (459_531, 4_710_825);
/// Row and column of the first cell of the specification in this grid.
pub const SHIFT: u32 = 34;
/// Cells on a side of the grid of the specification.
pub const REFERENCE_SIDE: u32 = 167;
pub const STREAM: &str = "demo-area7-v1";

const ANCHOR: &str = "2026-01-01T00:00:00Z";
const GENERATED: &str = "2026-01-01T00:02:00Z";
const HOURS: u32 = 84;

/// Values of a cell at an hour after the anchor, in the order of the fields.
pub fn weather(hour: u32, cell: Cell, height: f64) -> [Option<f64>; 18] {
    let time = f64::from(hour);
    let day = ((time - 9.) * TAU / 24.).cos();
    let place = |index: u32| (f64::from(index) - f64::from(SHIFT)) / f64::from(REFERENCE_SIDE - 1);
    let (x, y) = (place(cell.col()), place(cell.row()));
    let front = ((time - 9. * x + 3. * y) / 6.).sin();
    let t = 0.2 + 4. * day + 1.2 * front - 0.006 * (height - 3370.);
    let (u, v) = (5. + 3. * front + 5. * y, -1.5 + 3. * day + 2. * x);
    let speed = u.hypot(v);
    let water = (front - 0.22).max(0.) * 2.;
    let phase = match t {
        _ if water < 0.005 => Phase::Dry,
        _ if t < 0.5 => Phase::Snow,
        _ if t > 1.5 => Phase::Rain,
        _ => Phase::Mixed,
    };
    let zero = 3370. + (0.2 + 4. * day + 1.2 * front) / 0.006;
    let (snowline, state) = if phase == Phase::Dry {
        (None, SnowState::Dry)
    } else {
        (Some(zero - 250.), SnowState::Found)
    };
    let kmh = speed * 3.6;
    let chill = (t <= 0. && kmh >= 5.).then(|| {
        let w = kmh.powf(0.16);
        13.12 + 0.6215 * t - 11.37 * w + 0.3965 * t * w
    });
    [
        Some(t),
        Some(u),
        Some(v),
        Some(1.35 * speed + 2.),
        Some(65. + 30. * front),
        Some(1013.25 * (-height / 8100.).exp()),
        Some(water),
        Some(f64::from(phase.code())),
        snowline,
        Some(zero),
        Some(55. + 40. * front),
        Some((0.46 + 0.43 * front) * 100.),
        Some((0.15 + 0.11 * front) * 100.),
        chill,
        Some(t - 1.6),
        Some(t + 1.6),
        Some(f64::from(state.code())),
        Some(f64::from(Flags::SYNTHETIC.code())),
    ]
}

/// Heights in metres and percents of ice, the files that the stand has as well.
pub struct Ground {
    heights: Vec<f64>,
    ice: Vec<u8>,
}

impl Ground {
    pub fn read(heights: &Path, ice: &Path) -> Outcome<Self> {
        let bytes = read(heights)?;
        let (values, rest) = bytes.as_chunks::<4>();
        let ice = read(ice)?;
        if values.len() != CELLS || !rest.is_empty() || ice.len() != CELLS {
            return Err(format!("{}: not of {CELLS} cells", heights.display()).into());
        }
        let heights = values.iter().map(|one| f32::from_le_bytes(*one).into());
        Ok(Self {
            heights: heights.collect(),
            ice,
        })
    }

    pub fn planes(&self) -> Outcome<Static> {
        let mut planes = Static::missing();
        for (cell, (height, ice)) in Grid::cells().zip(self.heights.iter().zip(&self.ice)) {
            planes.set(StaticField::Height, cell, Some(*height))?;
            planes.set(StaticField::Ice, cell, Some(f64::from(*ice)))?;
        }
        Ok(planes)
    }

    pub fn hour(&self, hour: u32) -> Outcome<Hour> {
        let mut planes = Hour::missing();
        for (cell, height) in Grid::cells().zip(&self.heights) {
            for (&field, value) in HourField::ALL.iter().zip(weather(hour, cell, *height)) {
                planes.set(field, cell, value)?;
            }
        }
        Ok(planes)
    }
}

/// The release in memory, the same bytes every time.
pub struct Release {
    pub manifest: Manifest,
    objects: Vec<Packed>,
}

impl Release {
    pub fn make(ground: &Ground) -> Outcome<Self> {
        let mut objects = vec![Packed::of_static(&ground.planes()?)?];
        for hour in 0..HOURS {
            objects.push(Packed::of_hour(hour, &ground.hour(hour)?)?);
        }
        let release = Draft {
            mode: Mode::Synthetic,
            stream: STREAM.parse()?,
            seq: Seq::FIRST,
            anchor: ANCHOR.parse()?,
            generated: GENERATED.parse()?,
            grid: Grid::new(Zone::DEFAULT, GRID.0, GRID.1),
            algorithm: "synthetic-v1".to_owned(),
            terrain: "cop30-demo-rgi7".to_owned(),
            wind: None,
            sources: vec![SourceRun {
                id: "synthetic".parse()?,
                init: ANCHOR.parse()?,
                ready: ANCHOR.parse()?,
            }],
        };
        let entries = objects.iter().map(|one| one.entry.clone()).collect();
        Ok(Self {
            manifest: Manifest::build(release, entries)?,
            objects,
        })
    }

    /// Writes `manifest.json` and the objects into a new directory.
    pub fn write(&self, dir: &Path) -> Outcome<()> {
        fs::create_dir(dir).map_err(|error| format!("{}: {error}", dir.display()))?;
        for one in &self.objects {
            fs::write(dir.join(format!("{}.zst", one.entry.id)), &one.bytes)?;
        }
        Ok(fs::write(dir.join("manifest.json"), self.manifest.body())?)
    }
}

fn read(path: &Path) -> Outcome<Vec<u8>> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()).into())
}
