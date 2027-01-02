#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::thread;

use gdal::DriverManager;
use gdal::cpl::CslStringList;
use gdal::raster::Buffer;
use gdal::spatial_ref::SpatialRef;
use gdal::vsi::get_vsi_mem_file_bytes_owned;
use serde_json::json;

use ala::domain::{Mode, UtcHour};
use ala::geo::{LonLat, PIXEL_M, SIDE, Utm, Zone};
use ala::store::{Limits, Traffic};

use super::*;

/// For the team only: read here, never copied into a program or a log.
const PICTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-spec-v1.2-temperature-addendum/reference/satellite/"
);
/// 31.12.2026 06:53:20 UTC.
const NOW: i64 = 1_798_700_000;
const SINCE: &str = "2026-09-20T00:00:00Z";
const CLEAR: &str = "S2B_43TDH_20261230_0_L2A";
const CLOUDY: &str = "S2C_43TDH_20261228_0_L2A";
const SIDE_PIXELS: usize = 5490;

fn since() -> UtcSecond {
    SINCE.parse().unwrap()
}

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
}

fn now() -> Option<UtcInstant> {
    UtcInstant::from_unix(NOW, 0).ok()
}

fn cut(name: &str) -> Vec<u8> {
    fs::read(format!("{PICTURES}{name}.scl8")).unwrap()
}

/// The same with the unknown ground around it, as it is cut for the present area: 51 pixels
/// more on every side.
fn whole(name: &str) -> Vec<u8> {
    let mut codes = vec![0; 354 * 354];
    for (row, line) in cut(name).chunks(252).enumerate() {
        let first = (row + 51) * 354 + 51;
        codes[first..first + 252].copy_from_slice(line);
    }
    codes
}

/// File of a whole tile as the archive has it, with the given codes in the area.
fn file(name: &str, codes: Vec<u8>, epsg: u32, pixel: f64) -> Vec<u8> {
    let memory = DriverManager::get_driver_by_name("MEM").unwrap();
    let mut tile = memory
        .create_with_band_type::<u8, _>("", SIDE_PIXELS, SIDE_PIXELS, 1)
        .unwrap();
    tile.set_spatial_ref(&SpatialRef::from_epsg(epsg).unwrap())
        .unwrap();
    tile.set_geo_transform(&[399_960.0, pixel, 0.0, 4_800_000.0, 0.0, -pixel])
        .unwrap();
    let mut band = tile.rasterband(1).unwrap();
    band.set_no_data_value(Some(0.0)).unwrap();
    let mut codes = Buffer::new((252, 252), codes);
    band.write((3029, 4509), (252, 252), &mut codes).unwrap();
    let mut options = CslStringList::new();
    for (key, value) in [
        ("COMPRESS", "DEFLATE"),
        ("PREDICTOR", "YES"),
        ("BLOCKSIZE", "512"),
        ("OVERVIEW_RESAMPLING", "NEAREST"),
    ] {
        options.set_name_value(key, value).unwrap();
    }
    let path = format!("/vsimem/made-{name}.tif");
    let cog = DriverManager::get_driver_by_name("COG").unwrap();
    let copy = tile.create_copy(&cog, &path, &options).unwrap();
    copy.close().unwrap();
    get_vsi_mem_file_bytes_owned(&path).unwrap()
}

fn clear() -> Vec<u8> {
    static FILE: OnceLock<Vec<u8>> = OnceLock::new();
    FILE.get_or_init(|| file("clear", cut(CLEAR), 32643, 20.0))
        .clone()
}

fn cloudy() -> Vec<u8> {
    static FILE: OnceLock<Vec<u8>> = OnceLock::new();
    FILE.get_or_init(|| file("cloudy", cut(CLOUDY), 32643, 20.0))
        .clone()
}

struct Site {
    items: Vec<Value>,
    /// Told by the catalog instead of the real number of the pictures.
    matched: Option<usize>,
    /// Bytes by the path.
    files: BTreeMap<String, Vec<u8>>,
    /// Targets and ranges of the requests.
    asked: Vec<(String, Option<(usize, usize)>)>,
    is_range_ignored: bool,
    /// Sent with every part.
    etag: &'static str,
}

