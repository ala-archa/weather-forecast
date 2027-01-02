#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::thread;

use serde::Deserialize;

use ala::domain::{FieldSeries, Interval, Level, Mode, SourceUnit, Statistic};
use ala::geo::{Grid, Zone};
use ala::ingest::{GFS_COLUMN, read_profile};
use ala::store::{Available, Channel, Limits, Traffic};

use super::super::product::{GFS025, LAST_LEAD_H, RUN_PERIOD_H};
use super::*;
use crate::download::{Downloader, Provider};

mod aifs;
pub(crate) mod gefs;
mod gfs_window;
pub(crate) mod ifs;
pub(crate) mod ifs_ens;

/// That of the first grid.
pub(crate) fn area() -> Area {
    Area::of(Grid::new(Zone::DEFAULT, 459_531, 4_710_825)).unwrap()
}

/// Two degrees to the west and one to the south.
pub(crate) fn other_area() -> Area {
    Area {
        lat: (40, 43),
        lon: (71, 74),
    }
}

const RUN: &str = "2026-12-29T00:00:00Z";
const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../doc/ala-archa-rust-spec-v1.0/nwp/"
);
const NOW: i64 = 1_798_550_000;
const NODES: usize = 15 * 15;

/// A message with the same value everywhere, which takes no place.
#[derive(Clone)]
pub(crate) struct Message {
    name: &'static str,
    place: String,
    /// Start and end after the run and the code of the statistic of WMO.
    period: (u32, u32, Option<u8>),
    centre: u8,
    /// Hour of the start of the run.
    hour: u8,
    parameter: [u8; 3],
    surface: (u8, u32),
    /// Kind of the other side of a layer.
    to: u8,
    member: Option<u8>,
    west: u32,
    value: f32,
    /// Cut to the area by the service, its rows go from south to north.
    is_window: bool,
}

impl Message {
    pub fn is(&self, name: &str) -> bool {
        self.name == name
    }

    /// Of the first run, momentary at the lead.
    fn new(name: &'static str, lead_h: u32) -> Self {
        let (place, parameter, surface, value) = match name {
            "HGT" => ("surface", [0, 3, 5], (1, 0), 3205.5),
            "TMP" => ("2 m above ground", [0, 0, 0], (103, 2), 265.25),
            "DPT" => ("2 m above ground", [0, 0, 6], (103, 2), 260.5),
            "PRES" => ("surface", [0, 3, 0], (1, 0), 67_000.0),
            "UGRD" => ("10 m above ground", [0, 2, 2], (103, 10), -3.5),
            "VGRD" => ("10 m above ground", [0, 2, 3], (103, 10), 1.25),
            "GUST" => ("surface", [0, 2, 22], (1, 0), 9.5),
            "APCP" => ("surface", [0, 1, 8], (1, 0), 0.75),
            "VIS" => ("surface", [0, 19, 0], (1, 0), 24_100.0),
            "CAPE" => ("surface", [0, 7, 6], (1, 0), 12.0),
            "TCDC" => ("entire atmosphere", [0, 6, 1], (10, 0), 80.0),
            "DSWRF" => ("surface", [0, 4, 192], (1, 0), 300.0),
            other => panic!("{other}"),
        };
        Self {
            name,
            place: place.to_owned(),
            period: (lead_h, lead_h, None),
            centre: 7,
            hour: 0,
            parameter,
            surface,
            to: 255,
            member: None,
            west: 0,
            value,
            is_window: false,
        }
    }

    /// Of the first run at a level of pressure.
    fn aloft(name: &'static str, level_hpa: u16, lead_h: u32) -> Self {
        let (parameter, value) = match name {
            "HGT" => ([0, 3, 5], 12_300.0 - 13.0 * f32::from(level_hpa)),
            "TMP" => ([0, 0, 0], 150.0 + 0.16 * f32::from(level_hpa)),
            "SPFH" => ([0, 1, 0], 0.000_5),
            "UGRD" => ([0, 2, 2], f32::from(level_hpa) / -100.0),
            "VGRD" => ([0, 2, 3], 2.5),
            other => panic!("{other}"),
        };
        Self {
            name,
            place: format!("{level_hpa} mb"),
            period: (lead_h, lead_h, None),
            centre: 7,
            hour: 0,
            parameter,
            surface: (100, u32::from(level_hpa) * 100),
            to: 255,
            member: None,
            west: 0,
            value,
            is_window: false,
        }
    }

    fn over(name: &'static str, start_h: u32, end_h: u32) -> Self {
        let statistic = if name == "APCP" { 1 } else { 0 };
        Self {
            period: (start_h, end_h, Some(statistic)),
            ..Self::new(name, end_h)
        }
    }

    fn line(&self, number: usize, offset: usize) -> String {
        let time = match self.period {
            (_, 0, None) => "anl".to_owned(),
            (_, end, None) => format!("{end} hour fcst"),
            (start, end, Some(1)) => format!("{start}-{end} hour acc fcst"),
            (start, end, Some(_)) => format!("{start}-{end} hour ave fcst"),
        };
        let (name, place, hour) = (self.name, &self.place, self.hour);
        let member = match self.member {
            None => String::new(),
            Some(0) => "ENS=low-res ctl".to_owned(),
            Some(member) => format!("ENS=+{member}"),
        };
        format!("{number}:{offset}:d=20261229{hour:02}:{name}:{place}:{time}:{member}\n")
    }

