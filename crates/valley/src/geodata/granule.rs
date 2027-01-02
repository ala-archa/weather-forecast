//! Granules of VIIRS, read from their whole files.
//!
//! The library below does not refuse a damaged file, it may stop the whole program. So a
//! file comes here only complete and in the version that the archive has listed, and only
//! a command that runs apart from the server reads it.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use gdal::raster::{Group, MDArray};
use gdal::vsi::create_mem_file_from_ref;
use gdal::{Dataset, DatasetOptions, GdalOpenFlags};

use ala::geo::Bounds;
use ala::ingest::{Field, GranuleName, LATITUDE, LONGITUDE, Place, Window};

use super::{GeoError, configure, wrong};

static NEXT_FILE: AtomicU64 = AtomicU64::new(0);

/// Reads the pixels around the area as they are in the file. Nothing when no pixel is
/// inside of it.
pub fn read_granule(
    uri: &str,
    bytes: &mut [u8],
    name: &GranuleName,
    area: Bounds,
) -> Result<Option<Window>, GeoError> {
    let uri = Path::new(uri);
    let failed = GeoError::gdal(uri);
    configure().map_err(&failed)?;
    let number = NEXT_FILE.fetch_add(1, Ordering::Relaxed);
    let path = format!("/vsimem/granule-{number}.nc");
    let _memory = create_mem_file_from_ref(&path, bytes).map_err(&failed)?;
    let options = DatasetOptions {
        open_flags: GdalOpenFlags::GDAL_OF_MULTIDIM_RASTER | GdalOpenFlags::GDAL_OF_VERBOSE_ERROR,
        allowed_drivers: Some(&["HDF5"]),
        ..DatasetOptions::default()
    };
    let file = Dataset::open_ex(&path, options).map_err(&failed)?;
    let group = file.root_group().map_err(&failed)?;
    let satellite = group.attribute("satellite_name").map_err(&failed)?;
    if satellite.read_as_string() != name.satellite.to_string() {
        return Err(wrong(uri, "it is of another satellite"));
    }

    let size = name.product.size();
    let whole = Place {
        first_row: 0,
        first_col: 0,
        rows: size.0,
        cols: size.1,
    };
    let read = |field: &Field, place| values(uri, &group, field, size, place);
    let (lat, lon) = (read(&LATITUDE, whole)?, read(&LONGITUDE, whole)?);
    let Some(place) = Place::around(area, &lat, &lon, size.1) else {
        return Ok(None);
    };
    let fields = [LATITUDE, LONGITUDE];
    let fields = fields.iter().chain(name.product.fields());
    let fields = fields.map(|field| Ok((field.name.to_owned(), read(field, place)?)));
    Ok(Some(Window {
        place,
        fields: fields.collect::<Result<_, GeoError>>()?,
    }))
}

fn values(
    uri: &Path,
    group: &Group<'_>,
    field: &Field,
    (rows, cols): (usize, usize),
    place: Place,
) -> Result<Vec<f32>, GeoError> {
    let failed = GeoError::gdal(uri);
    let options = Default::default();
    let array: MDArray<'_> = group.open_md_array(field.name, options).map_err(&failed)?;
    let refuse = |what: &str| {
        Err(wrong(
            uri,
            format!("{} of {} is not known", what, field.name),
        ))
    };
    if array.unit() != field.unit {
        return refuse("the unit");
    }
    if array.no_data_value_as_double() != Some(field.fill) {
        return refuse("the mark of absent values");
    }
    let sizes = array.dimensions().map_err(&failed)?;
    let sizes: Vec<usize> = sizes.iter().map(|one| one.size()).collect();
    // Quality of the phase has a third dimension of a single layer.
    let is_known = match sizes.as_slice() {
        [first, second, rest @ ..] => {
            (*first, *second) == (rows, cols) && rest.iter().all(|one| *one == 1)
        }
        _ => false,
    };
    if !is_known {
        return refuse("the size");
    }
    let (mut start, mut count) = (vec![0; sizes.len()], vec![1; sizes.len()]);
    for (one, first) in start.iter_mut().zip([place.first_row, place.first_col]) {
        *one = first as u64;
    }
    for (one, size) in count.iter_mut().zip([place.rows, place.cols]) {
        *one = size;
    }
    let mut values: Vec<f32> = array.read_as(start, count).map_err(&failed)?;
    // The archive has heights whose error is not a number, it is as absent as the others.
    for value in values.iter_mut().filter(|value| value.is_nan()) {
        *value = field.fill as f32;
    }
    if values.iter().any(|value| !value.is_finite()) {
        return refuse("a value");
    }
    Ok(values)
}