impl Site {
    fn list(&self) -> Vec<u8> {
        let matched = self.matched.unwrap_or(self.items.len());
        let found = json!({"numberMatched": matched, "features": self.items});
        found.to_string().into_bytes()
    }

    fn answer(&mut self, request: &str) -> Vec<u8> {
        let target = request.split(' ').nth(1).unwrap_or_default().to_owned();
        let range = request.lines().find_map(|line| {
            let (_, value) = line.split_once(": bytes=")?;
            let (first, last) = value.split_once('-')?;
            Some((first.parse().ok()?, last.parse().ok()?))
        });
        self.asked.push((target.clone(), range));
        if target.starts_with("/v1/search?") {
            return answer("200 OK", "", &self.list());
        }
        let Some(bytes) = self.files.get(&target) else {
            return answer("404 Not Found", "", b"");
        };
        match range {
            Some((first, last)) if !self.is_range_ignored => {
                let (size, etag) = (bytes.len(), self.etag);
                let headers =
                    format!("Content-Range: bytes {first}-{last}/{size}\r\nETag: {etag}\r\n");
                answer("206 Partial Content", &headers, &bytes[first..=last])
            }
            _ => answer("200 OK", "", bytes),
        }
    }
}

fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{headers}\r\n");
    [head.as_bytes(), body].concat()
}

struct Stand {
    dir: PathBuf,
    site: Arc<Mutex<Site>>,
    url: Url,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-scl-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let site = Arc::new(Mutex::new(Site {
            items: Vec::new(),
            matched: None,
            files: BTreeMap::new(),
            asked: Vec::new(),
            is_range_ignored: false,
            etag: "\"one\"",
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::clone(&site);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let mut socket = socket.unwrap();
                let (mut request, mut byte) = (Vec::new(), [0]);
                while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap_or(0) == 1 {
                    request.push(byte[0]);
                }
                let request = String::from_utf8(request).unwrap();
                let answer = shared.lock().unwrap().answer(&request);
                let _ = socket.write_all(&answer);
            }
        });
        let url = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        Self { dir, site, url }
    }

    fn site(&self) -> MutexGuard<'_, Site> {
        self.site.lock().unwrap()
    }

    /// Adds a picture of a day with its file, the catalog begins with the newest one.
    fn add(&self, day: &str, bytes: Vec<u8>) {
        let item = json!({
            "id": format!("S2B_43TDH_202612{day}_0_L2A"),
            "properties": {
                "datetime": format!("2026-12-{day}T05:57:15.431000Z"),
                "updated": format!("2026-12-{day}T08:47:11.507Z"),
                "platform": "sentinel-2b",
                "grid:code": "MGRS-43TDH",
                "s2:datatake_id": format!("GS2B_202612{day}T055249_051025_N05.13"),
                "s2:generation_time": format!("2026-12-{day}T07:50:01.000000Z"),
                "s2:datastrip_id": format!(
                    "S2B_OPER_MSI_L2A_DS_2BPS_202612{day}T075001_S202612{day}T055247_N05.13"
                ),
                "s2:processing_baseline": "05.13",
            },
        });
        self.put(item, bytes);
    }

    fn put(&self, mut item: Value, bytes: Vec<u8>) {
        let path = format!("/{}/SCL.tif", item["id"].as_str().unwrap());
        item["assets"] = json!({"scl": {"href": self.url.join(&path).unwrap().as_str()}});
        let mut site = self.site();
        site.items.insert(0, item);
        site.files.insert(path, bytes);
    }

    fn loader(&self) -> Loader {
        let limits = Limits {
            all: 100_000_000,
            nwp: 90_000_000,
            service: 10_000_000,
        };
        let traffic = Traffic::open(&self.dir, limits, now().unwrap()).unwrap();
        Loader::new(
            Arc::new(Downloader::plain(traffic, 800_000_000, now)),
            (self.url.join("v1/search").unwrap(), self.url.clone()),
            grid(),
            self.store(),
            self.scenes(),
            Arc::new(now),
        )
    }

    fn store(&self) -> SnapshotStore {
        SnapshotStore::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn scenes(&self) -> Scenes {
        Scenes::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn try_load(&self) -> Result<Report, LoadError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build();
        runtime.unwrap().block_on(self.loader().load(since()))
    }

    fn load(&self) -> Report {
        self.try_load().unwrap()
    }

    fn latest(&self) -> Vec<Scene> {
        let found = self.scenes().latest(since()).unwrap();
        found.into_iter().map(|one| one.scene).collect()
    }

    fn lines(&self) -> Vec<String> {
        self.loader().describe(since()).unwrap()
    }
}