    fn bytes(&self) -> Vec<u8> {
        let section = |number: u8, parts: &[&[u8]]| {
            let body = parts.concat();
            let length = u32::try_from(body.len() + 5).unwrap();
            [&length.to_be_bytes()[..], &[number], &body[..]].concat()
        };
        let whole = |numbers: &[u32]| -> Vec<u8> {
            numbers.iter().flat_map(|one| one.to_be_bytes()).collect()
        };
        let date = [0x07, 0xEA, 12, 29];
        let (start, end, statistic) = self.period;
        let identification = section(
            1,
            &[
                &[0, self.centre, 0, 0, 2, 1, 1],
                &date,
                &[self.hour, 0, 0],
                &[0, 1],
            ],
        );
        let degree = 1_000_000;
        let east = (self.west + 359_750_000) % (360 * degree);
        // South is a sign and a size.
        let south = 0x8000_0000 | (90 * degree);
        let (size, first, last, mode) = if self.is_window {
            let (west, east) = (self.west + 72_750_000, self.west + 76_250_000);
            ([15, 15], [40_750_000, west], [44_250_000, east], 0x40)
        } else {
            ([1440, 721], [90 * degree, self.west], [south, east], 0)
        };
        let count = size[0] * size[1];
        let grid = section(
            3,
            &[
                &[0],
                &whole(&[count]),
                &[0, 0, 0, 0, 6],
                &[0; 15],
                &whole(&[size[0], size[1], 0, u32::MAX, first[0], first[1]]),
                &[48],
                &whole(&[last[0], last[1], 250_000, 250_000]),
                &[mode],
            ],
        );
        let template = match (self.member, statistic) {
            (None, None) => 0,
            (Some(_), None) => 1,
            (None, Some(_)) => 8,
            (Some(_), Some(_)) => 11,
        };
        let (kind, height) = self.surface;
        let mut product = vec![0, 0, 0, template, self.parameter[1], self.parameter[2]];
        product.extend([2, 0, 96, 0, 0, 0, 1]);
        product.extend(whole(&[start]));
        product.extend([kind, 0]);
        product.extend(whole(&[height]));
        product.extend([self.to, 0, 0, 0, 0, 0]);
        if let Some(member) = self.member {
            product.extend([3, member, 30]);
        }
        if let Some(statistic) = statistic {
            let hours = u8::try_from(u32::from(self.hour) + end).unwrap();
            let [century, year, month, day] = date;
            let day = day + hours / 24;
            assert!(day <= 31, "the next month is not needed yet");
            product.extend([century, year, month, day, hours % 24, 0, 0]);
            product.push(1);
            product.extend(whole(&[0]));
            product.extend([statistic, 2, 1]);
            product.extend(whole(&[end - start]));
            product.push(255);
            product.extend(whole(&[0]));
        }
        let packing = section(
            5,
            &[
                &whole(&[count]),
                &[0, 0],
                &self.value.to_be_bytes(),
                &[0; 6],
            ],
        );
        let body = [
            identification,
            grid,
            section(4, &[&product]),
            packing,
            section(6, &[&[255]]),
            section(7, &[]),
        ]
        .concat();
        let length = (body.len() as u64 + 20).to_be_bytes();
        let head = [b'G', b'R', b'I', b'B', 0, 0, self.parameter[0], 2];
        [&head[..], &length, &body, b"7777"].concat()
    }
}

/// Everything that a file has at a lead.
pub(crate) fn messages(lead_h: u32) -> Vec<Message> {
    let mut all: Vec<Message> = [
        "VIS", "GUST", "PRES", "HGT", "TMP", "DPT", "UGRD", "VGRD", "CAPE", "TCDC",
    ]
    .map(|name| Message::new(name, lead_h))
    .to_vec();
    if lead_h > 0 {
        let window = (lead_h - 1) / 6 * 6;
        all.push(Message::over("APCP", window, lead_h));
        // It is written twice in the first window.
        all.push(Message::over("APCP", 0, lead_h));
        all.push(Message::over("TCDC", window, lead_h));
        all.push(Message::over("DSWRF", window, lead_h));
    }
    // The real files have the levels at every lead and more of them.
    for level in [775, 750, 700, 650, 600, 550, 500, 450, 400, 350] {
        for name in ["HGT", "TMP", "SPFH", "UGRD", "VGRD"] {
            all.push(Message::aloft(name, level, lead_h));
        }
    }
    all
}

#[derive(Default)]
pub(crate) struct Site {
    pub files: BTreeMap<String, Vec<u8>>,
    /// Given once instead of the files.
    stale: BTreeMap<String, Vec<u8>>,
    /// Answers with this status to everything that has the text in its path.
    pub broken: Option<(&'static str, &'static str)>,
    pub asked: Vec<String>,
    /// Files that the service with the windows has, by their names.
    windows: BTreeMap<String, Vec<Message>>,
    /// Given instead of a window for what has this text in its address.
    pub page: Option<(&'static str, Vec<u8>)>,
}

impl Site {
    /// The same file at the service that cuts it.
    pub fn publish_window(&mut self, hour: u8, lead_h: u32, messages: &[Message]) {
        let name = format!("gfs.t{hour:02}z.pgrb2.0p25.f{lead_h:03}");
        let windows = messages.iter().map(|one| Message {
            hour,
            is_window: true,
            ..one.clone()
        });
        self.windows.insert(name, windows.collect());
    }

    /// Every combination of the names and the levels that the file has, like the service.
    fn window(&self, query: &str) -> Option<Vec<u8>> {
        let asked: Vec<&str> = query.split('&').collect();
        let is_asked = |kind: &str, name: &str| {
            let wanted = format!("{kind}_{}=on", name.replace(' ', "_"));
            asked.contains(&&*wanted)
        };
        let name = asked.iter().find_map(|one| one.strip_prefix("file="))?;
        let area = [
            "subregion=",
            "toplat=44.25",
            "leftlon=72.75",
            "rightlon=76.25",
            "bottomlat=40.75",
        ];
        assert!(area.iter().all(|one| asked.contains(one)), "{query}");
        let found = self.windows.get(name)?.iter();
        let found = found.filter(|one| is_asked("var", one.name) && is_asked("lev", &one.place));
        Some(found.flat_map(Message::bytes).collect())
    }

    pub fn publish(&mut self, hour: u8, lead_h: u32, messages: &[Message]) {
        let path = format!("/gfs.20261229/{hour:02}/atmos/gfs.t{hour:02}z.pgrb2.0p25.f{lead_h:03}");
        self.publish_at(path, hour, messages);
    }

    fn publish_at(&mut self, path: String, hour: u8, messages: &[Message]) {
        let (index, body) = file(hour, messages);
        self.files.insert(format!("{path}.idx"), index);
        self.files.insert(path, body);
    }

