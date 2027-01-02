#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{MutexGuard, OnceLock};
use std::thread;

use serde::Deserialize;

use ala::domain::{FieldSeries, Mode};
use ala::store::{Available, Channel, Limits, Traffic};

use super::super::grib::{GribError, read_message};
use super::super::load::DECODERS;
use super::super::load::tests::{area, other_area};
use super::*;
use crate::download::{Downloader, Provider};

const NWP: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/nwp/"
);
/// The run of the fixture.
const RUN: &str = "2026-12-30T00:00:00Z";
const NOW: i64 = 1_798_668_000;
const UUID: [u8; 16] = [
    0xa2, 0x7b, 0x8d, 0xe6, 0x18, 0xc4, 0x11, 0xe4, 0x82, 0x0a, 0xb5, 0xb0, 0x98, 0xc6, 0xa5, 0xc0,
];
/// Enough for the indexes of the fixture.
const CELLS: u32 = 110_000;
/// Reference of the latitudes in the real file.
const LOWEST_LAT: f32 = f32::from_bits(0xc2b3_d382);
/// TOT_PREC at +0 of the run of 31.12.2026 00 UTC as DWD has published it.
const REAL_RAIN: &str = "47524942ffff000200000000000000c50000001501004e00ff13010107ea0c1f0000\
    0000010000001b02fe0007ea0c1f02222900000000000000000000000001000000230300002d0000000000650600\
    001a01a27b8de618c411e4820ab5b098c6a5c00000003a040000000801340200010000000000000000010000000000\
    ffffffffffff07ea0c1f000000010000000001020000000000ff000000000000001905002d0000002a00000000800a\
    000000000e2000800000000606ff000000050737373737";

#[derive(Clone)]
enum Values {
    Same(f32),
    /// Reference, binary scale and 16 bits for every cell.
    Packed(f32, i16, Vec<u16>),
}

/// A message of ICON.
#[derive(Clone)]
struct Message {
    centre: u8,
    /// Hour of the start of the run.
    hour: u8,
    parameter: (u8, u8, u8),
    surface: (u8, u32),
    second: u8,
    /// Start and end after the run in minutes and the code of the statistic of WMO.
    period: (u32, u32, Option<u8>),
    earth: u8,
    place_in_cell: u8,
    uuid: [u8; 16],
    cells: u32,
    values: Values,
}

impl Message {
    fn new(name: &str, lead_h: u32) -> Self {
        let end = lead_h * 60;
        let now = (end, end, None);
        let (parameter, surface, period, value) = match name {
            "T_2M" => ((0, 0, 0), (103, 2), now, 265.25),
            "RELHUM_2M" => ((0, 1, 1), (103, 2), now, 70.0),
            "PS" => ((0, 3, 0), (1, 0), now, 67_000.0),
            "U_10M" => ((0, 2, 2), (103, 10), now, -3.5),
            "V_10M" => ((0, 2, 3), (103, 10), now, 1.25),
            "TOT_PREC" => ((0, 1, 52), (1, 0), (0, end, Some(1)), 0.75),
            "CLCT" => ((0, 6, 1), (1, 0), now, 80.0),
            "VMAX_10M" => (
                (0, 2, 22),
                (103, 10),
                (end.saturating_sub(60), end, Some(2)),
                9.5,
            ),
            "HSURF" => ((0, 3, 6), (1, 0), now, 3205.0),
            "CLAT" => ((0, 191, 1), (1, 0), now, 0.0),
            "CLON" => ((0, 191, 2), (1, 0), now, 0.0),
            other => panic!("{other}"),
        };
        let mut message = Self {
            centre: 78,
            hour: 0,
            parameter,
            surface,
            second: if name == "HSURF" { 101 } else { 255 },
            period,
            earth: 6,
            place_in_cell: 1,
            uuid: UUID,
            cells: CELLS,
            values: Values::Same(value),
        };
        // References and scales are those of the real files.
        match name {
            "CLAT" => message.pack(LOWEST_LAT, 8, places().iter().map(|place| place.0)),
            "CLON" => message.pack(-180.0, 7, places().iter().map(|place| place.1)),
            _ => {}
        }
        message
    }

    fn pack(&mut self, reference: f32, scale: i16, values: impl Iterator<Item = f64>) {
        let steps = |value: f64| (value - f64::from(reference)) * 2_f64.powi(scale.into());
        let packed = values.map(|value| steps(value).round() as u16).collect();
        self.values = Values::Packed(reference, scale, packed);
    }

