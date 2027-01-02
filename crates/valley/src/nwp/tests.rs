// Clippy exempts only test functions, not the helpers they share.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::sync::Arc;

use serde::Deserialize;

use ala::config::{ValleySources, load_valley};
use ala::domain::{Mode, Sha256Digest, SourceUnit, UtcSecond};
use ala::geo::LonLat;
use ala::store::{Catalog, Limits, SnapshotStore, Traffic};

use super::emulator::area;
use super::grib::{Area, Field, GribError, Level, Parameter, read_message};
use super::index::{ByteRange, EcmwfKey, Index, IndexError, NoaaKey, Period};
use super::{Now, Statistic, icon, icon_bases, loaders, product, products, provider};
use crate::download::Downloader;

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/nwp/fixtures/"
);
/// Sizes of the original files are not known, these are larger than all offsets.
const FILE_BYTES: u64 = 2_000_000_000;

#[derive(Deserialize)]
struct Expected {
    file: String,
    offset: u64,
    length: u64,
    sha256: String,
    grib: Keys,
    nodes: Vec<Node>,
    wet_test_node: Option<Node>,
}

/// Names and values are those of ecCodes.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Keys {
    data_date: u32,
    data_time: u32,
    short_name: String,
    units: String,
    type_of_level: String,
    level: u32,
    step_type: String,
    start_step: u32,
    end_step: u32,
    grid_type: String,
    number_of_points: usize,
    perturbation_number: Option<u8>,
    packing_error: Option<f64>,
}

#[derive(Deserialize)]
struct Node {
    index: usize,
    lat: f64,
    lon: f64,
    value: f64,
}

fn fixture(name: &str) -> Vec<u8> {
    fs::read(format!("{FIXTURES}{name}")).unwrap()
}

fn expected() -> Vec<Expected> {
    let all: Vec<Expected> = serde_json::from_slice(&fixture("expected.json")).unwrap();
    assert_eq!(all.len(), 7);
    all
}

fn only_field(bytes: &[u8]) -> Field {
    let mut fields = read_message(bytes).unwrap();
    assert_eq!(fields.len(), 1);
    fields.remove(0)
}

fn time(text: &str) -> UtcSecond {
    text.parse().unwrap()
}

fn run() -> UtcSecond {
    time("2026-12-29T00:00:00Z")
}

fn noaa_key(parameter: &str, level: &str, period: Period) -> NoaaKey {
    NoaaKey {
        run: run(),
        parameter: parameter.to_owned(),
        level: level.to_owned(),
        period,
        member: None,
    }
}

fn period(statistic: Statistic, start_h: u32, end_h: u32) -> Period {
    Period {
        statistic,
        start_h,
        end_h,
    }
}

/// A field of the deterministic IFS.
fn ecmwf_key(parameter: &str, level: Option<u32>, step_h: u32) -> EcmwfKey {
    EcmwfKey {
        run: run(),
        step_h,
        class: "od".to_owned(),
        stream: "oper".to_owned(),
        kind: "fc".to_owned(),
        parameter: parameter.to_owned(),
        level_type: if level.is_some() { "pl" } else { "sfc" }.to_owned(),
        level,
        member: None,
    }
}

/// Finds a field of the fixtures the way a source would.
fn find(one: &Expected) -> ByteRange {
    let name = one.file.strip_suffix(".grib2").unwrap();
    let keys = &one.grib;
    if name.starts_with('g') {
        let index = Index::noaa(&fixture(&format!("{name}.idx")), Some(FILE_BYTES)).unwrap();
        let window = period(Statistic::Sum, keys.start_step, keys.end_step);
        index.find(&NoaaKey {
            member: keys.perturbation_number,
            ..noaa_key("APCP", "surface", window)
        })
    } else {
        let index = Index::ecmwf(&fixture(&format!("{name}.index")), Some(FILE_BYTES)).unwrap();
        let mut key = ecmwf_key("t", Some(600), keys.end_step);
        if name.starts_with("aifs") {
            key.class = "ai".to_owned();
        }
        if keys.perturbation_number.is_some() {
            key.stream = "enfo".to_owned();
            key.kind = "pf".to_owned();
            key.member = keys.perturbation_number;
        }
        index.find(&key)
    }
    .unwrap()
}