    fn answer(&mut self, request: &str) -> Vec<u8> {
        let path = request.split(' ').nth(1).unwrap();
        self.asked.push(path.to_owned());
        let answer = |status: &str, headers: String, body: &[u8]| {
            let length = body.len();
            let head = format!("HTTP/1.1 {status}\r\nContent-Length: {length}\r\n{headers}\r\n");
            [head.as_bytes(), body].concat()
        };
        if let Some((part, status)) = self.broken
            && path.contains(part)
        {
            return answer(status, String::new(), b"");
        }
        let window = path.split_once('?').map(|(_, query)| match &self.page {
            Some((part, page)) if query.contains(part) => Some(page.clone()),
            _ => self.window(query),
        });
        let file = |site: &mut Self| {
            let stale = site.stale.remove(path);
            stale.or_else(|| site.files.get(path).cloned())
        };
        let Some(body) = window.unwrap_or_else(|| file(self)) else {
            return answer("404 Not Found", String::new(), b"");
        };
        let tag = format!("ETag: \"{}\"\r\n", Sha256Digest::of(&body));
        let lower = request.to_ascii_lowercase();
        let header = |name: &str| {
            let line = lower.lines().find_map(|line| line.strip_prefix(name));
            line.map(|value| value.trim().to_owned())
        };
        if header("if-match:").is_some_and(|wanted| !tag.contains(&wanted)) {
            return answer("412 Precondition Failed", String::new(), b"");
        }
        let Some(range) = header("range:") else {
            return answer("200 OK", tag, &body);
        };
        let (first, last) = range
            .strip_prefix("bytes=")
            .unwrap()
            .split_once('-')
            .unwrap();
        let (first, last): (usize, usize) = (first.parse().unwrap(), last.parse().unwrap());
        let size = body.len();
        let headers = format!("{tag}Content-Range: bytes {first}-{last}/{size}\r\n");
        answer("206 Partial Content", headers, &body[first..=last])
    }
}

/// Index and contents of a file.
fn file(hour: u8, messages: &[Message]) -> (Vec<u8>, Vec<u8>) {
    let (mut index, mut body) = (String::new(), Vec::new());
    // Something that nobody needs is the last, as in the real files.
    let last = Message::new("HGT", 200);
    for (number, message) in messages.iter().chain([&last]).enumerate() {
        let message = Message {
            hour,
            ..message.clone()
        };
        index += &message.line(number + 1, body.len());
        body.extend(message.bytes());
    }
    (index.into_bytes(), body)
}

pub(crate) struct Stand {
    pub product: &'static Product,
    pub area: Area,
    pub dir: PathBuf,
    site: Arc<Mutex<Site>>,
    pub host: Url,
}

impl Drop for Stand {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn read_request(socket: &mut TcpStream) -> String {
    let (mut request, mut byte) = (Vec::new(), [0]);
    while !request.ends_with(b"\r\n\r\n") && socket.read(&mut byte).unwrap_or(0) == 1 {
        request.push(byte[0]);
    }
    String::from_utf8(request).unwrap()
}

impl Stand {
    /// The run has the first leads without the last one.
    fn new(name: &str, leads: u32) -> Self {
        let stand = Self::empty(name, &GFS025);
        for lead_h in 0..leads {
            stand.site().publish(0, lead_h, &messages(lead_h));
        }
        stand
    }

    pub fn empty(name: &str, product: &'static Product) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-load-{name}-{}", std::process::id()));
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
                    let request = read_request(&mut socket);
                    if !request.is_empty() {
                        let answer = lock(&site).answer(&request);
                        let _ = socket.write_all(&answer);
                    }
                });
            }
        });
        let host = Url::parse(&format!("http://127.0.0.1:{port}/")).unwrap();
        Self {
            product,
            area: area(),
            dir,
            site,
            host,
        }
    }

    pub fn site(&self) -> MutexGuard<'_, Site> {
        lock(&self.site)
    }

    fn try_load(&self, run: &str, last_lead_h: u32) -> Result<Report, LoadError> {
        self.load_by(Arc::new(now), run, last_lead_h)
    }

    fn load_by(&self, clock: Now, run: &str, last_lead_h: u32) -> Result<Report, LoadError> {
        let loader = self.loader(clock, last_lead_h);
        block_on(loader.load(run.parse().unwrap()))
    }

    fn loader(&self, clock: Now, last_lead_h: u32) -> Arc<Loader> {
        self.loader_of(clock, last_lead_h, |loader| loader)
    }

    fn loader_of(
        &self,
        clock: Now,
        last_lead_h: u32,
        set_up: impl FnOnce(Loader) -> Loader,
    ) -> Arc<Loader> {
        let limits = Limits {
            all: 2_000_000_000,
            nwp: 1_900_000_000,
            service: 100_000_000,
        };
        let traffic = Traffic::open(&self.dir, limits, now().unwrap()).unwrap();
        let route = Route {
            downloader: Arc::new(Downloader::plain(traffic, 800_000_000, now)),
            provider: Arc::new(Provider::new("aws_noaa", Channel::Nwp, IN_FLIGHT, 100_000)),
            base: self.host.clone(),
        };
        let loader = Loader::new(
            route,
            (self.product, self.area),
            last_lead_h,
            SnapshotStore::open(&self.dir, Mode::Shadow).unwrap(),
            self.catalog(),
            clock,
        )
        .unwrap();
        Arc::new(set_up(loader))
    }

    fn load(&self, last_lead_h: u32) -> Report {
        self.try_load(RUN, last_lead_h).unwrap()
    }

    pub fn catalog(&self) -> Catalog {
        Catalog::open(&self.dir, Mode::Shadow).unwrap()
    }

    pub fn fields(&self, run: &str) -> Vec<Available> {
        let source = self.product.source.parse().unwrap();
        self.catalog()
            .loaded(&source, run.parse().unwrap())
            .unwrap()
    }

    /// The only revision of a field of the first run.
    fn field(&self, name: &str, timing: Timing) -> FieldRecord {
        let mut fields = self.fields(RUN);
        fields.retain(|one| {
            let key = &one.record.key;
            let is_aloft = matches!(key.level, Level::PressureHpa(_));
            key.variable == name && key.timing == timing && !is_aloft
        });
        assert_eq!(fields.len(), 1, "{name}");
        assert_eq!(fields[0].revision, 1);
        fields.remove(0).record
    }

    fn excerpt(&self, record: &FieldRecord) -> Excerpt {
        let store = SnapshotStore::open(&self.dir, Mode::Shadow).unwrap();
        Excerpt::decode(&store.object(record.sha256).unwrap()).unwrap()
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build();
    runtime.unwrap().block_on(work)
}