    fn bytes(&self) -> Vec<u8> {
        let section = |number: u8, parts: &[&[u8]]| {
            let body = parts.concat();
            let length = u32::try_from(body.len() + 5).unwrap();
            [&length.to_be_bytes()[..], &[number], &body[..]].concat()
        };
        let cells = self.cells.to_be_bytes();
        let date = [0x07, 0xEA, 12];
        let identification = section(
            1,
            &[
                &[0, self.centre, 0, 255, 19, 1, 1],
                &date,
                &[30, self.hour, 0, 0, 0, 1],
            ],
        );
        let grid = section(
            3,
            &[
                &[0],
                &cells,
                &[0, 0, 0, 101, self.earth, 0, 0, 26, self.place_in_cell],
                &self.uuid,
            ],
        );
        let (start, end, statistic) = self.period;
        let template = if statistic.is_some() { 8 } else { 0 };
        let mut product = vec![0, 0, 0, template, self.parameter.1, self.parameter.2];
        product.extend([2, 0, 1, 0, 0, 0, 0]);
        product.extend(start.to_be_bytes());
        product.extend([self.surface.0, 0]);
        product.extend(self.surface.1.to_be_bytes());
        product.extend([self.second, 0, 0, 0, 0, 0]);
        if let Some(statistic) = statistic {
            let hours = u32::from(self.hour) + end / 60;
            let day = 30 + hours / 24;
            let (year, month, day) = if day > 31 {
                (235, 1, day - 31)
            } else {
                (234, 12, day)
            };
            product.extend([7, year, month]);
            product.extend([day, hours % 24].map(|one| u8::try_from(one).unwrap()));
            product.extend([0, 0, 1, 0, 0, 0, 0, statistic, 2, 0]);
            product.extend((end - start).to_be_bytes());
            product.extend([255, 0, 0, 0, 0]);
        }
        let (packing, data) = match &self.values {
            Values::Same(value) => ([&value.to_be_bytes()[..], &[0; 6]].concat(), Vec::new()),
            Values::Packed(reference, scale, values) => {
                // The scale is negative: a sign and a size.
                let scale = (scale.unsigned_abs() | 0x8000).to_be_bytes();
                let packing = [&reference.to_be_bytes()[..], &scale, &[0, 0, 16, 0]].concat();
                let data = values.iter().flat_map(|one| one.to_be_bytes()).collect();
                (packing, data)
            }
        };
        let body = [
            identification,
            grid,
            section(4, &[&product]),
            section(5, &[&cells, &[0, 0], &packing]),
            section(6, &[&[255]]),
            section(7, &[&data]),
        ]
        .concat();
        let length = (body.len() as u64 + 20).to_be_bytes();
        let head = [b'G', b'R', b'I', b'B', 0, 0, self.parameter.0, 2];
        [&head[..], &length, &body, b"7777"].concat()
    }
}

#[derive(Deserialize)]
struct Patch {
    nodes: Vec<Node>,
}

#[derive(Deserialize)]
struct Node {
    index: u32,
    lat: f64,
    lon: f64,
    value: f64,
}

/// Real nodes and temperatures around the hut.
fn patch() -> Vec<Node> {
    let text = fs::read(format!("{NWP}fixtures/icon_patch.json")).unwrap();
    let patch: Patch = serde_json::from_slice(&text).unwrap();
    assert_eq!(patch.nodes.len(), 43);
    patch.nodes
}

/// One more node behind each border of the area.
const NEIGHBOURS: [(f64, f64); 4] = [
    (40.875, 74.5),
    (44.125, 74.5),
    (42.5, 72.875),
    (42.5, 76.125),
];

/// Latitudes and longitudes of all cells. The area has only the neighbours and the nodes
/// of the fixture, the others are spread over the rest of the Earth.
fn places() -> &'static [(f64, f64)] {
    static PLACES: OnceLock<Vec<(f64, f64)>> = OnceLock::new();
    PLACES.get_or_init(|| {
        let spread = |cell: u32| {
            let part = (f64::from(cell) + 0.5) / f64::from(CELLS);
            let lat = (1.0 - 2.0 * part).asin().to_degrees();
            let lon = (f64::from(cell) * 137.508) % 360.0 - 180.0;
            let is_near = (40.0..45.0).contains(&lat) && (72.0..77.0).contains(&lon);
            (if is_near { -lat } else { lat }, lon)
        };
        let mut places: Vec<_> = (0..CELLS).map(spread).collect();
        places[..4].copy_from_slice(&NEIGHBOURS);
        for node in patch() {
            places[node.index as usize] = (node.lat, node.lon);
        }
        places
    })
}

/// Nodes of the synthetic grid that belong to the area.
const NODES: usize = 4 + 43;

#[derive(Default)]
struct Site {
    files: BTreeMap<String, Vec<u8>>,
    /// Answers with this status to everything that has the text in its path.
    broken: Option<(&'static str, &'static str)>,
    asked: Vec<String>,
}

fn path(hour: u8, name: &str, lead_h: u32) -> String {
    format!("/{DIRECTORY}/{name}/r/2026-12-30T{hour:02}:00/s/PT{lead_h:03}H00M.grib2")
}

/// The page that nginx makes of a directory.
fn page<'a>(dir: &str, files: impl Iterator<Item = (&'a str, usize)>) -> String {
    let title = format!("Index of {dir}");
    let mut page = format!("<html>\n<head><title>{title}</title></head>\n<body>\n<h1>{title}</h1>");
    page += "<hr><pre><a href=\"../\">../</a>\n";
    for (name, bytes) in files {
        page += &format!("<a href=\"{name}\">{name}</a>     31-Dec-2026 02:37:25     {bytes}\n");
    }
    page + "</pre><hr></body>\n</html>\n"
}

impl Site {
    fn put(&mut self, name: &str, lead_h: u32, message: &Message) {
        let path = path(message.hour, name, lead_h);
        self.files.insert(path, message.bytes());
    }

    /// Everything that a run has, up to a lead.
    fn publish(&mut self, hour: u8, last_lead_h: u32) {
        let message = |name, lead_h| Message {
            hour,
            ..Message::new(name, lead_h)
        };
        for name in ["CLAT", "CLON", "HSURF"] {
            self.put(name, 0, &message(name, 0));
        }
        for variable in &VARIABLES {
            for lead_h in variable.leads() {
                if lead_h <= last_lead_h {
                    self.put(variable.name, lead_h, &message(variable.name, lead_h));
                }
            }
        }
    }

    fn answer(&mut self, path: &str) -> Vec<u8> {
        self.asked.push(path.to_owned());
        let answer = |status: &str, body: &[u8]| {
            let length = body.len();
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n\r\n");
            [head.as_bytes(), body].concat()
        };
        if let Some((part, status)) = self.broken
            && path.contains(part)
        {
            return answer(status, b"");
        }
        if let Some(body) = self.files.get(path) {
            return answer("200 OK", body);
        }
        let mut files = self.files.iter().filter_map(|(file, body)| {
            let name = file.strip_prefix(path)?;
            Some((name, body.len()))
        });
        match files.next() {
            Some(first) if path.ends_with('/') => {
                let page = page(path, std::iter::once(first).chain(files));
                answer("200 OK", page.as_bytes())
            }
            _ => answer("404 Not Found", b""),
        }
    }