#[test]
fn real_messages_match_eccodes() {
    for one in expected() {
        let (name, keys) = (&one.file, &one.grib);
        let bytes = fixture(name);
        assert_eq!(Sha256Digest::of(&bytes).to_string(), one.sha256, "{name}");
        assert_eq!(bytes.len() as u64, one.length, "{name}");
        let place = ByteRange {
            offset: one.offset,
            length: one.length,
        };
        assert_eq!(find(&one), place, "{name}");

        let field = only_field(&bytes);
        assert_eq!((keys.data_date, keys.data_time), (20_261_229, 0));
        assert_eq!(field.run, run(), "{name}");
        let after = |hours: u32| run().checked_add(i64::from(hours) * 3600).unwrap();
        assert_eq!(field.start, after(keys.start_step), "{name}");
        assert_eq!(field.end, after(keys.end_step), "{name}");
        let statistic = match keys.step_type.as_str() {
            "accum" => Statistic::Sum,
            "instant" => Statistic::Instant,
            other => panic!("{other}"),
        };
        assert_eq!(field.statistic, statistic, "{name}");
        let (parameter, unit, unit_name) = match keys.short_name.as_str() {
            "tp" => ((0, 1, 8), SourceUnit::KilogramPerSquareMetre, "kg m**-2"),
            "t" => ((0, 0, 0), SourceUnit::Kelvin, "K"),
            other => panic!("{other}"),
        };
        let (discipline, category, number) = parameter;
        let parameter = Parameter {
            discipline,
            category,
            number,
        };
        assert_eq!((field.parameter, field.unit), (parameter, unit), "{name}");
        assert_eq!(keys.units, unit_name);
        let level = match keys.type_of_level.as_str() {
            "surface" => Level::Surface,
            "isobaricInhPa" => Level::Pressure(f64::from(keys.level) * 100.0),
            other => panic!("{other}"),
        };
        assert_eq!((field.level, field.level_to), (level, None), "{name}");
        assert_eq!(field.member, keys.perturbation_number, "{name}");
        assert_eq!(field.centre, if name.starts_with('g') { 7 } else { 98 });

        assert_eq!(keys.grid_type, "regular_ll");
        assert_eq!((field.grid.rows, field.grid.cols), (721, 1440), "{name}");
        assert_eq!(field.grid.earth_shape, 6, "{name}");
        assert!(field.value(keys.number_of_points - 1).is_some(), "{name}");
        assert_eq!(field.value(keys.number_of_points), None, "{name}");
        assert_eq!(field.grid.location(keys.number_of_points), None, "{name}");
        if let Some(error) = keys.packing_error {
            assert_eq!(field.packing_error, error, "{name}");
        }
        assert_eq!(one.nodes.len(), 4);
        for node in one.nodes.iter().chain(&one.wet_test_node) {
            let place = field.grid.location(node.index).unwrap();
            assert!((place.lat - node.lat).abs() < 1e-5, "{name} {place:?}");
            assert!((place.lon - node.lon).abs() < 1e-5, "{name} {place:?}");
            let value = f64::from(field.value(node.index).unwrap());
            assert!((value - node.value).abs() < 1e-4, "{name} {value}");
        }
    }
}

#[test]
fn sums_from_one_start_give_the_last_hours() {
    let last = |before: &str, after: &str, node| {
        let value = |name| only_field(&fixture(name)).value(node).unwrap();
        value(after) - value(before)
    };
    assert!((last("gfs071.grib2", "gfs072.grib2", 272_465) - 0.3125).abs() < 1e-4);
    assert!((last("gefs069.grib2", "gefs072.grib2", 312_784) - 0.3).abs() < 1e-4);
}

#[test]
fn longitudes_cross_the_antimeridian_and_greenwich() {
    let place = |name: &str, index| {
        let place = only_field(&fixture(name)).grid.location(index).unwrap();
        (place.lat, place.lon)
    };
    // NCEP starts at Greenwich and ECMWF on the other side.
    assert_eq!(place("gfs071.grib2", 0), (90.0, 0.0));
    assert_eq!(place("gfs071.grib2", 720), (90.0, -180.0));
    assert_eq!(place("gfs071.grib2", 1439), (90.0, -0.25));
    assert_eq!(place("ifs072.grib2", 0), (90.0, -180.0));
    assert_eq!(place("ifs072.grib2", 720), (90.0, 0.0));
    assert_eq!(place("ifs072.grib2", 721 * 1440 - 1), (-90.0, 179.75));
}