fn now() -> Option<UtcInstant> {
    UtcInstant::from_unix(NOW, 0).ok()
}

fn hour(lead_h: i64) -> UtcSecond {
    let run: UtcSecond = RUN.parse().unwrap();
    run.checked_add(lead_h * 3600).unwrap()
}

fn at(lead_h: i64) -> Timing {
    Timing::Instant(hour(lead_h))
}

fn over(start_h: i64, end_h: i64, statistic: Statistic) -> Timing {
    let interval = Interval::new(hour(start_h), hour(end_h)).unwrap();
    Timing::Over(interval, statistic)
}

/// What the specification says about a product, together with the limits of its provider.
/// The place of its files and its leads are compared here.
fn specified(product: &Product, member: Option<u8>) -> serde_json::Value {
    let text = fs::read_to_string(format!("{FIXTURES}sources.yaml")).unwrap();
    let all: serde_json::Value = serde_saphyr::from_str(&text).unwrap();
    let sources = all["sources"].as_array().unwrap();
    let ours = sources.iter().find(|one| one["id"] == product.source);
    let ours = ours.unwrap();
    assert_eq!(ours["provider"], product.provider);
    let leads = serde_json::json!([[0, LAST_LEAD_H, product.step_h]]);
    assert_eq!(ours["surface_leads"], leads);
    let hours: Vec<u8> = (0..24).step_by(product.run_period_h.into()).collect();
    assert_eq!(ours["run_hours"], serde_json::json!(hours));
    let address = match ours["url"].as_str() {
        Some(url) => url.to_owned(),
        None => {
            let base = all["ecmwf_bases"][0].as_str().unwrap();
            format!("{base}{}", ours["path"].as_str().unwrap())
        }
    };
    let address = address.replace("{D}", "20261229").replace("{H}", "00");
    let address = address.replace("{L3}", "072").replace("{L}", "72");
    let name = member.map_or(String::new(), |member| match member {
        0 => "c00".to_owned(),
        member => format!("p{member:02}"),
    });
    let (path, _) = product.paths(RUN.parse().unwrap(), 72, member);
    assert_eq!(
        address.replace("{MEM}", &name),
        format!("{}{path}", product.bases[0])
    );
    ours.clone()
}

fn names(all: &[Variable]) -> serde_json::Value {
    all.iter().map(|one| one.name).collect()
}

fn wish_of(variable: &'static Variable, member: Option<u8>, periods: Vec<Period>) -> Wish {
    Wish {
        variable,
        member,
        periods,
        is_borrowed: false,
    }
}

/// Fields of the levels of pressure at every third lead.
const PROFILE: usize = 8 * 5;
/// Fields of the leads 0, 1 to 6 and 7, without the profiles of 3 and 6.
const FIRST: usize = 9 + PROFILE;
const USUAL: usize = 11;
const SECOND_WINDOW: usize = 12;

#[test]
fn run_becomes_fields_with_units_and_intervals() {
    let stand = Stand::new("run", 8);
    let report = stand.load(7);
    assert!(report.is_complete(), "{report:?}");
    let all = FIRST + 6 * USUAL + 2 * PROFILE + SECOND_WINDOW;
    assert_eq!((report.new, report.known, report.rejected), (all, 0, 0));
    // The model surface is one more.
    assert_eq!(stand.fields(RUN).len(), all + 1);

    let two = Level::AboveGroundM(2);
    let ten = Level::AboveGroundM(10);
    let sum = |start| over(start, 7, Statistic::Sum);
    for (name, timing, level, unit, value) in [
        ("HGT", at(0), Level::Surface, SourceUnit::Metre, 3205.5),
        ("TMP", at(0), two, SourceUnit::Kelvin, 265.25),
        ("TMP", at(7), two, SourceUnit::Kelvin, 265.25),
        ("DPT", at(7), two, SourceUnit::Kelvin, 260.5),
        ("PRES", at(7), Level::Surface, SourceUnit::Pascal, 67_000.0),
        ("UGRD", at(7), ten, SourceUnit::MetrePerSecond, -3.5),
        ("VGRD", at(7), ten, SourceUnit::MetrePerSecond, 1.25),
        (
            "GUST",
            at(7),
            Level::Surface,
            SourceUnit::MetrePerSecond,
            9.5,
        ),
        (
            "APCP",
            sum(6),
            Level::Surface,
            SourceUnit::KilogramPerSquareMetre,
            0.75,
        ),
        (
            "APCP",
            sum(0),
            Level::Surface,
            SourceUnit::KilogramPerSquareMetre,
            0.75,
        ),
        ("VIS", at(7), Level::Surface, SourceUnit::Metre, 24_100.0),
        (
            "CAPE",
            at(7),
            Level::Surface,
            SourceUnit::JoulePerKilogram,
            12.0,
        ),
        ("TCDC", at(7), Level::Atmosphere, SourceUnit::Percent, 80.0),
        (
            "DSWRF",
            over(6, 7, Statistic::Mean),
            Level::Surface,
            SourceUnit::WattPerSquareMetre,
            300.0,
        ),
    ] {
        let record = stand.field(name, timing);
        assert_eq!((record.key.level, record.unit), (level, unit), "{name}");
        assert_eq!(record.key.access, Access::NativeGrib);
        assert!(record.uri.starts_with(stand.host.as_str()) && record.uri.contains("#bytes="));
        let excerpt = stand.excerpt(&record);
        assert_eq!(excerpt.values(), &[Some(value); NODES], "{name}");
    }
    // Every value knows its node and the height of the model there.
    let record = stand.field("TMP", at(7));
    let geometry = stand.catalog().geometry(record.geometry).unwrap();
    let first = geometry.nodes()[0];
    assert_eq!(
        (first.lat, first.lon, first.surface_m),
        (44.25, 72.75, Some(3205.5))
    );
    assert_eq!(geometry.nodes().len(), NODES);
    assert!(geometry.allows_correction());
}

