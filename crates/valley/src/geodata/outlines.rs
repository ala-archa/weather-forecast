//! Outlines of glaciers from the Randolph Glacier Inventory.

use std::collections::HashSet;
use std::path::Path;

use gdal::vector::{Geometry, LayerAccess, OGRwkbGeometryType};
use gdal::{Dataset, DatasetOptions, GdalOpenFlags};

use ala::geo::{LonLat, ProjectionError, Utm, Zone};

use super::raster::Raster;
use super::{GeoError, WGS84_EPSG, wrong};

const KINDS: [OGRwkbGeometryType::Type; 2] = [
    OGRwkbGeometryType::wkbPolygon,
    OGRwkbGeometryType::wkbMultiPolygon,
];

/// Outline of one glacier.
#[derive(Debug)]
pub struct Glacier {
    /// Day of the picture it was drawn from.
    pub day: String,
    /// Every polygon is an outer ring and its holes.
    pub polygons: Vec<Vec<Vec<Utm>>>,
}

impl Glacier {
    /// Reads outlines that have been selected by the extent of the surface into metres of a
    /// zone. Whoever asks decides whether there may be none.
    pub fn read_all(path: &Path, surface: &Raster, zone: Zone) -> Result<Vec<Self>, GeoError> {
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
        // Such a file does not even have the names of the fields.
        if layer.feature_count() == 0 {
            return Ok(Vec::new());
        }
        let code = layer.spatial_ref().and_then(|one| one.auth_code().ok());
        if code != i32::try_from(WGS84_EPSG).ok() {
            return Err(wrong(path, "it is not in degrees of WGS84"));
        }
        let field = |name| layer.defn().field_index(name).map_err(&failed);
        let (id, date) = (field("rgi_id")?, field("src_date")?);
        let mut ids = HashSet::new();
        let mut glaciers = Vec::new();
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
            let polygons = if outline.geometry_type() == OGRwkbGeometryType::wkbPolygon {
                vec![rings(outline, zone)]
            } else {
                let parts = 0..outline.geometry_count();
                parts
                    .map(|part| rings(&outline.get_geometry(part), zone))
                    .collect()
            };
            let polygons: Result<_, _> = polygons.into_iter().collect();
            glaciers.push(Self {
                day: day.to_owned(),
                polygons: polygons.map_err(|error| wrong(path, format!("{name}: {error}")))?,
            });
            if !ids.insert(name) {
                return Err(wrong(path, "a glacier is repeated"));
            }
        }
        Ok(glaciers)
    }
}

/// Corners of one polygon in the system of the product.
fn rings(polygon: &Geometry, zone: Zone) -> Result<Vec<Vec<Utm>>, ProjectionError> {
    let ring = |index| {
        let mut points = Vec::new();
        polygon.get_geometry(index).get_points(&mut points);
        let place = |(lon, lat, _)| LonLat { lon, lat }.in_zone(zone);
        points.into_iter().map(place).collect()
    };
    (0..polygon.geometry_count()).map(ring).collect()
}

fn is_day(text: &str) -> bool {
    format!("{text}T00:00:00Z")
        .parse::<ala::domain::UtcSecond>()
        .is_ok()
}