    /// How many times files or lists of a variable were asked for.
    fn count(&self, name: &str) -> usize {
        let part = format!("/{name}/");
        self.asked
            .iter()
            .filter(|path| path.contains(&part))
            .count()
    }
}

struct Stand {
    dir: PathBuf,
    site: Arc<Mutex<Site>>,
    host: Url,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read_path(socket: &mut TcpStream) -> Option<String> {
    let (mut request, mut byte) = (Vec::new(), [0]);
    while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap_or(0) == 1 {
        request.push(byte[0]);
    }
    let request = String::from_utf8(request).unwrap();
    request.split(' ').nth(1).map(str::to_owned)
}

impl Stand {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-icon-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let site = Arc::new(Mutex::new(Site::default()));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::clone(&site);
        thread::spawn(move || {
            for socket in listener.incoming() {
                let (mut socket, site) = (socket.unwrap(), Arc::clone(&shared));
                thread::spawn(move || {
                    if let Some(path) = read_path(&mut socket) {
                        let answer = lock(&site).answer(&path);
                        let _ = socket.write_all(&answer);
                    }
                });
            }
        });
        let host = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        Self { dir, site, host }
    }

    /// The first run is published up to a lead.
    fn published(name: &str, last_lead_h: u32) -> Self {
        let stand = Self::new(name);
        stand.site().publish(0, last_lead_h);
        stand
    }

    fn site(&self) -> MutexGuard<'_, Site> {
        lock(&self.site)
    }

    fn loader(&self, last_lead_h: u32) -> Arc<Loader> {
        self.loader_for(area(), last_lead_h)
    }

    fn loader_for(&self, area: Area, last_lead_h: u32) -> Arc<Loader> {
        let limits = Limits {
            all: 2_000_000_000,
            nwp: 1_900_000_000,
            service: 100_000_000,
        };
        let now = || UtcInstant::from_unix(NOW, 0).ok();
        let traffic = Traffic::open(&self.dir, limits, now().unwrap()).unwrap();
        let route = Route {
            downloader: Arc::new(Downloader::plain(traffic, 800_000_000, now)),
            provider: Arc::new(Provider::new("dwd", Channel::Nwp, IN_FLIGHT, 100_000)),
            base: self.host.clone(),
        };
        let store = SnapshotStore::open(&self.dir, Mode::Shadow).unwrap();
        let mut loader = loader(route, area, store, self.catalog(), Arc::new(now)).unwrap();
        loader.last_lead_h = last_lead_h;
        Arc::new(loader)
    }

    fn try_load(&self, hour: u8, last_lead_h: u32) -> Result<Report, LoadError> {
        block_on(load(&self.loader(last_lead_h), start(hour)))
    }

    fn load(&self, hour: u8, last_lead_h: u32) -> Report {
        self.try_load(hour, last_lead_h).unwrap()
    }

    fn catalog(&self) -> Catalog {
        Catalog::open(&self.dir, Mode::Shadow).unwrap()
    }

    fn fields(&self, hour: u8) -> Vec<Available> {
        let source = SOURCE.parse().unwrap();
        self.catalog().loaded(&source, start(hour)).unwrap()
    }

    /// The only field of a variable at the end of a period.
    fn field(&self, hour: u8, name: &str, timing: Timing) -> FieldRecord {
        let mut fields = self.fields(hour);
        fields.retain(|one| one.record.key.variable == name && one.record.key.timing == timing);
        assert_eq!(fields.len(), 1, "{name}");
        fields.remove(0).record
    }

    fn excerpt(&self, record: &FieldRecord) -> Excerpt {
        let store = SnapshotStore::open(&self.dir, Mode::Shadow).unwrap();
        Excerpt::decode(&store.object(record.sha256).unwrap()).unwrap()
    }

    /// All fields of a run belong to one series.
    fn series(&self, hour: u8) -> FieldSeries {
        let fields = self.fields(hour);
        let mut all = fields.iter().map(|one| one.record.series());
        let first = all.next().unwrap();
        assert!(all.all(|one| one == first));
        first
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    runtime.unwrap().block_on(work)
}

fn start(hour: u8) -> UtcSecond {
    format!("2026-12-30T{hour:02}:00:00Z").parse().unwrap()
}

fn time(lead_h: i64) -> UtcSecond {
    start(0).checked_add(lead_h * 3600).unwrap()
}

fn over(start_h: i64, end_h: i64, statistic: domain::Statistic) -> Timing {
    let interval = Interval::new(time(start_h), time(end_h)).unwrap();
    Timing::Over(interval, statistic)
}

fn named(name: &str) -> &'static Variable {
    let mut all = VARIABLES.iter().chain([&SURFACE, &LATITUDE, &LONGITUDE]);
    all.find(|one| one.name == name).unwrap()
}

fn real_rain() -> Vec<u8> {
    let digits = REAL_RAIN.as_bytes().chunks(2);
    let bytes = digits.map(|two| u8::from_str_radix(str::from_utf8(two).unwrap(), 16).unwrap());
    bytes.collect()
}

/// Fields at +0 and at every later lead.
const FIRST: usize = 6;
const USUAL: usize = 8;
/// The surface and the coordinates of the nodes.
const CONSTANTS: usize = 3;