#[test]
fn profile_is_taken_every_three_hours() {
    let stand = Stand::new("profile", 5);
    assert!(stand.load(4).is_complete());
    let mut aloft = stand.fields(RUN);
    aloft.retain(|one| matches!(one.record.key.level, Level::PressureHpa(_)));
    assert_eq!(aloft.len(), 2 * PROFILE);
    let mut levels = BTreeSet::new();
    for one in &aloft {
        let record = &one.record;
        let Level::PressureHpa(level) = record.key.level else {
            continue;
        };
        levels.insert(level);
        assert!([at(0), at(3)].contains(&record.key.timing));
        let unit = match record.key.variable.as_str() {
            "HGT" => SourceUnit::Metre,
            "TMP" => SourceUnit::Kelvin,
            "SPFH" => SourceUnit::KilogramPerKilogram,
            _ => SourceUnit::MetrePerSecond,
        };
        assert_eq!(record.unit, unit);
        let mut names = GFS025.variables.iter().map(|one| one.name);
        let name = names.find(|name| *name == record.key.variable);
        let sent = Message::aloft(name.unwrap(), level, 0).value;
        assert_eq!(stand.excerpt(record).values(), &[Some(sent); NODES]);
    }
    assert!(levels.iter().eq(&[400, 450, 500, 550, 600, 650, 700, 750]));

    // The evaluation gets the levels above the ground of the model, 3205.5 m.
    let known = stand.fields(RUN);
    let geometry = stand.catalog().geometry(known[0].record.geometry).unwrap();
    let node = geometry.nodes()[0].index;
    let store = SnapshotStore::open(&stand.dir, Mode::Shadow).unwrap();
    let times = (hour(0), hour(3));
    let profile = read_profile(&GFS_COLUMN, &known, times, (&geometry, node), &store).unwrap();
    // 750 and 700 hPa are below the pressure at the ground, 670 hPa.
    assert_eq!(profile.levels().len(), 6);
    let excluded = profile.excluded().iter();
    assert!(excluded.map(|(p, _)| p.hpa()).eq([750.0, 700.0]));
    assert!((profile.levels()[0].height - 3850.0).abs() < 1e-3);
}

#[test]
fn absent_level_is_named() {
    let stand = Stand::new("level", 0);
    let mut some = messages(0);
    some.retain(|one| (one.name, one.place.as_str()) != ("TMP", "600 mb"));
    stand.site().publish(0, 0, &some);
    let report = stand.load(0);
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!(failure.field, "TMP at 600 hPa");
    assert_eq!(report.new, FIRST - 1);
}

#[test]
fn repeated_load_takes_only_what_is_absent() {
    let stand = Stand::new("again", 3);
    let report = stand.load(5);
    let first = FIRST + 2 * USUAL;
    assert_eq!(report.unpublished_from, [(None, 3)].into());
    assert_eq!((report.new, report.known), (first, 0));
    assert!(report.failures.is_empty() && !report.is_complete());

    let before = stand.fields(RUN);
    stand.site().publish(0, 3, &messages(3));
    stand.site().asked.clear();
    let report = stand.load(3);
    assert!(report.is_complete());
    assert_eq!((report.new, report.known), (USUAL + PROFILE, first));
    // Nothing of the earlier files is asked for again.
    assert!(stand.site().asked.iter().all(|path| path.contains(".f003")));
    assert_eq!(stand.site().asked.len(), USUAL + PROFILE + 1);
    let after = stand.fields(RUN);
    assert!(before.iter().all(|one| after.contains(one)));

    stand.site().asked.clear();
    assert_eq!(stand.load(3).known, first + USUAL + PROFILE);
    assert!(stand.site().asked.is_empty());
}

#[test]
fn plan_reads_one_index_and_loads_nothing() {
    let stand = Stand::new("plan", 13);
    let left = || {
        let loader = stand.loader(Arc::new(now), 12);
        block_on(loader.plan(RUN.parse().unwrap())).unwrap()
    };
    let plan = left().unwrap();
    let asked = std::mem::take(&mut stand.site().asked);
    assert!(
        asked.len() == 1 && asked[0].ends_with(".f006.idx"),
        "{asked:?}"
    );
    assert_eq!(plan.fields["VIS"].requests, 13);
    // At the levels every third hour. A sum may need two fields of one file.
    assert_eq!(plan.fields["SPFH"].requests, 5 * 8);
    assert_eq!(plan.fields["APCP"].requests, 6 + 6 * 2);

    // It is exactly what the load then takes.
    let left_out = &["VIS", "APCP"];
    let loader = stand.loader(Arc::new(now), 12);
    let report = block_on(loader.load_without(RUN.parse().unwrap(), left_out)).unwrap();
    drop(loader);
    assert!(report.is_complete(), "{report:?}");
    let mut bytes: BTreeMap<String, Cost> = BTreeMap::new();
    for one in stand.fields(RUN) {
        let (_, range) = one.record.uri.split_once("#bytes=").unwrap();
        let (first, last) = range.split_once('-').unwrap();
        let [first, last] = [first, last].map(|one| one.parse::<u64>().unwrap());
        let cost = bytes.entry(one.record.key.variable).or_default();
        cost.requests += 1;
        cost.bytes += last - first + 1;
    }
    for name in ["TMP", "GUST", "TCDC", "UGRD"] {
        assert_eq!(bytes[name], plan.fields[name], "{name}");
    }
    let rest = left().unwrap();
    assert_eq!(rest.fields.keys().collect::<Vec<_>>(), [&"APCP", &"VIS"]);
    assert_eq!(rest.fields["VIS"], plan.fields["VIS"]);
    assert!(stand.load(12).is_complete());
    stand.site().asked.clear();
    assert_eq!(left(), Some(Plan::default()));
    assert!(stand.site().asked.is_empty());

    stand.site().files.clear();
    let next = stand.loader(Arc::new(now), 12);
    let next = block_on(next.plan("2026-12-29T06:00:00Z".parse().unwrap()));
    assert_eq!(next.unwrap(), None);
}