#[test]
fn request_covers_the_whole_grid() {
    let bounds = grid().bounds().unwrap();
    let edges: Vec<f64> = bbox(bounds)
        .split(',')
        .map(|one| one.parse().unwrap())
        .collect();
    let side = f64::from(SIDE * PIXEL_M);
    for (right, down) in [(0.0, 0.0), (side, 0.0), (0.0, side), (side, side)] {
        let east = f64::from(grid().west()) + right;
        let north = f64::from(grid().north()) - down;
        let LonLat { lon, lat } = Utm {
            zone: Zone::DEFAULT,
            east,
            north,
        }
        .try_into()
        .unwrap();
        assert!(edges[0] <= lon && lon <= edges[2], "{lon}");
        assert!(edges[1] <= lat && lat <= edges[3], "{lat}");
    }
    let url = request(&Url::parse(SEARCH).unwrap(), bounds, since());
    let pairs: Vec<_> = url.query_pairs().collect();
    for (key, value) in [
        ("collections", "sentinel-2-l2a"),
        ("bbox", "74.5070,42.4852,74.5934,42.5491"),
        ("datetime", "2026-09-20T00:00:00Z/.."),
    ] {
        assert!(pairs.contains(&(key.into(), value.into())), "{key}");
    }
}

#[test]
fn request_of_another_grid_is_rounded_outwards() {
    let bounds = Bounds {
        west: -118.34567,
        south: 36.5,
        east: -118.26541,
        north: 36.56781,
    };
    assert_eq!(bbox(bounds), "-118.3457,36.5000,-118.2654,36.5679");
}

#[test]
fn only_the_needed_blocks_are_loaded() {
    let stand = Stand::new("blocks");
    stand.add("30", clear());
    let report = stand.load();
    assert_eq!((report.new, report.rejected), (1, 0), "{report:?}");
    assert!(report.failures.is_empty());
    let scene = &stand.latest()[0];
    assert_eq!(stand.store().object(scene.sha256).unwrap(), whole(CLEAR));
    let frame = Frame {
        west: 459_520,
        north: 4_710_840,
        cols: 354,
        rows: 354,
    };
    assert_eq!(scene.frame, frame);
    assert_eq!(scene.datatake, "GS2B_20261230T055249_051025");
    assert_eq!(scene.strip.as_deref(), Some("20261230T055247"));
    assert_eq!(scene.etag.as_deref(), Some("\"one\""));

    // The beginning and four blocks, every byte of them is in the common budget.
    let asked = stand.site().asked.clone();
    let ranges: Vec<_> = asked.iter().filter_map(|one| one.1).collect();
    assert_eq!((asked.len(), ranges.len()), (6, 5));
    assert_eq!(ranges[0], (0, 8191));
    let received: usize = ranges.iter().map(|(first, last)| last - first + 1).sum();
    let spent = received + stand.site().list().len();
    let loader = stand.loader();
    let usage = loader.downloader.traffic().usage(now().unwrap()).unwrap();
    assert_eq!((usage.all.spent, usage.nwp.spent), (spent as u64, 0));
    drop(loader);

    // A second poll asks only the catalog.
    let report = stand.load();
    assert_eq!((report.new, report.known), (0, 1));
    assert_eq!(stand.site().asked.len(), 7);
}

/// Entry of the real catalog for the tile 43TDH, only its file is made here.
fn entry(id: &str, taken: &str, made: &str, updated: &str, flight: &str, strip: &str) -> Value {
    let platform = format!("sentinel-{}", id[1..3].to_lowercase());
    json!({
        "id": id,
        "properties": {
            "datetime": taken,
            "updated": updated,
            "platform": platform,
            "grid:code": "MGRS-43TDH",
            "s2:datatake_id": flight,
            "s2:datastrip_id": strip,
            "s2:generation_time": made,
            "s2:processing_baseline": "05.13",
        },
    })
}

