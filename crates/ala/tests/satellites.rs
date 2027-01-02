//! Clouds and snow from satellites: what the values mean and when they are known.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::path::PathBuf;

use ala::domain::{Mode, Origin, Sha256Digest, UtcInstant};
use ala::geo::Bounds;
use ala::ingest::{
    GranuleName, IodcError, IodcProduct, LATITUDE, LONGITUDE, Place, Product, Satellite,
    ViirsError, Window, iodc_entry,
};
use ala::store::{Granule, Picture, SceneError, Scenes};
use serde_json::Value;

const SATELLITE: &str = "../../doc/ala-archa-spec-v1.2-temperature-addendum/reference/satellite";

fn at(text: &str) -> UtcInstant {
    text.parse().unwrap()
}

fn json(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SATELLITE);
    serde_json::from_slice(&std::fs::read(path.join(name)).unwrap()).unwrap()
}

/// The square of the research, it is not the area of the map.
fn square() -> Bounds {
    let (lat, lon) = (2.5 / 111.1, 2.5 / 82.15);
    Bounds {
        west: 74.528_937 - lon,
        south: 42.534_94 - lat,
        east: 74.528_937 + lon,
        north: 42.534_94 + lat,
    }
}

/// Puts the listed pixels of a reference file into one row.
fn window(reference: &Value) -> Window {
    let rows = reference["values"].as_array().unwrap();
    let mut fields = BTreeMap::new();
    for (number, name) in reference["columns"].as_array().unwrap().iter().enumerate() {
        let column: Option<Vec<f32>> = rows
            .iter()
            .map(|row| row[number].as_f64().map(|value| value as f32))
            .collect();
        if let Some(column) = column {
            fields.insert(name.as_str().unwrap().to_owned(), column);
        }
    }
    Window {
        place: Place {
            first_row: 0,
            first_col: 0,
            rows: 1,
            cols: rows.len(),
        },
        fields,
    }
}

/// One row of pixels in the middle of the square.
fn row(fields: &[(&str, &[f32])]) -> Window {
    let cols = fields[0].1.len();
    let mut fields: BTreeMap<String, Vec<f32>> = fields
        .iter()
        .map(|(name, values)| ((*name).to_owned(), values.to_vec()))
        .collect();
    fields.insert(LATITUDE.name.to_owned(), vec![42.53; cols]);
    fields.insert(LONGITUDE.name.to_owned(), vec![74.53; cols]);
    let place = Place {
        first_row: 0,
        first_col: 0,
        rows: 1,
        cols,
    };
    Window { place, fields }
}

fn values(product: Product, fields: &[(&str, &[f32])]) -> Vec<f64> {
    row(fields).sight(product, square()).unwrap().values
}

#[test]
fn name_tells_the_scan_and_the_version() {
    let name = "JRR-CloudMask_v3r2_j01_s202612300728220_e202612300729465_c202612300749020.nc";
    let read: GranuleName = name.parse().unwrap();
    assert_eq!(read.product, Product::CloudMask);
    assert_eq!(read.satellite, Satellite::Noaa20);
    assert_eq!(read.start, at("2026-12-30T07:28:22Z"));
    assert_eq!(read.end, at("2026-12-30T07:29:46.5Z"));
    assert_eq!(read.created, at("2026-12-30T07:49:02Z"));
    let other = name.replace("j01", "n21").parse::<GranuleName>().unwrap();
    assert_eq!(other.satellite, Satellite::Noaa21);

    let wrong = |from: &str, to: &str| name.replace(from, to).parse::<GranuleName>().unwrap_err();
    assert_eq!(
        wrong("v3r2", "v4r0"),
        ViirsError::Version("v4r0".to_owned())
    );
    for (from, to) in [
        ("j01", "npp"),
        ("CloudMask", "CloudDCOMP"),
        ("e202612300729465", "e202612300728210"),
        ("e202612300729465", "e202612300829465"),
        ("c202612300749020", "c202612300728000"),
        ("s202612300728220", "s20261230072822"),
        ("s202612300728220", "s202613300728220"),
        (".nc", ".nc.png"),
    ] {
        assert!(matches!(wrong(from, to), ViirsError::Name(_)), "{to}");
    }
}

#[test]
fn heights_of_the_research_are_read_with_their_quality() {
    let reference = json("viirs-parallax.json");
    let window = window(&reference);
    let original = window.sight(Product::CloudHeight, square()).unwrap();
    let rows = reference["values"].as_array().unwrap();
    assert_eq!(rows.len(), 32);
    // The clouds that the slanted sight has shown here and that are outside in truth.
    let gone = rows
        .iter()
        .filter(|row| row[10] == Value::Bool(false))
        .count();
    assert_eq!(original.pixels, 32 - gone);
    assert_eq!(original.values.len(), 9 - gone);
    assert!(
        original
            .values
            .iter()
            .all(|top| (3000.0..6000.0).contains(top))
    );

    let wide = Bounds {
        west: 74.0,
        south: 42.0,
        east: 75.0,
        north: 43.0,
    };
    let all = window.sight(Product::CloudHeight, wide).unwrap();
    assert_eq!((all.pixels, all.values.len()), (32, 9));
    let mut errors = window.fields["ZcError"].clone();
    errors.retain(|error| *error != -999.0);
    assert_eq!(errors.len(), 9);
}