#[test]
fn absent_variable_does_not_stop_the_others() {
    let stand = Stand::new("absent", 1);
    let mut some = messages(7);
    some.retain(|one| one.name != "DPT" && (one.name, one.period.2) != ("TCDC", None));
    for lead_h in 1..7 {
        stand.site().publish(0, lead_h, &messages(lead_h));
    }
    stand.site().publish(0, 7, &some);
    let report = stand.load(7);
    let [failure] = &report.failures[..] else {
        panic!("{report:?}");
    };
    assert_eq!((failure.lead_h, failure.field.as_str()), (7, "DPT"));
    assert_eq!(
        report.new,
        FIRST + 6 * USUAL + 2 * PROFILE + SECOND_WINDOW - 1
    );
    // The mean takes the place of the momentary value and stays a mean.
    stand.field("TCDC", over(6, 7, Statistic::Mean));
    assert!(
        !stand
            .fields(RUN)
            .iter()
            .any(|one| { one.record.key.variable == "TCDC" && one.record.key.timing == at(7) })
    );
    stand.field("TCDC", at(6));
}

#[test]
fn replaced_file_is_read_again_with_its_index() {
    let stand = Stand::new("replaced", 2);
    // Both messages have the same length, only the contents can tell them apart.
    let mut old = messages(1);
    let place = |name: &str| old.iter().position(|one| one.name == name).unwrap();
    let (dew, wind) = (place("DPT"), place("UGRD"));
    old.swap(dew, wind);
    let path = "/gfs.20261229/00/atmos/gfs.t00z.pgrb2.0p25.f001";
    let index = file(0, &old).0;
    let mut site = stand.site();
    site.stale.insert(format!("{path}.idx"), index);
    drop(site);
    let report = stand.load(1);
    assert!(report.is_complete(), "{report:?}");
    assert_eq!(report.new, FIRST + USUAL);
    assert_eq!(
        stand.excerpt(&stand.field("DPT", at(1))).values()[0],
        Some(260.5)
    );

    // The file changes after its first message.
    let stand = Stand::new("changed", 2);
    let mut old = file(0, &messages(1)).1;
    old.extend(b"more");
    stand.site().stale.insert(path.to_owned(), old);
    let report = stand.load(1);
    assert!(report.is_complete(), "{report:?}");
    let indexes = |one: &&String| one.ends_with(".f001.idx");
    assert_eq!(stand.site().asked.iter().filter(indexes).count(), 2);
}

#[test]
fn message_has_to_be_the_promised_one() {
    let stand = Stand::new("unlike", 1);
    type Change = fn(&mut Message);
    let changes: [(&str, Change); 7] = [
        ("centre", |one| one.centre = 98),
        ("member", |one| one.member = Some(5)),
        ("parameter", |one| one.parameter = [0, 0, 6]),
        ("level", |one| one.surface = (103, 10)),
        ("statistic", |one| one.period = (0, 1, Some(0))),
        ("start", |one| one.period = (2, 2, None)),
        ("nodes", |one| one.west = 180_000_000),
    ];
    for (what, change) in changes {
        let run: UtcSecond = RUN.parse().unwrap();
        let period = Period {
            statistic: super::super::Statistic::Instant,
            start_h: 1,
            end_h: 1,
        };
        let good = Message::new("TMP", 1);
        let variable = &GFS025.variables[0];
        cut(
            &good.bytes(),
            area(),
            (&GFS025, variable, None),
            run,
            &[period],
        )
        .unwrap();
        let mut wrong = good;
        change(&mut wrong);
        if what == "nodes" {
            // Only the comparison with the model surface notices it.
            let mut all = messages(1);
            all.retain(|one| one.place != "2 m above ground" || one.name != "TMP");
            all.push(wrong);
            stand.site().publish(0, 1, &all);
            let report = stand.load(1);
            assert_eq!(report.failures.len(), 1, "{report:?}");
            // The others are good and nothing is loaded twice but the index.
            assert_eq!(report.new, FIRST + USUAL - 1);
            let asked = stand.site().asked.len();
            assert_eq!(asked, 2 + 1 + FIRST + 2 + USUAL);
            continue;
        }
        let refused = cut(
            &wrong.bytes(),
            area(),
            (&GFS025, variable, None),
            run,
            &[period],
        );
        let Err(FieldError::Unlike(reason)) = refused else {
            panic!("{what}");
        };
        assert_eq!(reason, format!("the message has another {what}"));
    }

    // The same moment of the next run, and a longer sum with the same start.
    let run: UtcSecond = RUN.parse().unwrap();
    let next = Message {
        hour: 6,
        ..Message::new("TMP", 0)
    };
    let longer = Message::over("APCP", 0, 2);
    for (message, position, lead_h, what) in [(next, 0, 6, "run"), (longer, 6, 1, "end")] {
        let variable = &GFS025.variables[position];
        let period = variable.wanted(lead_h)[0][0];
        let refused = cut(
            &message.bytes(),
            area(),
            (&GFS025, variable, None),
            run,
            &[period],
        );
        let reason = refused.err().unwrap().to_string();
        assert!(reason.ends_with(&format!("another {what}")), "{reason}");
    }
}

#[test]
fn impossible_values_are_kept_as_rejected() {
    let stand = Stand::new("impossible", 1);
    let mut all = messages(1);
    all[4].value = 900.0;
    assert_eq!(all[4].name, "TMP");
    stand.site().publish(0, 1, &all);
    let report = stand.load(1);
    assert!(!report.is_complete());
    assert_eq!((report.new, report.rejected), (FIRST + USUAL, 1));
    let record = stand.field("TMP", at(1));
    assert_eq!(record.rejection.unwrap(), "900 K is not possible");
    assert!(stand.field("DPT", at(1)).rejection.is_none());

    // The provider repairs the file, the field gets its second revision.
    stand.site().publish(0, 1, &messages(1));
    let report = stand.load(1);
    assert!(report.is_complete());
    assert_eq!((report.new, report.known), (1, FIRST + USUAL - 1));
    let fields = stand.fields(RUN);
    let mut repaired = fields.iter().filter(|one| one.revision == 2);
    let record = &repaired.next().unwrap().record;
    assert_eq!(
        (record.key.variable.as_str(), record.key.timing),
        ("TMP", at(1))
    );
    assert!(record.rejection.is_none() && repaired.next().is_none());

    let temperature = &GFS025.variables[0];
    assert!(temperature.rejection(&[None, Some(260.0)], 0.0).is_none());
    assert!(temperature.rejection(&[None, None], 0.0).is_some());
    let rain = &GFS025.variables[6];
    // A little less than nothing can come from the packing.
    assert!(rain.rejection(&[Some(-0.03)], 0.05).is_none());
    assert!(rain.rejection(&[Some(-0.06)], 0.05).is_some());
}

