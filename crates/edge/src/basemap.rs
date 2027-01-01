//! Background of the map, made by `tools/basemap.py`: terrain, paths, waters and names.

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use ala::config::{Area, EdgeSettings, Loaded};
use ala::geo::Zone;
use axum::body::Bytes;
use serde::Deserialize;
use serde_json::json;

use crate::observe::camera::jpeg;
use crate::place::Place;

const BASE: &str = "base.json";
const RELIEF: &str = "relief.jpg";
/// Phones read both through the network of the hut. The built-in ones have 0.5 and 0.2 MB.
const MAX_BASE: u64 = 2 << 20;
const MAX_RELIEF: u64 = 1 << 20;
const MAX_SIDE_M: i32 = 100_000;

const BUILT_IN: [&[u8]; 2] = [
    include_bytes!("../web/terrain/base.json"),
    include_bytes!("../web/terrain/relief.jpg"),
];

/// Files as the page reads them.
pub struct Basemap {
    pub base: Bytes,
    pub relief: Option<Bytes>,
}

impl Basemap {
    /// The background of the settings or the built-in one, only if it lies exactly under the
    /// area. Otherwise the forecast would seem to be at other places.
    pub fn open(config: &Loaded<EdgeSettings>) -> Result<Self, Box<dyn Error>> {
        let area = &config.project.area;
        let Some(dir) = &config.node.map.basemap_dir else {
            let [base, relief] = BUILT_IN.map(Bytes::from_static);
            return Self::checked(base, relief, area)
                .map_err(|error| format!("the built-in one: {error}").into());
        };
        let found = || {
            let base = read(&dir.join(BASE), MAX_BASE)?;
            let relief = read(&dir.join(RELIEF), MAX_RELIEF)?;
            Self::checked(base, relief, area)
        };
        found().map_err(|error| format!("{}: {error}", dir.display()).into())
    }

    fn checked(base: Bytes, relief: Bytes, area: &Area) -> Result<Self, Box<dyn Error>> {
        let parsed: Base =
            serde_json::from_slice(&base).map_err(|error| format!("{BASE}: {error}"))?;
        (parsed.check(area)).map_err(|error| format!("{BASE}: {error}"))?;
        let picture = jpeg::examine(&relief).map_err(|error| format!("{RELIEF}: {error}"))?;
        let [width, height] = parsed.size.map(i64::from);
        // One pixel of difference comes from rounding.
        let skew = i64::from(picture.width) * height - i64::from(picture.height) * width;
        if skew.abs() > width.max(height) {
            return Err(format!("{RELIEF}: has another shape than {width}x{height} m").into());
        }
        Ok(Self {
            base,
            relief: Some(relief),
        })
    }

    /// Nothing but the station, for an area without a background.
    pub fn blank(place: &Place<'_>) -> Self {
        let (grid, station) = (&place.grid, &place.station);
        let (width, height) = (grid.cols * grid.cell_m, grid.rows * grid.cell_m);
        let middle = |index: u32| index * grid.cell_m + grid.cell_m / 2;
        let base = json!({
            "blank": true,
            "size": [width, height],
            "area": [0, 0, width],
            "layers": {},
            "points": [[
                "hut",
                station.name,
                station.elevation_m.round().to_string(),
                middle(station.col),
                height - middle(station.row),
            ]],
        });
        Self {
            base: base.to_string().into(),
            relief: None,
        }
    }
}

fn read(path: &Path, limit: u64) -> Result<Bytes, Box<dyn Error>> {
    let name = path.file_name().unwrap_or_default().display();
    let read = || {
        // Opening a pipe would wait for its other end.
        if !fs::metadata(path)?.is_file() {
            return Err("is not a file".into());
        }
        let mut bytes = Vec::new();
        File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(format!("is larger than {} MiB", limit >> 20).into());
        }
        Ok(bytes.into())
    };
    read().map_err(|error: Box<dyn Error>| format!("{name}: {error}").into())
}

/// What the page expects, in metres from the south-western corner. A line is told by steps.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Base {
    /// To the east and to the north.
    size: [i32; 2],
    /// The south-western corner in the coordinates of the grid.
    origin: [i32; 2],
    /// Zone of these coordinates, left out in the first one.
    epsg: Option<u32>,
    /// Western and southern edge of the forecast and its side.
    area: [i32; 3],
    layers: BTreeMap<Layer, Vec<Shape>>,
    /// Kind, name, height, place.
    #[expect(dead_code, reason = "only the page reads them")]
    points: Vec<(Point, String, Option<String>, i32, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Layer {
    Ice,
    Scree,
    Wood,
    Scrub,
    Lake,
    Building,
    Contour,
    Contour200,
    Ridge,
    Cliff,
    Stream,
    River,
    Road,
    Path,
}

impl Layer {
    fn is_filled(self) -> bool {
        use Layer::{Building, Ice, Lake, Scree, Scrub, Wood};
        matches!(self, Ice | Scree | Wood | Scrub | Lake | Building)
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Shape {
    Line(Vec<i32>),
    Rings(Vec<Vec<i32>>),
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Point {
    Hut,
    Peak,
    Camp,
    Pass,
    Fall,
}

impl Base {
    fn check(&self, area: &Area) -> Result<(), String> {
        let ([width, height], [left, bottom, side]) = (self.size, self.area);
        if ![width, height]
            .iter()
            .all(|one| (1..=MAX_SIDE_M).contains(one))
        {
            return Err(format!("size must be 1 to {MAX_SIDE_M} m"));
        }
        let [width, height, left, bottom, side] =
            [width, height, left, bottom, side].map(i64::from);
        if left < 0 || bottom < 0 || side < 1 || left + side > width || bottom + side > height {
            return Err("the area of the forecast is not inside".to_owned());
        }
        let (epsg, own) = (self.epsg.unwrap_or(Zone::DEFAULT.epsg()), area.crs.epsg());
        if epsg != own {
            return Err(format!(
                "is made for EPSG:{epsg}, the settings have EPSG:{own}"
            ));
        }
        let [west, south] = self.origin.map(i64::from);
        let found = [west + left, south + bottom + side, side];
        let wanted = [area.west, area.north, area.cols * area.pixel_m].map(i64::from);
        if found != wanted {
            return Err(format!(
                "is made for the area with west, north and side {found:?}, the settings have {wanted:?}"
            ));
        }
        for (layer, shapes) in &self.layers {
            let is_right = |line: &Vec<i32>| line.len() >= 2 && line.len().is_multiple_of(2);
            let is_known = shapes.iter().all(|shape| match shape {
                Shape::Line(line) => !layer.is_filled() && is_right(line),
                Shape::Rings(rings) => layer.is_filled() && rings.iter().all(is_right),
            });
            if !is_known {
                return Err(format!("layer {layer:?} has a wrong shape"));
            }
        }
        Ok(())
    }
}
