#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;

use ala::domain::{Mode, UtcHour};
use ala::ingest::LATITUDE;
use ala::store::{Limits, Traffic};
use flate2::read::GzDecoder;

use super::*;
use ala::geo::Zone;

const SINCE: &str = "2026-12-30T00:00:00Z";
/// 31.12.2026 06:53:20 UTC.
const NOW: i64 = 1_798_700_000;
/// A scan that has the hut and the next one.
const SCAN: &str = "s202612300728221_e202612300729465_c202612300749020";
const NEXT: &str = "s202612300729477_e202612300731104_c202612300749030";

fn now() -> Option<UtcInstant> {
    UtcInstant::from_unix(NOW, 0).ok()
}

/// Synthetic granule made by `tools/make_viirs_examples.py`.
fn example(name: &str) -> Vec<u8> {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/src/satellite/viirs/tests");
    let packed = fs::read(format!("{path}/{name}.nc.gz")).unwrap();
    let mut bytes = Vec::new();
    let mut unpacked = GzDecoder::new(packed.as_slice());
    unpacked.read_to_end(&mut bytes).unwrap();
    bytes
}

struct File {
    bytes: Vec<u8>,
    /// Told by the list.
    size: usize,
}

struct Site {
    passes: Vec<(&'static str, &'static str)>,
    files: BTreeMap<String, File>,
    asked: Vec<String>,
    is_cut: bool,
    /// Sent with every file, the list tells `"one"`.
    etag: &'static str,
}

impl Site {
    fn answer(&mut self, request: &str) -> Vec<u8> {
        let target = request.split(' ').nth(1).unwrap_or_default();
        self.asked.push(target.to_owned());
        let url = Url::parse("http://site").unwrap().join(target).unwrap();
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();
        if url.path() == "/passes" {
            let is_first = query["short_name"] == "VJ102IMG_NRT";
            let passes = self.passes.iter().filter(|_| is_first);
            let entry: Vec<_> = passes
                .map(|(start, end)| serde_json::json!({"time_start": start, "time_end": end}))
                .collect();
            let body = serde_json::json!({"feed": {"entry": entry}}).to_string();
            return answer("", body.as_bytes());
        }
        if let Some(prefix) = query.get("prefix") {
            return answer("", self.list(url.path(), prefix).as_bytes());
        }
        match self.files.get(url.path()) {
            Some(file) => answer(&format!("ETag: {}\r\n", self.etag), &file.bytes),
            None => b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n".to_vec(),
        }
    }

    fn list(&self, archive: &str, prefix: &str) -> String {
        let is_cut = self.is_cut;
        let mut body = format!("<ListBucketResult><IsTruncated>{is_cut}</IsTruncated>");
        for (path, file) in &self.files {
            let Some(key) = path.strip_prefix(archive) else {
                continue;
            };
            if key.starts_with(prefix) {
                body += &format!(
                    "<Contents><Key>{key}</Key><LastModified>2026-12-30T07:53:12.000Z\
                     </LastModified><ETag>&quot;one&quot;</ETag><Size>{}</Size></Contents>",
                    file.size
                );
            }
        }
        body + "</ListBucketResult>"
    }
}