#[test]
fn nothing_is_kept_without_the_model_surface() {
    let stand = Stand::new("surface", 0);
    assert!(matches!(
        stand.try_load(RUN, 1),
        Err(LoadError::Unpublished)
    ));
    let mut all = messages(0);
    all.retain(|one| one.name != "HGT");
    stand.site().publish(0, 0, &all);
    assert!(matches!(
        stand.try_load(RUN, 1),
        Err(LoadError::NoSurface(_))
    ));
    let mut high = messages(0);
    high[3].value = 31_430.0;
    stand.site().publish(0, 0, &high);
    assert!(matches!(
        stand.try_load(RUN, 1),
        Err(LoadError::NoSurface(_))
    ));
    assert!(stand.fields(RUN).is_empty());
    let wrong = stand.try_load("2026-12-29T03:00:00Z", 1);
    assert!(matches!(wrong, Err(LoadError::Run(6))));
}

#[test]
fn new_model_surface_starts_a_new_series() {
    let stand = Stand::new("series", 0);
    for (hour, height) in [(0, 3205.0), (6, 3249.0), (12, 3249.0)] {
        let mut all = messages(0);
        all[3].value = height;
        stand.site().publish(hour, 0, &all);
    }
    let series = |hour: u8| -> FieldSeries {
        let run = format!("2026-12-29T{hour:02}:00:00Z");
        assert_eq!(stand.try_load(&run, 0).unwrap().new, FIRST);
        let fields = stand.fields(&run);
        let mut all = fields.iter().map(|one| one.record.series());
        let first = all.next().unwrap();
        assert!(all.all(|one| one == first));
        first
    };
    let (first, second, third) = (series(0), series(6), series(12));
    assert_ne!(first, second);
    assert_eq!(second, third);
}

#[test]
fn provider_that_does_not_help_is_left_alone() {
    let stand = Stand::new("refused", 40);
    let before = stand.load(2).new;
    stand.site().broken = Some((".f003", "403 Forbidden"));
    let report = stand.load(39);
    assert!(
        matches!(report.stopped, Some(LoadError::Download { .. })),
        "{report:?}"
    );
    // What has come is not lost and the other files are not asked for.
    assert_eq!(report.known, before);
    assert_eq!(stand.fields(RUN).len(), before + report.new + 1);
    assert!(!stand.site().asked.iter().any(|path| path.contains(".f02")));

    let stand = Stand::new("broken", 40);
    stand.load(0);
    stand.site().asked.clear();
    stand.site().broken = Some(("gfs", "500 Internal Server Error"));
    let report = stand.load(39);
    assert!(
        matches!(report.stopped, Some(LoadError::Useless)),
        "{report:?}"
    );
    let asked = stand.site().asked.len();
    assert!(asked <= 2 * IN_FLIGHT * 4, "{asked}");
}

#[test]
fn files_without_a_single_field_stop_the_run() {
    let stand = Stand::new("useless", 1);
    for lead_h in 1..40 {
        let mut all = messages(lead_h);
        all.iter_mut().for_each(|one| one.centre = 98);
        stand.site().publish(0, lead_h, &all);
    }
    let report = stand.load(39);
    assert!(
        matches!(report.stopped, Some(LoadError::Useless)),
        "{report:?}"
    );
    assert_eq!(report.new, FIRST);
    assert!(!stand.site().asked.iter().any(|path| path.contains(".f02")));
}

#[test]
fn small_step_of_the_clock_back_loses_nothing() {
    let stand = Stand::new("clock", 2);
    let ticks = AtomicI64::new(0);
    // Every reading is a second before the last one.
    let back = move || {
        let tick = ticks.fetch_add(1, Ordering::Relaxed);
        UtcInstant::from_unix(NOW - tick, 0).ok()
    };
    let report = stand.load_by(Arc::new(back), RUN, 1).unwrap();
    assert!(report.is_complete(), "{report:?}");
}

#[test]
fn one_broken_object_does_not_stop_the_run() {
    let stand = Stand::new("one", 4);
    stand.site().broken = Some((".f002.idx", "500 Internal Server Error"));
    let report = stand.load(3);
    assert!(report.stopped.is_none());
    assert_eq!(report.failures.len(), 1);
    assert_eq!(report.new, FIRST + 2 * USUAL + PROFILE);
}

#[test]
fn real_message_is_cut_to_the_area() {
    let run: UtcSecond = RUN.parse().unwrap();
    let rain = &GFS025.variables[6];
    for (lead_h, value) in [(71, 0.9375), (72, 1.25)] {
        let name = format!("{FIXTURES}fixtures/gfs{lead_h:03}");
        let index = fs::read(format!("{name}.idx")).unwrap();
        let index = Listing::Noaa(Index::noaa(&index, None).unwrap());
        let wish = |variable| {
            let wanted = Variable::wanted(variable, lead_h).into_iter();
            wanted.map(move |periods| wish_of(variable, None, periods))
        };
        // The real files have everything that is wanted, each in its best form.
        for wish in GFS025.variables.iter().flat_map(wish) {
            let (_, periods) = find(&GFS025, &index, &wish, run).unwrap();
            assert_eq!(periods, wish.periods[..1], "{}", wish.variable.name);
        }
        let period = rain.wanted(lead_h)[0][0];
        let bytes = fs::read(format!("{name}.grib2")).unwrap();
        let cut = cut(&bytes, area(), (&GFS025, rain, None), run, &[period]).unwrap();
        let node = cut.nodes.iter().position(|(index, _)| *index == 272_465);
        assert_eq!(cut.excerpt.values()[node.unwrap()], Some(value));
        assert!(cut.rejection.is_none());
    }
}