#[test]
fn real_message_has_a_sum_without_duration() {
    let bytes = real_rain();
    let fields = read_cells(&bytes).unwrap();
    let [field] = &fields[..] else {
        panic!("{} fields", fields.len());
    };
    let run: UtcSecond = "2026-12-31T00:00:00Z".parse().unwrap();
    assert_eq!((field.run, field.start, field.end), (run, run, run));
    assert_eq!(field.statistic, Statistic::Sum);
    assert_eq!(field.unit, SourceUnit::KilogramPerSquareMetre);
    assert_eq!((field.centre, field.level), (DWD, Level::Surface));
    let name = "a27b8de618c411e4820ab5b098c6a5c0:2949120";
    assert_eq!(
        (field.grid.name().as_str(), field.grid.earth_shape),
        (name, 6)
    );
    assert_eq!(field.value(2_949_119), Some(0.0));
    assert_eq!(field.value(2_949_120), None);
    // The synthetic messages have the same grid section, except for the number of cells.
    let grid = |bytes: &[u8]| {
        let mut section = bytes[16..].to_vec();
        while section[4] != 3 {
            let length = u32::from_be_bytes(section[..4].try_into().unwrap());
            section.drain(..length as usize);
        }
        [&section[..6], &section[10..35]].concat()
    };
    assert_eq!(grid(&bytes), grid(&Message::new("PS", 0).bytes()));

    // It is not a regular grid, and edges of the triangles are not their centres.
    let unsupported = |result: Result<(), GribError>| {
        assert!(
            matches!(result, Err(GribError::Unsupported { .. })),
            "{result:?}"
        );
    };
    unsupported(read_message(&bytes).map(drop));
    let edges = Message {
        place_in_cell: 3,
        ..Message::new("U_10M", 0)
    };
    unsupported(read_cells(&edges.bytes()).map(drop));
    // Without a sum it is a rate, which has another unit.
    let rate = Message {
        period: (0, 0, None),
        ..Message::new("TOT_PREC", 0)
    };
    let refused = read_cells(&rate.bytes()).map(drop);
    assert!(matches!(refused, Err(GribError::UnknownParameter(_))));
}

#[test]
fn values_belong_to_the_nodes_of_the_coordinate_files() {
    let stand = Stand::published("nodes", 0);
    let patch = patch();
    let mut temperature = Message::new("T_2M", 0);
    let mut values = vec![280.0; CELLS as usize];
    for node in &patch {
        values[node.index as usize] = node.value;
    }
    let lowest = patch.iter().map(|node| node.value).fold(280.0, f64::min);
    temperature.pack(lowest as f32, 9, values.into_iter());
    stand.site().put("T_2M", 0, &temperature);
    let report = stand.load(0, 0);
    assert!(report.is_complete(), "{report:?}");

    let record = stand.field(0, "T_2M", Timing::Instant(time(0)));
    let geometry = stand.catalog().geometry(record.geometry).unwrap();
    let excerpt = stand.excerpt(&record);
    assert_eq!(
        (geometry.nodes().len(), excerpt.values().len()),
        (NODES, NODES)
    );
    for wanted in &patch {
        let mut nodes = geometry.nodes().iter().zip(excerpt.values());
        let (node, value) = nodes.find(|(node, _)| node.index == wanted.index).unwrap();
        assert_eq!((node.lat, node.lon), (wanted.lat, wanted.lon));
        assert_eq!(node.surface_m, Some(3205.0));
        assert!((f64::from(value.unwrap()) - wanted.value).abs() < 1e-4);
    }
    // The hut is closest to the cell that the specification names.
    let nearest = geometry.nearest(42.53494, 74.528937).unwrap();
    assert_eq!(nearest.index, 101_849);
    assert!(geometry.allows_correction());
}

#[test]
fn run_becomes_fields_with_units_and_intervals() {
    let stand = Stand::published("run", 2);
    let report = stand.load(0, 2);
    assert!(report.is_complete(), "{report:?}");
    let all = FIRST + 2 * USUAL;
    assert_eq!((report.new, report.known, report.rejected), (all, 0, 0));
    assert_eq!(stand.fields(0).len(), all + CONSTANTS);
    let now = Timing::Instant(time(2));
    let sum = over(0, 2, domain::Statistic::Sum);
    let max = over(1, 2, domain::Statistic::Max);
    for (name, timing, level, unit, value) in [
        ("T_2M", now, AT_2_M, SourceUnit::Kelvin, 265.25),
        ("RELHUM_2M", now, AT_2_M, SourceUnit::Percent, 70.0),
        ("PS", now, GROUND, SourceUnit::Pascal, 67_000.0),
        ("U_10M", now, AT_10_M, SourceUnit::MetrePerSecond, -3.5),
        ("V_10M", now, AT_10_M, SourceUnit::MetrePerSecond, 1.25),
        (
            "TOT_PREC",
            sum,
            GROUND,
            SourceUnit::KilogramPerSquareMetre,
            0.75,
        ),
        ("CLCT", now, GROUND, SourceUnit::Percent, 80.0),
        ("VMAX_10M", max, AT_10_M, SourceUnit::MetrePerSecond, 9.5),
    ] {
        let record = stand.field(0, name, timing);
        assert_eq!((record.key.level, record.unit), (level, unit), "{name}");
        assert_eq!(record.key.access, Access::NativeGrib);
        let path = path(0, name, 2);
        assert_eq!(
            record.uri,
            format!("{}{}", stand.host, path.trim_start_matches('/'))
        );
        assert_eq!(
            stand.excerpt(&record).values(),
            &[Some(value); NODES],
            "{name}"
        );
    }
    let hut = |name| {
        let record = stand.field(0, name, Timing::Instant(time(0)));
        assert_eq!(record.unit, SourceUnit::Degree);
        let node = stand.catalog().geometry(record.geometry).unwrap();
        let place = node.nodes().iter().position(|node| node.index == 101_849);
        stand.excerpt(&record).values()[place.unwrap()]
    };
    assert_eq!(
        (hut("CLAT"), hut("CLON")),
        (Some(42.551_743), Some(74.515_625))
    );
    let wrong = block_on(load(
        &stand.loader(2),
        "2026-12-30T03:00:00Z".parse().unwrap(),
    ));
    assert!(matches!(wrong, Err(LoadError::Run(6))));
}