fn answer(headers: &str, body: &[u8]) -> Vec<u8> {
    let length = body.len();
    let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n{headers}\r\n");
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
    /// One pass with two scans, only the first of them has the hut.
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-viirs-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let site = Arc::new(Mutex::new(Site {
            passes: vec![("2026-12-30T07:24:00.000Z", "2026-12-30T07:30:00.000Z")],
            files: BTreeMap::new(),
            asked: Vec::new(),
            is_cut: false,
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
        let stand = Self { dir, site, url };
        for product in Product::ALL {
            stand.add(product, SCAN, example(&product.to_string()));
        }
        stand.add(PROBE, NEXT, example("CloudPhase-beside"));
        stand
    }

    fn site(&self) -> MutexGuard<'_, Site> {
        self.site.lock().unwrap()
    }

    fn add(&self, product: Product, scan: &str, bytes: Vec<u8>) {
        let size = bytes.len();
        let file = File { bytes, size };
        self.site().files.insert(path(product, scan), file);
    }

    /// The list still tells the whole size.
    fn cut(&self, path: &str, size: usize) {
        let mut site = self.site();
        site.files.get_mut(path).unwrap().bytes.truncate(size);
    }

    fn loader(&self) -> Loader {
        let limits = Limits {
            all: 100_000_000,
            nwp: 90_000_000,
            service: 10_000_000,
        };
        let traffic = Traffic::open(&self.dir, limits, now().unwrap()).unwrap();
        let archive = |name| self.url.join(name).unwrap();
        let hut = LonLat {
            lon: 74.528_937,
            lat: 42.534_94,
        };
        let store = SnapshotStore::open(&self.dir, Mode::Shadow).unwrap();
        Loader::new(
            Arc::new(Downloader::plain(traffic, 800_000_000, now)),
            (archive("passes"), [archive("n20/"), archive("n21/")]),
            (grid(), hut),
            (store, self.granules()),
            Arc::new(now),
        )
        .unwrap()
    }

    fn granules(&self) -> Scenes<Granule> {
        Scenes::open(&self.dir, Mode::Shadow).unwrap()
    }

    async fn load(&self) -> (Report, Vec<String>) {
        let mut loader = self.loader();
        let report = loader.load(since()).await.unwrap();
        (report, loader.describe(since()).unwrap())
    }

    /// Paths of the files that were asked for since the last look.
    fn asked_files(&self) -> Vec<String> {
        let mut asked = std::mem::take(&mut self.site().asked);
        asked.retain(|target| target.ends_with(".nc"));
        asked
    }
}

fn grid() -> Grid {
    Grid::new(Zone::DEFAULT, 459_531, 4_710_825)
}

fn since() -> UtcSecond {
    SINCE.parse().unwrap()
}

fn path(product: Product, scan: &str) -> String {
    let directory = product.directory();
    format!("/n20/{directory}/2026/12/30/JRR-{product}_v3r2_j01_{scan}.nc")
}

#[tokio::test]
async fn granules_above_the_hut_are_kept_with_their_values() {
    let stand = Stand::new("kept");
    let (report, lines) = stand.load().await;
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert_eq!((report.new, report.rejected), (6, 0));
    let text = lines.join("\n");
    for part in [
        "clear 0, probably clear 0, probably cloudy 0, cloudy ",
        "tops from 5011 to 5011 m above the sea",
        "bases from 3954 to 3954 m above the sea",
        "CloudPhase: not used, no pixel is inside of the area",
        "mixed 0, ice ",
        "snow covers from 13 to 13 %",
    ] {
        assert!(text.contains(part), "{part}\n{text}");
    }
    assert!(!text.contains(" 0 of "), "{text}");
    // The small product has found the scan, only then the large ones were loaded.
    let asked = stand.asked_files();
    assert_eq!(asked.len(), 6);
    assert_eq!(asked[0], path(PROBE, SCAN));
    assert_eq!(asked[5], path(PROBE, NEXT));

    // They were not here yet at the last full hour, however old the scan is.
    let granules = stand.granules();
    let cutoff = UtcHour::floor(now().unwrap().second());
    let next = cutoff.checked_add(1).unwrap();
    granules.close(next).unwrap();
    assert!(granules.known_at(cutoff, since()).unwrap().is_empty());
    let known = granules.known_at(next, since()).unwrap();
    let kept: Vec<_> = known
        .iter()
        .map(|one| &one.scene)
        .filter(|one| one.rejection.is_none())
        .collect();
    assert_eq!((known.len(), kept.len()), (6, 5));
    // The end of the scan is the time of all its pixels.
    let end = "2026-12-30T07:29:46.5Z".parse().unwrap();
    assert!(kept.iter().all(|one| one.scan_end == end));

    // Pixels around the area are kept too, a slanted sight may move clouds into it.
    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let height = kept.iter().find(|one| one.product == "CloudHeight");
    let window = store.object(height.unwrap().sha256).unwrap();
    let window: Window = serde_json::from_slice(&window).unwrap();
    assert!(window.fields[LATITUDE.name].len() > 1000);
    // Ten heights have an error that is not a number.
    let known = |field: &str| window.fields[field].iter().filter(|one| **one != -999.0);
    assert_eq!(known("CldTopHght").count(), known("ZcError").count() + 10);
}

#[tokio::test]
async fn what_is_here_is_not_loaded_again() {
    let stand = Stand::new("again");
    stand.load().await;
    stand.asked_files();
    let (report, _) = stand.load().await;
    assert_eq!((report.new, report.known), (0, 6));
    assert!(stand.asked_files().is_empty());

    // A later version of one product is another file, it takes the place of the first.
    let later = SCAN.replace("c202612300749020", "c202612300949020");
    stand.add(Product::CloudMask, &later, example("CloudMask"));
    let (report, lines) = stand.load().await;
    assert_eq!((report.new, report.known), (1, 5));
    assert_eq!(stand.asked_files(), [path(Product::CloudMask, &later)]);
    let masks = lines.iter().filter(|line| line.contains("CloudMask"));
    assert_eq!(masks.count(), 1);
}

#[tokio::test]
async fn incomplete_or_changed_file_does_not_reach_the_reader() {
    let stand = Stand::new("cut");
    let probe = path(PROBE, SCAN);
    stand.cut(&probe, 1000);
    let (report, _) = stand.load().await;
    assert_eq!((report.new, report.failures.len()), (0, 1));
    assert!(stand.granules().loaded(since()).unwrap().is_empty());

    let stand = Stand::new("changed");
    for etag in ["\"two\"", ""] {
        stand.site().etag = etag;
        let (report, _) = stand.load().await;
        assert_eq!((report.new, report.failures.len()), (0, 1), "{etag}");
    }
}

#[tokio::test]
async fn foreign_file_has_no_numbers() {
    // A picture under the name of a granule, as a map service would give it.
    let stand = Stand::new("picture");
    stand.add(PROBE, SCAN, b"\x89PNG\r\n\x1a\n and so on".to_vec());
    let (report, lines) = stand.load().await;
    assert_eq!((report.new, report.rejected), (2, 1));
    assert!(lines.iter().all(|line| line.contains("not used")));

    // Kilometres would be taken for metres.
    let stand = Stand::new("unit");
    stand.add(Product::CloudBase, SCAN, example("CloudBase-km"));
    let (report, lines) = stand.load().await;
    assert_eq!((report.new, report.rejected), (6, 1));
    assert!(
        lines
            .iter()
            .any(|line| line.contains("the unit of CldBaseHght is not known"))
    );

    // Another product has other fields.
    let stand = Stand::new("foreign");
    stand.add(PROBE, SCAN, example("CloudMask"));
    assert_eq!(stand.load().await.0.rejected, 1);
}

#[tokio::test]
async fn absent_product_and_absent_pass_are_told() {
    let stand = Stand::new("absent");
    stand.site().files.remove(&path(Product::CloudBase, SCAN));
    let (report, _) = stand.load().await;
    assert_eq!((report.new, report.failures.len()), (5, 1));
    assert!(report.failures[0].0.contains("CloudBase"));

    let stand = Stand::new("night");
    stand.site().files.remove(&path(Product::SnowCover, SCAN));
    let (report, _) = stand.load().await;
    assert_eq!((report.new, report.failures.len()), (5, 0));
    assert_eq!(report.absent.len(), 1);

    let stand = Stand::new("early");
    stand.site().files.clear();
    let (report, lines) = stand.load().await;
    assert_eq!((report.new, report.failures.len()), (0, 1));
    assert_eq!(lines, ["no granule has shown the area"]);

    let stand = Stand::new("truncated");
    stand.site().is_cut = true;
    let (report, _) = stand.load().await;
    assert_eq!((report.new, report.failures.len()), (0, 1));
}

#[tokio::test]
async fn scan_of_the_hour_before_belongs_to_the_pass() {
    let stand = Stand::new("hour");
    stand.site().files.clear();
    stand.site().passes = vec![("2026-12-30T08:00:00.000Z", "2026-12-30T08:06:00.000Z")];
    let scan = "s202612300758500_e202612300800144_c202612300830000";
    stand.add(PROBE, scan, example("CloudPhase"));
    let (report, _) = stand.load().await;
    assert_eq!(report.new, 1);
}

#[test]
fn granule_of_another_satellite_is_refused() {
    let name = format!("JRR-CloudMask_v3r2_n21_{SCAN}.nc");
    let name: GranuleName = name.parse().unwrap();
    let area = grid().bounds().unwrap();
    let read = read_granule("test", &mut example("CloudMask"), &name, area);
    let error = read.unwrap_err().to_string();
    assert!(error.contains("another satellite"), "{error}");
}

#[test]
fn stamps_have_tenths() {
    let time = |text: &str| stamp(text.parse::<UtcInstant>().unwrap());
    assert_eq!(time("2026-12-30T07:28:22Z"), "202612300728220");
    assert_eq!(time("2026-12-30T07:29:46.5Z"), "202612300729465");
}