#[derive(Deserialize)]
struct Sources {
    crop_wgs84: BTreeMap<String, i32>,
    budget: Budget,
    provider_limits: BTreeMap<String, BTreeMap<String, u32>>,
    sources: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct Budget {
    max_message_bytes: u64,
    parallel_decodes: usize,
}

#[test]
fn list_of_fields_is_that_of_the_specification() {
    let text = fs::read_to_string(format!("{FIXTURES}sources.yaml")).unwrap();
    let all: Sources = serde_saphyr::from_str(&text).unwrap();
    let ours = all.sources.iter().find(|one| one["id"] == GFS025.source);
    let ours = ours.unwrap();
    let label = |one: &Variable| {
        let key = one.noaa_key(
            None,
            RUN.parse().unwrap(),
            one.wanted(0).concat().first().copied().unwrap_or(Period {
                statistic: super::super::Statistic::Instant,
                start_h: 0,
                end_h: 0,
            }),
        );
        format!("{}:{}", key.parameter, key.level)
    };
    let (near, aloft) = GFS025.variables.split_at(11);
    let names: Vec<String> = near.iter().map(label).collect();
    assert_eq!(ours["surface"], serde_json::json!(names));
    assert_eq!(
        ours["pressure_hpa"],
        serde_json::json!(GFS_COLUMN.levels_hpa)
    );
    let mut wanted = BTreeSet::new();
    for level in ours["pressure_hpa"].as_array().unwrap() {
        for name in ours["pressure"].as_array().unwrap() {
            wanted.insert(format!("{}:{level} mb", name.as_str().unwrap()));
        }
    }
    assert_eq!(aloft.len(), wanted.len());
    assert_eq!(aloft.iter().map(label).collect::<BTreeSet<_>>(), wanted);
    for lead_h in 0..=9 {
        let is_due = |one: &Variable| one.wanted(lead_h).len() == usize::from(lead_h % 3 == 0);
        assert!(aloft.iter().all(is_due), "{lead_h}");
    }
    assert_eq!(
        ours["pressure_leads"],
        serde_json::json!([[0, LAST_LEAD_H, 3]])
    );
    assert_eq!(ours["static"], serde_json::json!([label(&GFS025.surface)]));
    assert_eq!(
        ours["surface_leads"],
        serde_json::json!([[0, LAST_LEAD_H, 1]])
    );
    let hours: Vec<u8> = (0..24).step_by(RUN_PERIOD_H.into()).collect();
    assert_eq!(ours["run_hours"], serde_json::json!(hours));
    let url = ours["url"].as_str().unwrap();
    let url = url.replace("{D}", "20261229").replace("{H}", "00");
    let (path, _) = GFS025.paths(RUN.parse().unwrap(), 72, None);
    assert_eq!(
        url.replace("{L3}", "072"),
        format!("{}{path}", GFS025.bases[0])
    );
    let Area { lat, lon } = area();
    for (side, ours) in [
        ("south", lat.0),
        ("north", lat.1),
        ("west", lon.0),
        ("east", lon.1),
    ] {
        assert_eq!(all.crop_wgs84[side], ours, "{side}");
    }
    assert_eq!(all.budget.max_message_bytes, MESSAGE_MAX_BYTES);
    assert_eq!(all.budget.parallel_decodes, DECODERS);
    let limits = &all.provider_limits["aws_noaa"];
    assert_eq!(limits["in_flight"] as usize, IN_FLIGHT);
    assert_eq!(limits["starts_per_second"], STARTS_PER_SECOND);
}

/// The requests to the providers, the nodes and the keys in the catalog go by these numbers.
#[test]
fn first_area_is_the_former_one() {
    let first = Area {
        lat: (41, 44),
        lon: (73, 76),
    };
    assert_eq!(area(), first);
    let variables: Vec<_> = GFS025.variables.iter().take(1).collect();
    let query = GFS025.window_query(area(), &variables, RUN.parse().unwrap(), 0);
    let sides = "&subregion=&toplat=44.25&leftlon=72.75&rightlon=76.25&bottomlat=40.75";
    assert!(query.ends_with(sides), "{query}");
    // The smaller grid of the specification had the same area.
    let smaller = Grid::new(Zone::DEFAULT, 460_551, 4_709_805);
    assert_eq!(Area::of(smaller).unwrap(), first);
}

#[test]
fn area_follows_the_grid() {
    let of = |epsg, west, north| {
        let Area { lat, lon } =
            Area::of(Grid::new(Zone::from_epsg(epsg).unwrap(), west, north)).unwrap();
        (lat, lon)
    };
    // The Matterhorn, 45.98 N 7.66 E: the parallel of 46 degrees goes through the grid.
    assert_eq!(of(32_632, 392_500, 5_095_800), ((44, 48), (6, 9)));
    // To the west of Greenwich the numbers still go to the east. Near Mount Whitney.
    assert_eq!(of(32_611, 381_000, 4_052_000), ((35, 38), (-120, -117)));
}

/// Fields of the former place must not look like those of this one.
#[test]
fn another_area_loads_its_own_nodes() {
    let mut stand = Stand::new("area", 1);
    let first = stand.load(0);
    assert!(first.is_complete() && first.new > 0, "{first:?}");
    let known = stand.load(0);
    assert_eq!(known.new, 0);
    stand.area = other_area();
    let report = stand.load(0);
    assert!(report.is_complete(), "{report:?}");
    // The surface is not in the report.
    assert_eq!((report.new, report.known), (first.new, first.known));
    let loader = stand.loader(Arc::new(now), 0);
    let here = loader.known(&GFS025, RUN.parse().unwrap()).unwrap();
    assert_eq!(here.len(), first.new + 1);
    let geometry = stand.catalog().geometry(here[0].geometry).unwrap();
    let node = geometry.nodes()[0];
    assert_eq!((node.lat, node.lon), (43.25, 70.75));
}