/// One flight comes in two strips, each has only its part of the tile. The one that is
/// made later is no version of the other.
#[test]
fn strips_of_one_flight_are_two_pictures() {
    let stand = Stand::new("strips");
    let mut part = cut(CLEAR);
    // Most of the area is not in this strip.
    let hidden = 252 * 158;
    part[..hidden].fill(0);
    let part = file("strip", part, 32643, 20.0);
    let flight = "GS2C_20260926T054641_010743_N05.13";
    stand.put(
        entry(
            "S2C_43TDH_20260926_0_L2A",
            "2026-09-26T05:57:19.391000Z",
            "2026-09-26T08:51:13.000000Z",
            "2026-09-26T10:02:11.970Z",
            flight,
            "S2C_OPER_MSI_L2A_DS_2CPS_20260926T085113_S20260926T055712_N05.13",
        ),
        clear(),
    );
    stand.load();
    let whole = stand.lines().pop();
    stand.put(
        entry(
            "S2C_43TDH_20260926_1_L2A",
            "2026-09-26T05:57:12.808000Z",
            "2026-09-26T09:12:09.000000Z",
            "2026-09-26T10:33:58.210Z",
            flight,
            "S2C_OPER_MSI_L2A_DS_2CPS_20260926T091209_S20260926T054637_N05.13",
        ),
        part,
    );
    assert_eq!(stand.load().new, 1);
    let ids: Vec<_> = stand.latest().into_iter().map(|one| one.id).collect();
    assert_eq!(
        ids,
        ["S2C_43TDH_20260926_1_L2A", "S2C_43TDH_20260926_0_L2A"]
    );
    assert_eq!(stand.lines().pop(), whole);
}

/// Without the name two parts of a tile could not be told from two versions.
#[test]
fn picture_without_the_name_of_its_strip_is_not_kept() {
    let stand = Stand::new("nameless");
    stand.add("30", clear());
    stand.site().items[0]["properties"]["s2:datastrip_id"] = json!("S2B_OPER_MSI_L2A");
    let report = stand.load();
    assert_eq!((report.new, report.failures.len()), (0, 1));
    assert!(report.failures[0].1.contains("strip"), "{report:?}");
    assert!(stand.latest().is_empty());
}

/// The first records do not tell the strip, their pictures are loaded once more.
#[test]
fn old_record_is_completed_by_a_new_one() {
    let stand = Stand::new("old");
    stand.add("30", clear());
    stand.load();
    let mut old = stand.latest().remove(0);
    old.strip = None;
    fs::remove_dir_all(stand.dir.join("scenes")).unwrap();
    let admitted = stand.scenes().admit(Origin::Live, &old, now);
    assert_eq!(admitted.unwrap(), Admission::New(1));
    assert_eq!(stand.load().new, 1);
    assert_eq!(stand.load().known, 1);
}

/// Pictures of the area before this one stay where they are. They show its cells until
/// they are loaded for the whole grid, and the next load does that.
#[test]
fn picture_of_the_earlier_area_is_of_use_until_it_is_loaded_again() {
    let stand = Stand::new("area");
    stand.add("30", clear());
    stand.load();
    let all = stand.lines();
    let mut old = stand.latest().remove(0);
    assert_eq!(old.parser, "scl-1:459531:4710825");
    old.parser = "scl-1:460551:4709805".to_owned();
    old.frame = Frame {
        west: 460_540,
        north: 4_709_820,
        cols: 252,
        rows: 252,
    };
    old.sha256 = stand.store().put_object(&cut(CLEAR)).unwrap();
    fs::remove_dir_all(stand.dir.join("scenes")).unwrap();
    let admitted = stand.scenes().admit(Origin::Live, &old, now);
    assert_eq!(admitted.unwrap(), Admission::New(1));
    // The same land, and the ground around it is not taken for anything.
    let lines = stand.lines();
    assert!(lines[0].contains("not covered 48.89 %"), "{lines:?}");
    assert_eq!(lines.last(), all.last());
    assert_eq!(stand.load().new, 1);
    assert_eq!(stand.latest()[0].frame.cols, 354);
    assert_eq!(stand.lines(), all);
}

