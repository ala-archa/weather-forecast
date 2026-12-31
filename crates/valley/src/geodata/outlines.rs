//! Outlines of glaciers from the Randolph Glacier Inventory.

use std::collections::HashSet;
use std::path::Path;

use gdal::vector::{LayerAccess, OGRwkbGeometryType};
use gdal::{Dataset, DatasetOptions, GdalOpenFlags};

use super::raster::Raster;
use super::{GeoError, WGS84_EPSG, wrong};

const KINDS: [OGRwkbGeometryType::Type; 2] = [
    OGRwkbGeometryType::wkbPolygon,
    OGRwkbGeometryType::wkbMultiPolygon,
];

/// What is known about all outlines of a file.
#[derive(Debug, PartialEq, Eq)]
pub struct Outlines {
    pub count: usize,
    /// Days of the oldest and the newest picture.
    pub dates: (String, String),
}

impl Outlines {
    /// Reads outlines that have been selected by the extent of the surface.
    pub fn read(path: &Path, surface: &Raster) -> Result<Self, GeoError> {
        let failed = GeoError::gdal(path);
        let options = DatasetOptions {
            open_flags: GdalOpenFlags::GDAL_OF_VECTOR | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
            allowed_drivers: Some(&["GeoJSON"]),
            ..DatasetOptions::default()
        };
        let file = Dataset::open_ex(path, options).map_err(&failed)?;
        if file.layer_count() != 1 {
            return Err(wrong(path, "it has not one layer"));
        }
        let mut layer = file.layer(0).map_err(&failed)?;
        let code = layer.spatial_ref().and_then(|one| one.auth_code().ok());
        if code != i32::try_from(WGS84_EPSG).ok() {
            return Err(wrong(path, "it is not in degrees of WGS84"));
        }
        let field = |name| layer.defn().field_index(name).map_err(&failed);
        let (id, date) = (field("rgi_id")?, field("src_date")?);
        let mut ids = HashSet::new();
        let mut dates: Option<(String, String)> = None;
        for feature in layer.features() {
            let text = |field| feature.field_as_string(field).map_err(&failed);
            let name = text(id)?.ok_or_else(|| wrong(path, "a glacier has no name"))?;
            let outline = feature
                .geometry()
                .filter(|one| KINDS.contains(&one.geometry_type()))
                .filter(|one| !one.is_empty() && one.is_valid())
                .ok_or_else(|| wrong(path, format!("outline of {name} is broken")))?;
            // A file without a system is taken for degrees, so the place has to be checked.
            let place = outline.envelope();
            if !surface.touches(place.MinX, place.MaxX, place.MinY, place.MaxY) {
                return Err(wrong(path, format!("{name} is far from the area")));
            }
            // The time of the day is not known.
            let date = text(date)?.unwrap_or_default().replace('/', "-");
            let Some(day) = date.get(..10).filter(|day| is_day(day)) else {
                return Err(wrong(path, format!("{name} has no date")));
            };
            dates = Some(match dates {
                None => (day.to_owned(), day.to_owned()),
                Some((oldest, newest)) => (oldest.min(day.to_owned()), newest.max(day.to_owned())),
            });
            if !ids.insert(name) {
                return Err(wrong(path, "a glacier is repeated"));
            }
        }
        let dates = dates.ok_or_else(|| wrong(path, "it has no glaciers"))?;
        Ok(Self {
            count: ids.len(),
            dates,
        })
    }
}

fn is_day(text: &str) -> bool {
    format!("{text}T00:00:00Z")
        .parse::<ala::domain::UtcSecond>()
        .is_ok()
}