#[test]
fn needed_fields_of_gfs_are_in_its_index() {
    let index = Index::noaa(&fixture("gfs072.idx"), Some(FILE_BYTES)).unwrap();
    let now = period(Statistic::Instant, 72, 72);
    let window = |statistic| period(statistic, 66, 72);
    let mut ranges = Vec::new();
    for (parameter, level, period) in [
        ("TMP", "2 m above ground", now),
        ("DPT", "2 m above ground", now),
        ("PRES", "surface", now),
        ("UGRD", "10 m above ground", now),
        ("VGRD", "10 m above ground", now),
        ("GUST", "surface", now),
        ("APCP", "surface", window(Statistic::Sum)),
        // The same hours in days are another field.
        ("APCP", "surface", period(Statistic::Sum, 0, 72)),
        ("VIS", "surface", now),
        ("CAPE", "surface", now),
        ("TCDC", "entire atmosphere", now),
        ("TCDC", "entire atmosphere", window(Statistic::Mean)),
        ("DSWRF", "surface", window(Statistic::Mean)),
        ("HGT", "surface", now),
        ("TMAX", "2 m above ground", window(Statistic::Max)),
        ("TMIN", "2 m above ground", window(Statistic::Min)),
        ("TMP", "2 mb", now),
    ] {
        ranges.push(index.find(&noaa_key(parameter, level, period)).unwrap());
    }
    for level in [750, 700, 650, 600, 550, 500, 450, 400] {
        for parameter in ["TMP", "SPFH", "HGT", "UGRD", "VGRD"] {
            let key = noaa_key(parameter, &format!("{level} mb"), now);
            ranges.push(index.find(&key).unwrap());
        }
    }
    ranges.sort_by_key(|range| range.offset);
    assert!(ranges.is_sorted_by(|a, b| a.offset + a.length <= b.offset));

    let mut key = noaa_key("TMP", "2 m above ground", now);
    key.run = time("2026-12-29T06:00:00Z");
    assert!(matches!(index.find(&key), Err(IndexError::Missing(_))));
    key.run = run();
    key.member = Some(0);
    assert!(matches!(index.find(&key), Err(IndexError::Missing(_))));
}

#[test]
fn needed_fields_of_ecmwf_are_in_its_indexes() {
    let read = |name: &str| Index::ecmwf(&fixture(name), Some(FILE_BYTES)).unwrap();
    let ifs = read("ifs072.index");
    for parameter in [
        "2t", "2d", "sp", "10u", "10v", "10fg", "tp", "tcc", "lcc", "ssrd", "sf", "mucape",
    ] {
        ifs.find(&ecmwf_key(parameter, None, 72)).unwrap();
    }
    let aifs = read("aifs072.index");
    let ai = |key| EcmwfKey {
        class: "ai".to_owned(),
        ..key
    };
    for parameter in ["2t", "2d", "sp", "10u", "10v", "tp", "tcc", "ssrd", "sf"] {
        aifs.find(&ai(ecmwf_key(parameter, None, 72))).unwrap();
    }
    for level in [700, 600, 500, 400] {
        for parameter in ["gh", "t", "q", "u", "v"] {
            let key = ecmwf_key(parameter, Some(level), 72);
            ifs.find(&key).unwrap();
            aifs.find(&ai(key)).unwrap();
        }
    }

    // Ground of the model and geopotential in the air have the same name.
    let start = read("ifs000.index");
    let ground = start.find(&ecmwf_key("z", None, 0)).unwrap();
    let first = ByteRange {
        offset: 0,
        length: 896_851,
    };
    assert_eq!(ground, first);
    assert_ne!(start.find(&ecmwf_key("z", Some(500), 0)).unwrap(), ground);
    let ai_ground = read("aifs000.index").find(&ai(ecmwf_key("z", None, 0)));
    assert_eq!(ai_ground.unwrap().offset, 7_372_884);

    // The gust changes its name.
    let later = read("ifs096.index");
    let gust = later.find(&ecmwf_key("10fg3", None, 96)).unwrap();
    assert_eq!(gust.offset, 5_122_539);
    let old_name = later.find(&ecmwf_key("10fg", None, 96));
    assert!(matches!(old_name, Err(IndexError::Missing(_))));
}