/// The same metres in another zone are another place.
#[test]
fn picture_of_another_zone_is_not_seen() {
    let stand = Stand::new("zone");
    stand.add("30", clear());
    stand.load();
    let mut other = stand.latest().remove(0);
    other.parser += ":EPSG:32644";
    fs::remove_dir_all(stand.dir.join("scenes")).unwrap();
    stand.scenes().admit(Origin::Live, &other, now).unwrap();
    assert_eq!(stand.lines(), ["no cell has shown its land"]);
    // It does not stand in for the one of this zone.
    assert_eq!(stand.load().new, 1);
    assert_eq!(stand.latest()[0].parser, "scl-1:459531:4710825");

    let bytes = clear();
    let mut scene = SceneFile::new("test", &bytes, bytes.len());
    let there = Grid::new(Zone::from_epsg(32_644).unwrap(), 459_531, 4_710_825);
    let refused = scene.parts(there).unwrap_err().to_string();
    assert!(refused.contains("not EPSG:32644"), "{refused}");
}

/// The same strip made again ten hours later.
#[test]
fn strip_that_is_made_again_replaces_the_first() {
    let stand = Stand::new("again");
    let again = |number: u8, made: &str, updated: &str, strip: &str| {
        entry(
            &format!("S2B_43TDH_20260921_{number}_L2A"),
            "2026-09-21T05:57:12.245000Z",
            made,
            updated,
            "GS2B_20260921T054639_049838_N05.13",
            strip,
        )
    };
    let second = again(
        1,
        "2026-09-21T18:44:20.000000Z",
        "2026-09-21T20:31:06.416Z",
        "S2B_OPER_MSI_L2A_DS_2BPS_20260921T184420_S20260921T054635_N05.13",
    );
    let first = again(
        0,
        "2026-09-21T07:55:12.000000Z",
        "2026-09-21T09:06:53.910Z",
        "S2B_OPER_MSI_L2A_DS_2BPS_20260921T075512_S20260921T054635_N05.13",
    );
    stand.put(second, cloudy());
    stand.put(first, clear());
    assert_eq!(stand.load().new, 2);
    let ids: Vec<_> = stand.latest().into_iter().map(|one| one.id).collect();
    assert_eq!(ids, ["S2B_43TDH_20260921_1_L2A"]);
}

#[test]
fn clouds_do_not_hide_the_older_snow() {
    let stand = Stand::new("clouds");
    stand.add("28", clear());
    stand.add("30", cloudy());
    assert_eq!(stand.load().new, 2);
    let lines = stand.lines();
    assert!(
        lines[0].contains("land seen on 22.38 %, 81.28 % of it snow"),
        "{lines:?}"
    );
    assert!(
        lines[1].contains("land seen on 0.00 %, snow is not known, clouds 51.11 %"),
        "{lines:?}"
    );
    // As many cells as the older picture shows, with its age.
    assert!(
        lines[2].contains("13899 of 55225 cells, 73 to 73 h ago"),
        "{lines:?}"
    );
}

#[test]
fn picture_is_available_only_at_the_next_cutoff() {
    let stand = Stand::new("cutoff");
    stand.add("30", clear());
    let scenes = stand.scenes();
    let hour = UtcHour::floor(now().unwrap().second());
    scenes.close(hour).unwrap();
    stand.load();
    assert!(scenes.known_at(hour, since()).unwrap().is_empty());
    let next = hour.checked_add(1).unwrap();
    scenes.close(next).unwrap();
    assert_eq!(scenes.known_at(next, since()).unwrap().len(), 1);
}

#[test]
fn unusable_files_are_kept_as_rejected_and_not_asked_again() {
    let mut codes = cut(CLEAR);
    codes[100] = 12;
    for (name, bytes, reason) in [
        ("code", file("code", codes, 32643, 20.0), "no class 12"),
        (
            "zone",
            file("zone", cut(CLEAR), 32642, 20.0),
            "not EPSG:32643",
        ),
        (
            "pixel",
            file("pixel", cut(CLEAR), 32643, 10.0),
            "not of 20 m",
        ),
    ] {
        let stand = Stand::new(name);
        stand.add("30", bytes);
        assert_eq!(stand.load().rejected, 1, "{name}");
        let scene = &stand.latest()[0];
        let found = scene.rejection.as_deref().unwrap();
        assert!(found.contains(reason), "{found}");
        let count = stand.site().asked.len();
        assert_eq!(stand.load().known, 1);
        assert_eq!(stand.site().asked.len(), count + 1);
        let lines = stand.lines();
        assert!(lines[0].contains("not used") && lines[1].contains("no cell"));
    }
}