#[test]
fn step_changes_after_78_hours() {
    let stand = Stand::published("step", LAST_LEAD_H);
    // Nothing is wrong with files that nobody needs.
    let odd = Message::new("T_2M", 79);
    stand.site().put("T_2M", 79, &odd);
    let loader = stand.loader(LAST_LEAD_H);
    let (progress, run) = block_on(async {
        let run = prepare(&loader, start(0)).await.unwrap();
        (files(&loader, &run, &[]).await.unwrap(), run)
    });
    let report = &progress.report;
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(progress.files.len(), 85 * 6 + 84 + 96);
    let mut before = 0;
    for file in &progress.files {
        // The nearest hours come first.
        assert!(before <= file.lead_h);
        before = file.lead_h;
        let is_whole = file.lead_h <= 78 || file.lead_h % 3 == 0;
        assert!(is_whole || file.variable.name == "VMAX_10M");
    }
    let names = |lead_h| {
        let files = progress
            .files
            .iter()
            .filter(move |file| file.lead_h == lead_h);
        files.map(|file| file.variable.name).collect::<Vec<_>>()
    };
    for lead_h in [78, 81, 96] {
        assert_eq!(names(lead_h).len(), USUAL, "{lead_h}");
    }
    for lead_h in [79, 80, 95] {
        assert_eq!(names(lead_h), ["VMAX_10M"], "{lead_h}");
    }
    assert!(!names(0).contains(&"TOT_PREC"));

    // Every period keeps its own length: a sum is that of the run, a maximum of an hour.
    for (name, timing) in [
        ("T_2M", Timing::Instant(time(81))),
        ("TOT_PREC", over(0, 81, domain::Statistic::Sum)),
        ("VMAX_10M", over(80, 81, domain::Statistic::Max)),
    ] {
        let variable = named(name);
        assert_eq!(variable.timing(run.start, 81).unwrap(), timing);
        let good = Message::new(name, 81);
        cut(&good.bytes(), variable, &run, 81).unwrap();
        // A maximum over three hours is not that of the last one.
        let mut long = good;
        if name == "VMAX_10M" {
            long.period.0 = 78 * 60;
            let refused = cut(&long.bytes(), variable, &run, 81).err().unwrap();
            assert!(refused.to_string().ends_with("another start"), "{refused}");
        }
    }
}

#[test]
fn plan_adds_up_the_lists_and_loads_nothing() {
    let stand = Stand::published("plan", 3);
    stand.site().asked.clear();
    let left = |stand: &Stand| block_on(plan(&stand.loader(3), start(0))).unwrap();
    let all = left(&stand).unwrap();
    assert!(stand.site().asked.iter().all(|path| path.ends_with('/')));
    let count = |name: &str| all.fields[name].requests;
    let counts = ["T_2M", "TOT_PREC", "VMAX_10M"].map(count);
    assert_eq!((all.fields.len(), counts), (8, [4, 3, 3]));
    let bytes = |name: &str| -> u64 {
        let site = stand.site();
        let files = (0..=3).filter_map(|lead_h| site.files.get(&path(0, name, lead_h)));
        files.map(|file| file.len() as u64).sum()
    };
    for (name, cost) in &all.fields {
        assert_eq!(cost.bytes, bytes(name), "{name}");
    }

    // A field that is left out is left out for all hours, and comes later.
    let rest = block_on(load_without(&stand.loader(3), start(0), &["VMAX_10M"])).unwrap();
    assert!(rest.is_complete(), "{rest:?}");
    let fields = stand.fields(0);
    assert!(
        fields
            .iter()
            .all(|one| one.record.key.variable != "VMAX_10M")
    );
    let gusts = left(&stand).unwrap();
    assert_eq!(gusts.fields.keys().collect::<Vec<_>>(), [&"VMAX_10M"]);
    assert_eq!(stand.load(0, 3).new, 3);
    stand.site().asked.clear();
    assert_eq!(left(&stand), Some(Plan::default()));
    assert!(stand.site().asked.is_empty());

    let empty = Stand::new("plan-empty");
    assert_eq!(left(&empty), None);
}

#[test]
fn repeated_load_takes_only_what_is_absent() {
    let stand = Stand::published("again", 1);
    let report = stand.load(0, 3);
    let first = FIRST + USUAL;
    assert_eq!(report.unpublished_from, [(None, 2)].into());
    assert_eq!((report.new, report.known), (first, 0));
    assert!(report.failures.is_empty() && !report.is_complete());

    // A later file of one variable is there before an earlier one.
    let before = stand.fields(0);
    stand.site().publish(0, 3);
    let late = stand.site().files.remove(&path(0, "PS", 2)).unwrap();
    stand.site().asked.clear();
    let report = stand.load(0, 3);
    assert_eq!((report.new, report.known), (2 * USUAL - 1, first));
    assert!(report.unpublished_from.is_empty());
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!((failure.lead_h, failure.field.as_str()), (2, "PS"));
    for path in &stand.site().asked {
        assert!(
            ["s/", "PT002H00M.grib2", "PT003H00M.grib2"]
                .iter()
                .any(|end| path.ends_with(end))
        );
    }

    stand.site().files.insert(path(0, "PS", 2), late);
    stand.site().asked.clear();
    let report = stand.load(0, 3);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!((report.new, report.known), (1, first + 2 * USUAL - 1));
    // The list and the only file.
    assert_eq!(stand.site().asked.len(), 2);
    let after = stand.fields(0);
    assert!(before.iter().all(|one| after.contains(one)));

    stand.site().asked.clear();
    assert!(stand.load(0, 3).is_complete());
    assert!(stand.site().asked.is_empty());
}