#[test]
fn length_of_noaa_messages_comes_from_the_next_offset() {
    let now = period(Statistic::Instant, 72, 72);
    let text = "1:0:d=2026122900:TMP:2 mb:72 hour fcst:\n\
                2.1:100:d=2026122900:UGRD:2 mb:72 hour fcst:\n\
                2.2:100:d=2026122900:VGRD:2 mb:72 hour fcst:\n\
                3:250:d=2026122900:XX:2 mb:something new:\n\
                4:260:d=2026122900:TMP:3 mb:anl:ENS=+30\n";
    let index = Index::noaa(text.as_bytes(), Some(300)).unwrap();
    let place = |parameter| {
        let range = index.find(&noaa_key(parameter, "2 mb", now)).unwrap();
        (range.offset, range.length)
    };
    assert_eq!(place("TMP"), (0, 100));
    // Both lie in one message.
    assert_eq!(place("UGRD"), (100, 150));
    assert_eq!(place("VGRD"), (100, 150));
    let last = NoaaKey {
        member: Some(30),
        ..noaa_key("TMP", "3 mb", period(Statistic::Instant, 0, 0))
    };
    let range = index.find(&last).unwrap();
    assert_eq!((range.offset, range.length), (260, 40));

    // The file has to be longer than the offset of its last message.
    assert!(Index::noaa(text.as_bytes(), Some(260)).is_err());
}

#[test]
fn damaged_noaa_indexes_are_refused() {
    let good = "1:0:d=2026122900:TMP:2 mb:72 hour fcst:\n";
    assert!(Index::noaa(good.as_bytes(), Some(10)).is_ok());
    for second in [
        "",
        "2:5:d=2026122900:TMP:3 mb:72 hour fcst",
        "3:5:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:0:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "1:5:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:-5:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:99999999999999999999:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:11:d=2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:5:d=2026132900:TMP:3 mb:72 hour fcst:\n",
        "2:5:d=2026-1-29:TMP:3 mb:72 hour fcst:\n",
        "2:5:2026122900:TMP:3 mb:72 hour fcst:\n",
        "2:5:d=2026122900:TMP\n",
        "\n",
    ] {
        let text = if second.is_empty() {
            String::new()
        } else {
            format!("{good}{second}")
        };
        assert!(
            Index::noaa(text.as_bytes(), Some(10)).is_err(),
            "{second:?}"
        );
    }
    assert!(Index::noaa(b"\xff\n", Some(10)).is_err());
}

#[test]
fn repeated_fields_of_one_length_are_the_same() {
    let twice = "1:0:d=2026122900:TMP:2 mb:72 hour fcst:\n\
                 2:5:d=2026122900:TMP:2 mb:72 hour fcst:\n";
    let key = noaa_key("TMP", "2 mb", period(Statistic::Instant, 72, 72));
    let find = |file_bytes| {
        Index::noaa(twice.as_bytes(), file_bytes)
            .unwrap()
            .find(&key)
    };
    assert_eq!(find(Some(10)).unwrap().offset, 0);
    assert!(matches!(find(Some(11)), Err(IndexError::Ambiguous(_))));
}

#[test]
fn last_message_needs_the_size_of_the_file() {
    let text = "1:0:d=2026122900:TMP:2 mb:72 hour fcst:\n\
                2:5:d=2026122900:TMP:3 mb:72 hour fcst:\n";
    let index = Index::noaa(text.as_bytes(), None).unwrap();
    let key = |level| noaa_key("TMP", level, period(Statistic::Instant, 72, 72));
    assert_eq!(index.find(&key("2 mb")).unwrap().length, 5);
    assert!(matches!(
        index.find(&key("3 mb")),
        Err(IndexError::Missing(_))
    ));
}