#[test]
fn snow_of_the_research_is_a_part_and_absent_pixels_are_not_zeros() {
    let reference = json("viirs-snow.json");
    let sight = window(&reference)
        .sight(Product::SnowCover, square())
        .unwrap();
    let expected: Vec<f64> = reference["values"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row[4].as_f64().unwrap() / 100.0)
        .collect();
    assert_eq!(expected.len(), 7);
    assert_eq!(sight.values, expected);
    assert_eq!(sight.values[0], 0.13);
    // Hidden by a cloud, rejected and absent ones are pixels without a value.
    let fraction: &[f32] = &[13.0, -128.0, 40.0, 0.0, 101.0];
    let quality: &[f32] = &[0.0, 0.0, 110.0, 0.0, 0.0];
    let fields = [("SnowFraction", fraction), ("SnowFractionQuality", quality)];
    assert_eq!(values(Product::SnowCover, &fields), [0.13, 0.0]);
    assert_eq!(
        row(&fields)
            .sight(Product::SnowCover, square())
            .unwrap()
            .pixels,
        5
    );
}

#[test]
fn absent_and_bad_values_say_nothing() {
    let mask: &[f32] = &[0.0, 1.0, 2.0, 3.0, -128.0, 3.0, 4.0];
    let quality: &[f32] = &[0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0];
    let fields = [("CloudMask", mask), ("CloudMaskQualFlag", quality)];
    assert_eq!(values(Product::CloudMask, &fields), [0.0, 1.0, 2.0, 3.0]);

    // The adjusted top is there, the base is not.
    let base: &[f32] = &[3954.0, -999.0, 3954.0, 3954.0];
    let summary: &[f32] = &[0.0, 0.0, 2.0, 0.0];
    let detail: &[f32] = &[2.0, 2.0, 2.0, -128.0];
    let fields = [
        ("CldBaseHght", base),
        ("SummaryQC_Cloud_Base", summary),
        ("CldBaseQF", detail),
        ("CldTopHght_Adj", &[5000.0; 4]),
    ];
    assert_eq!(values(Product::CloudBase, &fields), [3954.0]);

    let phase: &[f32] = &[4.0, 4.0, -128.0];
    let quality: &[f32] = &[0.0, 5.0, 0.0];
    let fields = [("CloudPhase", phase), ("CloudPhaseFlag", quality)];
    assert_eq!(values(Product::CloudPhase, &fields), [4.0]);

    // A field that is not there is an error and not an absence of clouds.
    let fields = [("CloudMask", mask)];
    let missing = row(&fields).sight(Product::CloudMask, square());
    assert_eq!(missing, Err(ViirsError::Field("CloudMaskQualFlag")));
}

#[test]
fn cloud_is_looked_for_at_its_true_place() {
    let mut window = row(&[
        ("CldTopHght", &[5000.0, 6000.0, 7000.0]),
        ("CloudHgtQF", &[0.0; 3]),
        ("Latitude_Pc", &[42.53, 42.7, -999.0]),
        ("Longitude_Pc", &[74.53; 3]),
    ]);
    // The first one is seen beside the square and is above it.
    window.fields.get_mut("Latitude").unwrap()[0] = 42.7;
    let sight = window.sight(Product::CloudHeight, square()).unwrap();
    assert_eq!(sight.values, [5000.0, 7000.0]);
    assert_eq!((sight.pixels, sight.corrected), (2, 1));
}

#[test]
fn granule_beside_the_area_gives_no_pixels() {
    // Three rows of four pixels, 0.05 degrees between them.
    let pixels = |south: f32| -> (Vec<f32>, Vec<f32>) {
        let place = |index: usize| {
            (
                south + 0.05 * (index / 4) as f32,
                74.43 + 0.05 * (index % 4) as f32,
            )
        };
        (0..12).map(place).unzip()
    };
    let (lat, lon) = pixels(42.48);
    let place = Place::around(square(), &lat, &lon, 4).unwrap();
    assert_eq!((place.rows, place.cols), (3, 4));
    // They are near enough for the margin, but none is inside.
    let (lat, lon) = pixels(42.6);
    assert_eq!(Place::around(square(), &lat, &lon, 4), None);
    assert_eq!(Place::around(square(), &[-999.0; 4], &[-999.0; 4], 4), None);
}

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ala-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn granule(product: &str, decoded: &str) -> Granule {
    Granule {
        platform: "MSG2".to_owned(),
        product: product.to_owned(),
        id: format!("{product}-0315"),
        scan_start: at("2026-12-31T03:15:00Z"),
        scan_end: at("2026-12-31T03:27:40.051Z"),
        generated_at: at("2026-12-31T03:28:00Z"),
        updated_at: at("2026-12-31T03:28:44.675Z"),
        uri: "https://example.org/granule".to_owned(),
        etag: "one".to_owned(),
        size: 1,
        parser: "test-1".to_owned(),
        first_seen: at("2026-12-31T03:29:00Z"),
        received_at: at("2026-12-31T03:30:00Z"),
        decoded_at: at(decoded),
        sha256: Sha256Digest::of(product.as_bytes()),
        rejection: None,
    }
}