#[test]
fn nodes_are_read_once_for_every_version_of_the_grid() {
    let stand = Stand::published("grid", 0);
    stand.load(0, 0);
    let asked = |stand: &Stand| {
        let site = stand.site();
        ["HSURF", "CLAT", "CLON"].map(|name| site.count(name))
    };
    assert_eq!(asked(&stand), [1, 1, 1]);
    let first = stand.series(0);

    // The same grid: only the heights are read again, and the series goes on.
    stand.site().publish(6, 0);
    assert!(stand.load(6, 0).is_complete());
    assert_eq!(asked(&stand), [2, 1, 1]);
    assert_eq!(stand.series(6), first);

    // A new model surface on the same grid starts a new series with the same nodes.
    stand.site().publish(12, 0);
    let raised = Message {
        hour: 12,
        values: Values::Same(3249.0),
        ..Message::new("HSURF", 0)
    };
    stand.site().put("HSURF", 0, &raised);
    assert!(stand.load(12, 0).is_complete());
    assert_eq!(asked(&stand), [3, 1, 1]);
    let second = stand.series(12);
    assert_ne!(second, first);
    assert_eq!(second.grid, first.grid);
    let geometry = |series: &FieldSeries| stand.catalog().geometry(series.geometry).unwrap();
    assert_eq!(geometry(&second).place(), geometry(&first).place());
    assert_eq!(geometry(&second).nodes()[5].surface_m, Some(3249.0));

    // Another UUID, the nodes have moved.
    let mut moved = Message::new("CLON", 0);
    moved.pack(
        -180.0,
        7,
        places().iter().map(|place| place.1 + 1.0 / 128.0),
    );
    let mut site = stand.site();
    site.publish(18, 0);
    let files: Vec<String> = site.files.keys().cloned().collect();
    for path in files.iter().filter(|path| path.contains("T18:00")) {
        let name = path.trim_start_matches('/').split('/').nth(6).unwrap();
        let message = if name == "CLON" {
            moved.clone()
        } else {
            Message::new(name, 0)
        };
        let message = Message {
            hour: 18,
            uuid: [7; 16],
            ..message
        };
        site.put(name, 0, &message);
    }
    drop(site);
    assert!(stand.load(18, 0).is_complete());
    assert_eq!(asked(&stand), [4, 2, 2]);
    let third = stand.series(18);
    assert_ne!(third.grid, first.grid);
    assert_ne!(geometry(&third).place(), geometry(&first).place());
}

#[test]
fn same_uuid_with_other_cells_is_another_grid() {
    let small = Message::new("PS", 0);
    let large = Message {
        cells: CELLS + 1,
        ..small.clone()
    };
    let name = |message: &Message| read_cells(&message.bytes()).unwrap()[0].grid.name();
    assert_ne!(name(&small), name(&large));
}

#[test]
fn field_of_another_grid_is_not_placed_on_the_old_nodes() {
    let stand = Stand::published("mixed", 1);
    let other = Message {
        uuid: [7; 16],
        ..Message::new("T_2M", 1)
    };
    stand.site().put("T_2M", 1, &other);
    let report = stand.load(0, 1);
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!((failure.lead_h, failure.field.as_str()), (1, "T_2M"));
    assert!(
        failure.reason.ends_with("another grid"),
        "{}",
        failure.reason
    );
    // The other fields are good.
    assert_eq!(report.new, FIRST + USUAL - 1);
}

#[test]
fn nothing_is_kept_without_the_nodes_and_their_heights() {
    let radians = |name: &str| {
        let mut message = Message::new(name, 0);
        let part = |place: &(f64, f64)| if name == "CLAT" { place.0 } else { place.1 };
        message.pack(
            -4.0,
            13,
            places().iter().map(|place| part(place).to_radians()),
        );
        message
    };
    let mut east = Message::new("CLON", 0);
    east.pack(
        0.0,
        7,
        places().iter().map(|place| place.1.rem_euclid(360.0)),
    );
    let other = |name| Message {
        uuid: [7; 16],
        ..Message::new(name, 0)
    };
    let high = Message {
        values: Values::Same(31_430.0),
        ..Message::new("HSURF", 0)
    };
    let cases = [
        ("no height", "HSURF", None),
        ("no place", "CLON", None),
        ("other lat", "CLAT", Some(other("CLAT"))),
        ("other lon", "CLON", Some(other("CLON"))),
        ("lat in radians", "CLAT", Some(radians("CLAT"))),
        ("lon in radians", "CLON", Some(radians("CLON"))),
        ("lon from 0", "CLON", Some(east)),
        ("lon for lat", "CLAT", Some(Message::new("CLON", 0))),
        ("too high", "HSURF", Some(high)),
    ];
    let stand = Stand::new("nothing");
    for (what, name, message) in cases {
        let mut site = stand.site();
        site.publish(0, 0);
        match message {
            Some(message) => site.put(name, 0, &message),
            None => drop(site.files.remove(&path(0, name, 0))),
        }
        drop(site);
        let result = stand.try_load(0, 0);
        let is_right = match &result {
            Err(LoadError::Unpublished) => what.starts_with("no "),
            Err(LoadError::NoSurface(_)) => !what.starts_with("no "),
            _ => false,
        };
        assert!(is_right, "{what}: {result:?}");
        assert!(stand.fields(0).is_empty(), "{what}");
    }
    stand.site().publish(0, 0);
    assert!(stand.load(0, 0).is_complete());
}

#[test]
fn area_needs_neighbours_on_every_side() {
    let field = |name, change: usize| {
        let mut message = Message::new(name, 0);
        let mut all = places().to_vec();
        if let Some(place) = all.get_mut(change) {
            *place = (0.0, 0.0);
        }
        let values = all.into_iter();
        if name == "CLAT" {
            message.pack(LOWEST_LAT, 8, values.map(|place| place.0));
        } else {
            message.pack(-180.0, 7, values.map(|place| place.1));
        }
        read_cells(&message.bytes()).unwrap().remove(0)
    };
    for absent in 0..NEIGHBOURS.len() {
        let nodes = around(area(), &field("CLAT", absent), &field("CLON", absent));
        let reason = nodes.err().unwrap().to_string();
        assert_eq!(reason, "the grid does not cover the area");
    }
    let nodes = around(
        area(),
        &field("CLAT", usize::MAX),
        &field("CLON", usize::MAX),
    )
    .unwrap();
    assert_eq!(nodes.len(), NODES);
    assert!(nodes.is_sorted_by_key(|(index, _)| *index));
}