#[test]
fn hosts_are_asked_in_the_order_of_the_settings() {
    let dir = std::env::temp_dir().join(format!("valley-hosts-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let limits = Limits {
        all: 1_000_000,
        nwp: 1_000_000,
        service: 100_000,
    };
    let now: Now = Arc::new(|| Some(run().into()));
    let traffic = Traffic::open(&dir, limits, run().into()).unwrap();
    let downloader = Arc::new(Downloader::plain(traffic, 1_000_000, || Some(run().into())));
    let config = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config/weather-forecast-"
    );
    let file = |name: &str| format!("{config}{name}.yaml");
    let config = load_valley(file("project").as_ref(), file("valley").as_ref());
    let mut sources = config.unwrap().node.sources;
    let hosts = |sources: &ValleySources, name: &str| -> Vec<String> {
        let product = product(name).unwrap();
        let open = || {
            let store = SnapshotStore::open(&dir, Mode::Shadow)?;
            Ok((store, Catalog::open(&dir, Mode::Shadow)?))
        };
        let ways = (&downloader, &provider(product.provider));
        let hosts = loaders(sources, (product, area()), ways, open, &now).unwrap();
        hosts.iter().map(|one| one.route.base.to_string()).collect()
    };
    for product in products() {
        assert_eq!(hosts(&sources, product.source), product.bases);
    }
    let named = |name: &str| Some(vec![format!("https://{name}.example.org/")]);
    sources.mirrors.ecmwf = Some(vec![
        "https://b.example.org/".to_owned(),
        "https://a.example.org/x/".to_owned(),
    ]);
    (sources.mirrors.gfs, sources.mirrors.gefs) = (named("gfs"), named("gefs"));
    for source in ["ifs025", "ifs_ens025", "aifs025"] {
        let expected = ["https://b.example.org/", "https://a.example.org/x/"];
        assert_eq!(hosts(&sources, source), expected);
    }
    assert_eq!(hosts(&sources, "gefs025"), ["https://gefs.example.org/"]);
    sources.gfs_window = true;
    let service = "https://nomads.ncep.noaa.gov/cgi-bin/filter_gfs_0p25.pl";
    let expected = [service, "https://gfs.example.org/"];
    assert_eq!(hosts(&sources, "gfs025"), expected);
    assert_eq!(hosts(&sources, "gefs025"), ["https://gefs.example.org/"]);
    assert_eq!(icon_bases(&sources.mirrors), [icon::HOST]);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn area_has_one_row_of_neighbours() {
    let wide = Area {
        lat: (41, 90),
        lon: (73, 76),
    };
    // A quarter of a degree, the first longitude is 0 or 180.
    for name in ["gfs072.grib2", "ifs072.grib2"] {
        let grid = only_field(&fixture(name)).grid;
        let nodes = grid.around(area()).unwrap();
        assert_eq!(nodes.len(), 15 * 15, "{name}");
        assert!(nodes.is_sorted_by(|a, b| a.0 < b.0), "{name}");
        let place = |one: &(u32, LonLat)| (one.1.lat, one.1.lon);
        assert_eq!(place(&nodes[0]), (44.25, 72.75), "{name}");
        assert_eq!(place(&nodes[224]), (40.75, 76.25), "{name}");
        for (index, place) in nodes {
            assert_eq!(grid.location(index as usize), Some(place), "{name}");
        }
        assert!(grid.around(wide).is_none(), "{name}");
    }
}

const ECMWF_LINE: &str = r#"{"date": "20261229", "time": "0600", "class": "od", "type": "pf", "stream": "enfo", "step": "72", "levelist": "600", "levtype": "pl", "number": "42", "param": "t", "_offset": 5, "_length": 10}"#;

fn read_ecmwf(line: &str) -> Result<Index<EcmwfKey>, IndexError> {
    Index::ecmwf(format!("{line}\n").as_bytes(), Some(15))
}

#[test]
fn numbers_of_ecmwf_may_be_text() {
    let key = EcmwfKey {
        run: time("2026-12-29T06:00:00Z"),
        stream: "enfo".to_owned(),
        kind: "pf".to_owned(),
        member: Some(42),
        ..ecmwf_key("t", Some(600), 72)
    };
    let numbers = ECMWF_LINE
        .replace(r#""20261229""#, "20261229")
        .replace(r#""0600""#, "600")
        .replace(r#""72""#, "72")
        .replace(r#""600""#, "600")
        .replace(r#""42""#, "42");
    for line in [ECMWF_LINE, &numbers] {
        let range = read_ecmwf(line).unwrap().find(&key).unwrap();
        assert_eq!((range.offset, range.length), (5, 10));
    }
    let midnight = ECMWF_LINE.replace(r#""0600""#, "0");
    let key = EcmwfKey { run: run(), ..key };
    assert!(read_ecmwf(&midnight).unwrap().find(&key).is_ok());
}

#[test]
fn damaged_ecmwf_indexes_are_refused() {
    for (from, to) in [
        (r#""_length": 10"#, r#""_length": 11"#),
        (r#""_length": 10"#, r#""_length": 0"#),
        (r#""_length": 10"#, r#""_length": -1"#),
        (r#""_offset": 5"#, r#""_offset": 18446744073709551615"#),
        (r#""_offset": 5"#, r#""_offset": 18446744073709551616"#),
        (r#", "_offset": 5"#, ""),
        (r#""step": "72""#, r#""step": "0-72""#),
        (r#""number": "42""#, r#""number": "300""#),
        (r#""number": "42""#, r#""number": [42]"#),
        (r#""levelist": "600""#, r#""levelist": """#),
        (r#""time": "0600""#, r#""time": "0630""#),
        (r#""time": "0600""#, r#""time": "2400""#),
        (r#""date": "20261229""#, r#""date": "20260229""#),
        ("}", ""),
    ] {
        let line = ECMWF_LINE.replace(from, to);
        assert_ne!(line, ECMWF_LINE);
        assert!(read_ecmwf(&line).is_err(), "{line}");
    }
    assert!(Index::ecmwf(ECMWF_LINE.as_bytes(), Some(15)).is_err());
    assert!(Index::ecmwf(b"", Some(15)).is_err());
}

/// A message with small sections 1 to 7 in it.
#[derive(Clone)]
struct Message(Vec<Vec<u8>>);

impl Message {
    /// Three columns and two rows, simple packing in 8 bits.
    fn small() -> Self {
        let real = fixture("gfs072.grib2");
        let mut sections = Vec::new();
        let mut rest = &real[16..];
        for _ in 0..3 {
            let length = u32::from_be_bytes(rest[..4].try_into().unwrap());
            let (section, after) = rest.split_at(length as usize);
            sections.push(section.to_vec());
            rest = after;
        }
        let mut message = Self(sections);
        message.put(3, 7, &6_u32.to_be_bytes());
        message.put(3, 31, &3_u32.to_be_bytes());
        message.put(3, 35, &2_u32.to_be_bytes());
        message.put(3, 56, &89_750_000_u32.to_be_bytes());
        message.put(3, 60, &500_000_u32.to_be_bytes());
        let mut packing = vec![0, 0, 0, 21, 5, 0, 0, 0, 6, 0, 0];
        packing.extend(1.5_f32.to_be_bytes());
        packing.extend([0, 1, 0, 0, 8, 0]);
        message.0.extend([
            packing,
            vec![0, 0, 0, 6, 6, 255],
            vec![0, 0, 0, 11, 7, 0, 1, 2, 3, 4, 5],
        ]);
        message
    }

    /// Replaces bytes of a section, the first octet is 1 as in the documents of WMO.
    fn put(&mut self, section: u8, octet: usize, bytes: &[u8]) {
        let section = self.0.iter_mut().find(|one| one[4] == section).unwrap();
        section[octet - 1..][..bytes.len()].copy_from_slice(bytes);
    }

    fn with(section: u8, octet: usize, bytes: &[u8]) -> Self {
        let mut message = Self::small();
        message.put(section, octet, bytes);
        message
    }

    fn bytes(&self) -> Vec<u8> {
        let body = self.0.concat();
        let mut bytes = b"GRIB\0\0\0\x02".to_vec();
        bytes.extend((body.len() as u64 + 20).to_be_bytes());
        bytes.extend(body);
        bytes.extend(b"7777");
        bytes
    }

    fn read(&self) -> Result<Vec<Field>, GribError> {
        read_message(&self.bytes())
    }
}

fn values(field: &Field) -> Vec<Option<f32>> {
    (0..6).map(|index| field.value(index)).collect()
}

#[test]
fn one_message_with_two_fields() {
    let mut message = Message::small();
    let wind = |number: u8, data: u8| {
        let mut sections = message.0[2..].to_vec();
        sections[0][9..11].copy_from_slice(&[2, number]);
        sections[3][5] = data;
        sections
    };
    message.0 = [message.0[..2].to_vec(), wind(2, 7), wind(3, 9)].concat();
    let fields = message.read().unwrap();
    let numbers: Vec<_> = fields.iter().map(|field| field.parameter.number).collect();
    assert_eq!(numbers, [2, 3]);
    assert_eq!(fields[0].unit, SourceUnit::MetrePerSecond);
    assert_eq!(fields[0].value(0), Some(1.5 + 7.0 * 2.0));
    assert_eq!(fields[1].value(0), Some(1.5 + 9.0 * 2.0));
    assert_eq!(fields[0].grid, fields[1].grid);
}

#[test]
fn missing_values_are_not_zero() {
    let mut message = Message::small();
    message.0[4] = vec![0, 0, 0, 7, 6, 0, 0b1011_0100];
    message.0[5] = vec![0, 0, 0, 9, 7, 0, 1, 2, 3];
    message.put(5, 9, &[4]);
    let field = message.read().unwrap().remove(0);
    assert_eq!(
        values(&field),
        [Some(1.5), None, Some(3.5), Some(5.5), None, Some(7.5)]
    );
    // The map does not agree with the number of values.
    message.0[4][6] = 0b1111_0100;
    assert!(message.read().is_err());
}

#[test]
fn constant_field_has_no_packed_values() {
    let mut message = Message::with(5, 20, &[0]);
    message.0[5] = vec![0, 0, 0, 6, 7, 0];
    let field = message.read().unwrap().remove(0);
    assert_eq!(values(&field), [Some(1.5); 6]);
    assert!(field.packing_error < 1e-6);
}

#[test]
fn statistics_and_levels() {
    for (code, statistic) in [
        (0, Statistic::Mean),
        (1, Statistic::Sum),
        (2, Statistic::Max),
        (3, Statistic::Min),
    ] {
        let field = Message::with(4, 47, &[code]).read().unwrap().remove(0);
        assert_eq!(field.statistic, statistic);
    }
    for (surface, level) in [
        ([103, 0, 0, 0, 0, 2], Level::AboveGround(2.0)),
        ([103, 1, 0, 0, 0, 25], Level::AboveGround(2.5)),
        ([100, 0x82, 0, 0, 2, 88], Level::Pressure(60_000.0)),
        ([10, 0, 0, 0, 0, 0], Level::Other(10)),
    ] {
        let field = Message::with(4, 23, &surface).read().unwrap().remove(0);
        assert_eq!((field.level, field.level_to), (level, None));
    }
    let layer = Message::with(4, 29, &[8]).read().unwrap().remove(0);
    assert_eq!(layer.level_to, Some(Level::Other(8)));
}

#[test]
fn what_is_not_understood_is_refused() {
    assert!(Message::small().read().is_ok());
    let missing = [255; 4];
    for (reason, section, octet, bytes) in [
        ("meaning of the reference time", 1, 12, &[2][..]),
        ("time of the field", 1, 15, &[13]),
        ("list of points", 3, 11, &[2]),
        ("grid 10", 3, 14, &[10]),
        ("corners", 3, 10, &[7]),
        ("corners", 3, 35, &[0; 4]),
        ("basic angle", 3, 42, &[1]),
        ("corners", 3, 47, &90_250_000_u32.to_be_bytes()),
        ("corners", 3, 56, &90_000_000_u32.to_be_bytes()),
        ("corners", 3, 60, &750_000_u32.to_be_bytes()),
        ("corners", 3, 64, &missing),
        // The corners still say that the rows go from the north.
        ("corners", 3, 72, &[0x40]),
        ("scanning mode", 3, 72, &[0x80]),
        ("scanning mode", 3, 72, &[0x60]),
        ("product 12", 4, 9, &[12]),
        ("is not known", 4, 10, &[200]),
        ("unit of time", 4, 18, &[3]),
        ("negative", 4, 19, &[0x80, 0, 0, 1]),
        ("missing or negative", 4, 19, &missing),
        ("no level", 4, 23, &[255]),
        ("level has no value", 4, 23, &[100, 0, 255, 255, 255, 255]),
        ("length of its interval", 4, 39, &[1]),
        ("number of intervals", 4, 42, &[0]),
        ("statistic 4", 4, 47, &[4]),
        ("length of its interval", 4, 53, &[7]),
        ("more values", 5, 6, &missing),
        ("packing 4 ", 5, 11, &[4]),
        ("scale", 5, 12, &[0x7f, 0x80, 0, 0]),
        ("scale", 5, 16, &[0x7f]),
        ("scale", 5, 18, &[0x7f]),
        ("not finite", 5, 12, &[0x7f, 0x7f, 0xff, 0xff, 0, 127]),
        ("fewer values", 5, 20, &[9]),
        ("bit map", 6, 6, &[254]),
    ] {
        let error = Message::with(section, octet, bytes).read().unwrap_err();
        let text = error.to_string();
        assert!(text.contains(reason), "{reason}: {text}");
    }
}

/// The only place where the rows are turned.
#[test]
fn rows_from_the_south_are_turned() {
    let usual = Message::small().read().unwrap().remove(0);
    let mut turned = Message::with(3, 72, &[0x40]);
    // Both corners keep their longitudes.
    let grid = turned.0.iter().find(|one| one[4] == 3).unwrap().clone();
    let corner = |octet: usize| grid[octet - 1..octet + 3].to_vec();
    let (north, south) = (corner(47), corner(56));
    turned.put(3, 47, &south);
    turned.put(3, 56, &north);
    let turned = turned.read().unwrap().remove(0);
    let count = (usual.grid.rows * usual.grid.cols) as usize;
    let cols = usual.grid.cols as usize;
    assert!(usual.grid.rows > 1 && cols > 1);
    for index in 0..count {
        assert_eq!(turned.grid.location(index), usual.grid.location(index));
        // The same bytes belong to the other end now, but to the same column.
        let from = count - cols - index / cols * cols + index % cols;
        assert_eq!(turned.value(index), usual.value(from), "{index}");
    }
    assert_ne!(values(&turned), values(&usual));
}

/// The library adds two numbers of the message without a check.
#[test]
fn overflow_inside_of_the_decoder_is_an_error() {
    let mut message = Message::small();
    // Complex packing with differences of the first order, one group of six numbers.
    let mut packing = vec![0, 0, 0, 49, 5, 0, 0, 0, 6, 0, 3];
    packing.extend([0; 8]);
    packing.extend([8, 0, 1, 0, 255, 255, 255, 255, 255, 255, 255, 255]);
    packing.extend([0, 0, 0, 1, 8, 0, 0, 0, 0, 6, 1, 0, 0, 0, 6, 0, 1, 4]);
    message.0[3] = packing;
    let mut data = vec![0, 0, 0, 20, 7, 0, 0, 0, 5, 0, 0, 0, 0, 1, 0, 1, 2, 3, 4, 5];
    message.0[5] = data.clone();
    let field = message.read().unwrap().remove(0);
    let expected = [5.0, 7.0, 10.0, 14.0, 19.0, 25.0];
    assert_eq!(values(&field), expected.map(Some));

    data[9..13].copy_from_slice(&i32::MAX.to_be_bytes());
    message.0[5] = data;
    let error = message.read().unwrap_err().to_string();
    assert!(error.contains("cannot be unpacked"), "{error}");
}

#[test]
fn borders_of_the_message_are_checked() {
    let good = Message::small();
    let bytes = good.bytes();
    for length in 0..bytes.len() {
        assert!(read_message(&bytes[..length]).is_err(), "{length}");
    }
    assert!(read_message(&[&bytes[..], b"7"].concat()).is_err());
    for (position, byte) in [(0, b'X'), (7, 1), (15, 1), (bytes.len() - 1, b'8')] {
        let mut bytes = bytes.clone();
        bytes[position] = byte;
        assert!(read_message(&bytes).is_err(), "{position}");
    }
    // Every section is needed once and in its place.
    for position in 0..6 {
        let mut message = good.clone();
        let section = message.0.remove(position);
        assert!(message.read().is_err(), "without {position}");
        message.0.insert(position, section.clone());
        message.0.insert(position, section);
        assert!(message.read().is_err(), "{position} twice");
    }
}

/// A square grid of one value, which needs no bytes for its values.
fn constant(side: u32) -> Message {
    const STEP: u32 = 1000;
    let mut message = Message::with(5, 20, &[0]);
    let count = side * side;
    let size = (side - 1) * STEP;
    for (section, octet, number) in [
        (3, 7, count),
        (3, 31, side),
        (3, 35, side),
        (3, 56, 90_000_000 - size),
        (3, 60, size),
        (3, 64, STEP),
        (3, 68, STEP),
        (5, 6, count),
    ] {
        message.put(section, octet, &number.to_be_bytes());
    }
    message
}

#[test]
fn small_message_cannot_ask_for_much_memory() {
    let refused = |message: Message| {
        let error = message.read().unwrap_err().to_string();
        assert!(error.contains("too many values"), "{error}");
    };
    refused(constant(3000));
    // The limit is for all fields together.
    let mut message = constant(2800);
    assert_eq!(message.read().unwrap().len(), 1);
    let again = message.0[2..].to_vec();
    message.0.extend(again);
    refused(message);
}

/// Any answer is good as long as there is one.
#[test]
fn damaged_messages_always_get_an_answer() {
    let small = Message::small().bytes();
    for position in 0..small.len() {
        for byte in 0..=255 {
            let mut bytes = small.clone();
            bytes[position] = byte;
            let _ = read_message(&bytes);
        }
    }
    // Complex packing and CCSDS, the packing section and the start of the values.
    for (name, start) in [("gfs072.grib2", 167), ("ifs_ens42_f072.grib2", 163)] {
        let real = fixture(name);
        assert_eq!(real[start + 4], 5);
        for position in start..start + 60 {
            let mut bytes = real.clone();
            bytes[position] ^= 0xff;
            let _ = read_message(&bytes);
        }
        for length in (0..real.len()).step_by(real.len() / 50) {
            assert!(read_message(&real[..length]).is_err());
        }
    }
}