#[test]
fn new_version_with_unknown_codes_replaces_the_old_one() {
    let stand = Stand::new("baseline");
    stand.add("30", clear());
    stand.load();
    {
        let mut site = stand.site();
        let properties = &mut site.items[0]["properties"];
        properties["updated"] = json!("2026-12-31T01:00:00Z");
        properties["s2:generation_time"] = json!("2026-12-31T00:00:00Z");
        properties["s2:processing_baseline"] = json!("06.00");
        properties["s2:datatake_id"] = json!("GS2B_20261230T055249_051025_N06.00");
    }
    let count = stand.site().asked.len();
    assert_eq!(stand.load().rejected, 1);
    // Its file is not even asked for.
    assert_eq!(stand.site().asked.len(), count + 1);
    let latest = stand.latest();
    assert_eq!(latest.len(), 1);
    assert!(latest[0].rejection.as_deref().unwrap().contains("06.00"));
}

#[test]
fn failed_picture_is_absent_and_the_others_come() {
    let stand = Stand::new("failures");
    for day in ["26", "27", "28", "30"] {
        stand.add(day, clear());
    }
    {
        let mut site = stand.site();
        site.items[0]["assets"]["scl"]["href"] = json!("http://127.0.0.2/SCL.tif");
        site.items[1]["properties"]["datetime"] = json!("yesterday");
        site.files.remove("/S2B_43TDH_20261227_0_L2A/SCL.tif");
    }
    let report = stand.load();
    assert_eq!((report.new, report.failures.len()), (1, 3));
    for ((_, found), reason) in
        report
            .failures
            .iter()
            .zip(["known archive", "yesterday", "not there"])
    {
        assert!(found.contains(reason), "{found}");
    }
    assert_eq!(stand.latest().len(), 1);

    let stand = Stand::new("whole");
    stand.add("30", clear());
    stand.site().etag = "W/\"one\"";
    let report = stand.load();
    assert!(report.failures[0].1.contains("no version"), "{report:?}");
    stand.site().is_range_ignored = true;
    let report = stand.load();
    assert!(report.failures[0].1.contains("whole object"), "{report:?}");
    assert!(stand.latest().is_empty());
}

#[test]
fn part_of_the_list_is_not_taken_for_all_of_it() {
    let stand = Stand::new("list");
    stand.add("30", clear());
    for (matched, reason) in [(2, "gives 1"), (81, "at most 80")] {
        stand.site().matched = Some(matched);
        let error = stand.try_load().unwrap_err().to_string();
        assert!(error.contains(reason), "{error}");
    }
    assert!(stand.latest().is_empty());
}

#[test]
fn block_that_was_not_loaded_never_becomes_pixels() {
    let bytes = clear();
    let mut scene = SceneFile::new("test", &bytes[..HEAD_BYTES as usize], bytes.len());
    let parts = scene.parts(grid()).unwrap();
    assert_eq!(parts.len(), 4);
    let put = |scene: &mut SceneFile, number: usize| {
        let (first, last) = parts[number].clone().into_inner();
        scene.put(first, &bytes[first as usize..=last as usize]);
    };
    for number in 1..4 {
        put(&mut scene, number);
    }
    assert!(scene.cut(grid()).is_err());
    put(&mut scene, 0);
    assert_eq!(scene.cut(grid()).unwrap().1, whole(CLEAR));
    // A tile that does not reach the grid needs no pixels.
    let elsewhere = Grid::new(Zone::DEFAULT, 600_000, 4_710_825);
    assert!(scene.parts(elsewhere).unwrap().is_empty());
    assert_eq!(
        scene.cut(elsewhere).unwrap(),
        (Frame::default(), Vec::new())
    );
}