#[test]
fn message_has_to_be_that_of_its_file() {
    type Change = fn(&mut Message);
    let changes: [(&str, Change); 9] = [
        ("centre", |one| one.centre = 98),
        ("run", |one| one.hour = 6),
        ("parameter", |one| one.parameter = (0, 0, 6)),
        ("level", |one| one.surface = (103, 10)),
        ("level", |one| one.second = 101),
        ("statistic", |one| one.period = (0, 60, Some(0))),
        ("start", |one| one.period = (120, 120, None)),
        ("start", |one| one.period = (1, 1, None)),
        ("shape of the Earth", |one| one.earth = 0),
    ];
    let refusal = |message: &Message, name: &str, lead_h| {
        let Err(FieldError::Unlike(reason)) = read(&message.bytes(), named(name), start(0), lead_h)
        else {
            panic!("{name}");
        };
        reason
    };
    read(&Message::new("T_2M", 1).bytes(), named("T_2M"), start(0), 1).unwrap();
    for (what, change) in changes {
        let mut wrong = Message::new("T_2M", 1);
        change(&mut wrong);
        assert_eq!(
            refusal(&wrong, "T_2M", 1),
            format!("the message has another {what}")
        );
    }
    let longer = Message::new("TOT_PREC", 2);
    assert!(refusal(&longer, "TOT_PREC", 1).ends_with("another end"));
    // A height above something else than the sea.
    let mut above = Message::new("HSURF", 0);
    above.second = 255;
    assert!(refusal(&above, "HSURF", 0).ends_with("another level"));
}

#[test]
fn impossible_values_are_kept_as_rejected() {
    let stand = Stand::published("impossible", 1);
    let hot = Message {
        values: Values::Same(900.0),
        ..Message::new("T_2M", 1)
    };
    stand.site().put("T_2M", 1, &hot);
    let report = stand.load(0, 1);
    assert_eq!((report.new, report.rejected), (FIRST + USUAL, 1));
    let at_1 = Timing::Instant(time(1));
    let record = stand.field(0, "T_2M", at_1);
    assert_eq!(record.rejection.unwrap(), "900 K is not possible");

    // The provider repairs the file.
    stand.site().publish(0, 1);
    let report = stand.load(0, 1);
    assert!(report.is_complete());
    assert_eq!((report.new, report.known), (1, FIRST + USUAL - 1));
    assert!(stand.field(0, "T_2M", at_1).rejection.is_none());

    let rain = named("TOT_PREC");
    // A little less than nothing can come from the packing.
    assert!(rain.rejection(&[None, Some(-0.03)], 0.05).is_none());
    assert!(rain.rejection(&[Some(-0.06)], 0.05).is_some());
    assert!(rain.rejection(&[None], 0.05).is_some());
}

#[test]
fn list_of_files_is_read_strictly() {
    let dir = "/weather/T_2M/s/";
    let names = [
        ("PT000H00M.grib2", 197),
        ("PT001H00M.grib2", 3_324_871),
        ("PT001H30M.grib2", 5),
        ("PT2H00M.grib2", 5),
        ("PT+12H00M.grib2", 5),
        ("PT003H00M.grib2.tmp", 5),
        ("other", 5),
    ];
    let good = page(dir, names.into_iter());
    let files = read_list(good.as_bytes(), dir).unwrap();
    assert_eq!(files, BTreeMap::from([(0, 197), (1, 3_324_871)]));
    let empty = page(dir, std::iter::empty());
    assert!(read_list(empty.as_bytes(), dir).unwrap().is_empty());

    let cut = &good[..good.find("PT001H00M").unwrap()];
    let unsized_file = good.replace("     3324871", "     -");
    for wrong in [cut, &unsized_file, "", "<html>Maintenance</html>\n"] {
        assert!(read_list(wrong.as_bytes(), dir).is_err(), "{wrong}");
    }
    assert!(read_list(good.as_bytes(), "/weather/T_2M/").is_err());
    assert!(read_list(good.as_bytes(), "/weather/PS/s/").is_err());
}

#[test]
fn absent_variable_does_not_stop_the_others() {
    let stand = Stand::published("absent", 6);
    stand.site().broken = Some(("/RELHUM_2M/", "500 Internal Server Error"));
    let report = stand.load(0, 6);
    assert!(report.stopped.is_none(), "{report:?}");
    // One failure stands for the whole list.
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.new, FIRST + 6 * USUAL - 7);
    // A mirror may still have it.
    assert!(report.is_of_host());

    // The same when the list is good and the files are not.
    let stand = Stand::published("damaged", 6);
    for lead_h in 0..=6 {
        let wrong = Message {
            centre: 98,
            ..Message::new("RELHUM_2M", lead_h)
        };
        stand.site().put("RELHUM_2M", lead_h, &wrong);
    }
    let report = stand.load(0, 6);
    assert!(report.stopped.is_none(), "{report:?}");
    assert_eq!(
        (report.failures.len(), report.new),
        (7, FIRST + 6 * USUAL - 7)
    );
    let paths = |site: &Site| site.asked.clone();
    // Nothing else is left to load, so the bad files end it before all are tried.
    stand.site().asked.clear();
    let report = stand.load(0, 6);
    assert!(matches!(report.stopped, Some(LoadError::Useless)));
    assert!(paths(&stand.site()).len() <= 1 + 4 + IN_FLIGHT);
}