/// S01: the products of one scan come apart, and the one that is decoded a millisecond
/// after the cutoff is not there yet, whatever the catalog tells.
#[test]
fn product_is_known_after_it_was_decoded() {
    let root = Root::new("cycle");
    let mut granules = Scenes::<Granule>::open(&root.0, Mode::Shadow).unwrap();
    let mut admit = |one: &Granule| {
        let now = one.decoded_at;
        granules.admit(Origin::Live, one, || Some(now)).unwrap();
    };
    admit(&granule("mask", "2026-12-31T04:00:00Z"));
    admit(&granule("top", "2026-12-31T04:00:00.001Z"));
    let known = |cutoff: &str| -> Vec<String> {
        let cutoff = at(cutoff).second().try_into().unwrap();
        granules.close(cutoff).unwrap();
        let since = at("2026-12-31T00:00:00Z").second();
        let found = granules.known_at(cutoff, since).unwrap();
        found.into_iter().map(|one| one.scene.product).collect()
    };
    assert_eq!(known("2026-12-31T04:00:00Z"), ["mask"]);
    assert_eq!(known("2026-12-31T05:00:00Z"), ["mask", "top"]);
    // The end of the scan is its time.
    let from = |time: &str| granules.loaded(at(time).second()).unwrap().len();
    assert_eq!(from("2026-12-31T03:27:00Z"), 2);
    assert_eq!(from("2026-12-31T03:28:00Z"), 0);
}

#[test]
fn granule_from_the_future_or_from_nowhere_is_refused() {
    let good = granule("mask", "2026-12-31T04:00:00Z");
    let now = good.decoded_at;
    assert!(good.check(now).is_ok());
    let mut early = good.clone();
    early.scan_end = at("2026-12-31T03:30:00.001Z");
    let mut backwards = good.clone();
    backwards.scan_start = at("2026-12-31T03:28:00Z");
    let mut nameless = good.clone();
    nameless.id.clear();
    let mut unordered = good.clone();
    unordered.first_seen = at("2026-12-31T03:30:01Z");
    for wrong in [early, backwards, nameless, unordered] {
        assert!(matches!(wrong.check(now), Err(SceneError::Scene(_))));
    }
    // Another scan of the same product is another picture, not a version of this one.
    let mut next = good.clone();
    next.scan_start = at("2026-12-31T03:20:00Z");
    assert_ne!(next.identity(), good.identity());
}

#[test]
fn products_of_one_scan_are_found_by_its_nominal_time() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(SATELLITE);
    let text = std::fs::read_to_string(path.join("iodc.csv")).unwrap();
    let entries: Vec<_> = text
        .lines()
        .skip(1)
        .map(|line| {
            let parts: Vec<&str> = line.split(',').collect();
            let (start, end) = parts[2].split_once('/').unwrap();
            iodc_entry(parts[0], parts[1], (at(start), at(end))).unwrap()
        })
        .collect();
    let products: Vec<_> = entries.iter().map(|one| one.product).collect();
    let all = [
        IodcProduct::Radiances,
        IodcProduct::CloudMask,
        IodcProduct::CloudTop,
    ];
    assert_eq!(products, all);
    assert_eq!(entries[0].cycle.satellite, "MSG2");
    assert_eq!(
        entries[0].cycle.nominal,
        at("2026-12-31T03:15:00Z").second()
    );
    assert!(entries.iter().all(|one| one.cycle == entries[0].cycle));

    let mask = (
        "EO:EUM:DAT:MSG:CLM-IODC",
        "MSG2-SEVI-MSGCLMK-0100-0100-20261231033000Z-NA",
    );
    let entry = |collection, id, start, end| iodc_entry(collection, id, (at(start), at(end)));
    let (half, past) = ("2026-12-31T03:30:00Z", "2026-12-31T03:45:00.001Z");
    let next = entry(mask.0, mask.1, half, half).unwrap();
    assert_ne!(next.cycle, entries[0].cycle);
    assert!(matches!(
        entry(mask.0, mask.1, half, past),
        Err(IodcError::Interval(_))
    ));
    // The service over Europe and a product under a foreign name.
    for (collection, id) in [
        ("EO:EUM:DAT:MSG:CLM", mask.1),
        ("EO:EUM:DAT:MSG:CTH-IODC", mask.1),
    ] {
        let found = entry(collection, id, half, half);
        assert!(matches!(found, Err(IodcError::Unknown(_))));
    }
}