#[test]
fn provider_that_refuses_is_left_alone() {
    let stand = Stand::published("refused", 9);
    stand.site().broken = Some(("PT003H00M", "403 Forbidden"));
    let report = stand.load(0, 9);
    assert!(
        matches!(report.stopped, Some(LoadError::Download { .. })),
        "{report:?}"
    );
    assert!(report.is_of_host());
    // What has come is not lost.
    assert_eq!(stand.fields(0).len(), report.new + CONSTANTS);
    assert!(report.new >= FIRST + 2 * USUAL - 1);
    assert!(!stand.site().asked.iter().any(|path| path.contains("PT005")));

    let stand = Stand::published("no-list", 9);
    stand.site().broken = Some(("/T_2M/r/2026-12-30T00:00/s/", "403 Forbidden"));
    let report = stand.load(0, 9);
    assert!(
        matches!(report.stopped, Some(LoadError::Download { .. })),
        "{report:?}"
    );
    assert_eq!((report.new, stand.site().count("PS")), (0, 0));
}

#[test]
fn provider_without_lists_is_left_alone() {
    let stand = Stand::published("broken-lists", 1);
    stand.load(0, 0);
    stand.site().asked.clear();
    stand.site().broken = Some(("s/", "500 Internal Server Error"));
    let report = stand.load(0, 1);
    assert!(matches!(report.stopped, Some(LoadError::Useless)));
    // Each list has four attempts.
    assert_eq!(stand.site().asked.len(), 4 * 4);
}

#[derive(Deserialize)]
struct Sources {
    crop_wgs84: BTreeMap<String, i32>,
    budget: BTreeMap<String, serde_json::Value>,
    provider_limits: BTreeMap<String, BTreeMap<String, u32>>,
    sources: Vec<serde_json::Value>,
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let text = fs::read_to_string(format!("{NWP}sources.yaml")).unwrap();
    let all: Sources = serde_saphyr::from_str(&text).unwrap();
    let ours = all.sources.iter().find(|one| one["id"] == SOURCE).unwrap();
    let list = |key: &str| -> Vec<String> { serde_json::from_value(ours[key].clone()).unwrap() };
    let mut names = list("surface");
    names.extend(list("extra"));
    assert!(VARIABLES.iter().map(|one| one.name).eq(names));
    assert_eq!(
        list("static"),
        [LATITUDE.name, LONGITUDE.name, SURFACE.name]
    );
    let leads = |key: &str| -> Vec<u32> {
        let parts: Vec<[u32; 3]> = serde_json::from_value(ours[key].clone()).unwrap();
        let part = |[first, last, step]: [u32; 3]| (first..=last).step_by(step as usize);
        parts.into_iter().flat_map(part).collect()
    };
    let surface = leads("surface_leads");
    assert_eq!(named("T_2M").leads(), surface);
    assert_eq!(named("TOT_PREC").leads(), surface[1..]);
    assert_eq!(named("VMAX_10M").leads(), leads("extra_leads"));
    let hours: Vec<u8> = (0..24).step_by(RUN_PERIOD_H.into()).collect();
    assert_eq!(ours["run_hours"], serde_json::json!(hours));

    let stand = Stand::new("specification");
    let loader = stand.loader(LAST_LEAD_H);
    let ours_url = url(&loader, RUN.parse().unwrap(), named("T_2M"), Some(72));
    let wanted = ours["url"].as_str().unwrap();
    let wanted = wanted.replace("{VAR}", "T_2M").replace("{L3}", "072");
    let wanted = wanted.replace("{ISO}", "2026-12-30T00:00");
    assert_eq!(
        wanted,
        format!("{HOST}{}", ours_url.path().trim_start_matches('/'))
    );
    let area = area();
    let sides = ["south", "north", "west", "east"].map(|side| all.crop_wgs84[side]);
    assert_eq!(sides, [area.lat.0, area.lat.1, area.lon.0, area.lon.1]);
    assert_eq!(all.budget["max_message_bytes"], MESSAGE_MAX_BYTES);
    assert_eq!(all.budget["parallel_decodes"], DECODERS);
    let limits = &all.provider_limits["dwd"];
    assert_eq!(limits["in_flight"] as usize, IN_FLIGHT);
    assert_eq!(limits["starts_per_second"], STARTS_PER_SECOND);
}

#[test]
fn forecast_reads_what_is_loaded() {
    let model = ala::ingest::MODELS.iter().find(|one| one.source == SOURCE);
    let model = model.unwrap();
    let mut fields = model.moments();
    fields.extend([model.water(), model.gust()]);
    assert_eq!(fields.len(), VARIABLES.len());
    for field in fields {
        let is_it = |one: &&Variable| (one.name, one.level) == (field.variable, field.level);
        let own = VARIABLES.iter().find(is_it).unwrap();
        assert!(field.quantity.convert(1.0, own.unit).is_some(), "{field:?}");
        // The maxima keep their own periods, the others have to lie on the leads.
        if !matches!(own.kind, Kind::HourlyMax) {
            let read = field.leads.all().skip(1);
            assert!(read.eq(own.leads().into_iter().filter(|lead| *lead > 0)));
        }
    }
}

/// The synthetic grid has nothing around the other area, so the error tells that its nodes
/// were looked for and those of the former place were not taken.
#[test]
fn nodes_of_another_area_are_found_anew() {
    let stand = Stand::new("area");
    stand.site().publish(0, 0);
    assert!(stand.load(0, 0).is_complete());
    for hour in [0, 6] {
        stand.site().publish(hour, 0);
        let before = stand.site().count("CLAT");
        let loader = stand.loader_for(other_area(), 0);
        let error = block_on(load(&loader, start(hour))).unwrap_err();
        drop(loader);
        let reason = error.to_string();
        assert!(reason.contains("does not cover the area"), "{reason}");
        assert_eq!(stand.site().count("CLAT"), before + 1);
    }
    // The first area still has its own ones.
    let before = stand.site().count("CLAT");
    assert!(stand.load(6, 0).is_complete());
    assert_eq!(stand.site().count("CLAT"), before);
}
