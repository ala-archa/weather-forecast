//! Loads a run of IFS on its native grid from the Single Runs API of Open-Meteo.
//!
//! Every request gives the nearest node of the grid with all variables and hours. A run
//! is kept only when all nodes have come and agree with each other.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use thiserror::Error;
use tokio::task::{JoinError, spawn_blocking};
use url::Url;

use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, GeometryError, HeightCorrection, Interval, Level,
    Origin, Sha256Digest, SourceId, SourceUnit, Statistic, SurfaceNode, TimeError, Timing,
    UtcInstant, UtcSecond,
};
use ala::ingest::{DecodeError, Excerpt};
use ala::store::{
    Admission, Catalog, CatalogError, Purpose, SnapshotStore, StoreError, TrafficError,
};

use super::{Now, Report};
use crate::download::{Ask, DownloadError, Failed, Route};

pub const SOURCE: &str = "ifs_o1280";
pub const URL: &str = "https://single-runs-api.open-meteo.com/v1/forecast";
/// Hours after it may come too, but they are not used.
const LAST_LEAD_H: u32 = 90;
const RUN_PERIOD_S: i64 = 6 * 3600;
const HOUR_S: i64 = 3600;
const GRID: &str = "o1280";
const MODEL: &str = "ecmwf_ifs";
/// Version of everything that makes the kept bytes from the received ones.
const PARSER: &str = "open-meteo-1";

const CENTRE: (f64, f64) = (42.53494, 74.528937);
const OFFSETS_DEG: [f64; 3] = [-0.125, 0.0, 0.125];

/// A real answer has less than 10 kB.
const ANSWER_MAX_BYTES: u64 = 200_000;
pub(super) const IN_FLIGHT: usize = 1;
/// The free API allows 600 requests per minute, all programs of the address together.
pub(super) const STARTS_PER_SECOND: u32 = 2;

#[derive(Debug, Clone, Copy)]
enum Kind {
    Instant,
    /// Over the hour before the label.
    Hour(Statistic),
}

struct Variable {
    name: &'static str,
    level: Level,
    kind: Kind,
    /// As the answer names it.
    label: &'static str,
    unit: SourceUnit,
    /// Between the numbers that the answers have. The provider does not tell how it has
    /// rounded them before.
    step: f64,
    /// Outside of it a value is damaged and not rare weather.
    limits: (f64, f64),
}

const fn variable(
    name: &'static str,
    level: Level,
    kind: Kind,
    (label, unit): (&'static str, SourceUnit),
    step: f64,
    limits: (f64, f64),
) -> Variable {
    Variable {
        name,
        level,
        kind,
        label,
        unit,
        step,
        limits,
    }
}

const VARIABLES: [Variable; 10] = {
    use Kind::{Hour, Instant};
    use Level::{AboveGroundM, Atmosphere, Surface};
    use SourceUnit as Unit;
    const PERCENT: (&str, SourceUnit) = ("%", SourceUnit::Percent);
    const SPEED: (&str, SourceUnit) = ("m/s", SourceUnit::MetrePerSecond);
    [
        variable(
            "temperature_2m",
            AboveGroundM(2),
            Instant,
            ("°C", Unit::Celsius),
            0.1,
            (-100.0, 65.0),
        ),
        variable(
            "relative_humidity_2m",
            AboveGroundM(2),
            Instant,
            PERCENT,
            1.0,
            (0.0, 100.0),
        ),
        variable(
            "surface_pressure",
            Surface,
            Instant,
            ("hPa", Unit::Hectopascal),
            0.1,
            (300.0, 1100.0),
        ),
        variable(
            "wind_speed_10m",
            AboveGroundM(10),
            Instant,
            SPEED,
            0.01,
            (0.0, 150.0),
        ),
        variable(
            "wind_direction_10m",
            AboveGroundM(10),
            Instant,
            ("°", Unit::Degree),
            1.0,
            (0.0, 360.0),
        ),
        variable(
            "wind_gusts_10m",
            AboveGroundM(10),
            Hour(Statistic::Max),
            SPEED,
            0.1,
            (0.0, 150.0),
        ),
        variable(
            "precipitation",
            Surface,
            Hour(Statistic::Sum),
            ("mm", Unit::Millimetre),
            0.1,
            (0.0, 500.0),
        ),
        variable(
            "cloud_cover",
            Atmosphere,
            Instant,
            PERCENT,
            1.0,
            (0.0, 100.0),
        ),
        variable(
            "shortwave_radiation",
            Surface,
            Hour(Statistic::Mean),
            ("W/m²", Unit::WattPerSquareMetre),
            1.0,
            (0.0, 1500.0),
        ),
        variable(
            "cape",
            Surface,
            Instant,
            ("J/kg", Unit::JoulePerKilogram),
            10.0,
            (0.0, 2e4),
        ),
    ]
};

impl Variable {
    /// Nothing for the hour before the start of the run.
    fn timing(&self, run: UtcSecond, lead_h: u32) -> Result<Option<Timing>, TimeError> {
        let end = run.checked_add(i64::from(lead_h) * HOUR_S)?;
        Ok(match self.kind {
            Kind::Instant => Some(Timing::Instant(end)),
            Kind::Hour(_) if lead_h == 0 => None,
            Kind::Hour(statistic) => {
                let start = end.checked_add(-HOUR_S)?;
                Some(Timing::Over(Interval::new(start, end)?, statistic))
            }
        })
    }

    /// Why the values must not be used. A model has no gaps, so one means that not
    /// everything is published yet.
    fn rejection(&self, values: &[Option<f32>]) -> Option<String> {
        let (low, high) = self.limits;
        let mut present = values.iter().flatten().map(|value| f64::from(*value));
        if let Some(wrong) = present.find(|value| !(low..=high).contains(value)) {
            return Some(format!("{wrong} {} is not possible", self.unit));
        }
        let gaps = values.iter().filter(|value| value.is_none()).count();
        (gaps > 0).then(|| format!("{gaps} of {} nodes have no value", values.len()))
    }
}

#[derive(Debug, Error)]
pub enum LoadError {
    #[error("the run has to start at 00, 06, 12 or 18 UTC")]
    Run,
    #[error("the time is not known")]
    Clock,
    /// It is the same status for both.
    #[error("the provider does not have the run yet or refuses the request")]
    Unavailable,
    #[error("{url}: {source}")]
    Download { url: String, source: Box<Failed> },
    #[error("{url}: {source}")]
    Answer { url: String, source: AnswerError },
    #[error("answers for the nodes do not belong together: {0}")]
    Conflict(&'static str),
    #[error("model surface: {0}")]
    Surface(#[from] GeometryError),
    #[error(transparent)]
    Values(#[from] DecodeError),
    #[error("description of the answers: {0}")]
    Description(#[from] serde_json::Error),
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error(transparent)]
    Traffic(#[from] TrafficError),
    #[error(transparent)]
    Time(#[from] TimeError),
    #[error("a thread has failed: {0}")]
    Thread(#[from] JoinError),
}

/// Why an answer with the status 200 is not used.
#[derive(Debug, Error)]
pub enum AnswerError {
    #[error("the answer cannot be read: {0}")]
    Json(#[from] serde_json::Error),
    #[error("the answer is empty")]
    Empty,
    #[error("the answer belongs to another run")]
    Run,
    #[error("the answer is not in UTC")]
    Zone,
    #[error("wrong time {0:?}")]
    Label(String),
    #[error("times of the answer are not every hour")]
    Hours,
    #[error("wrong unit of {0}")]
    Unit(&'static str),
    #[error("{0} is absent")]
    Absent(&'static str),
    #[error("{0} has another number of values than there are times")]
    Length(&'static str),
    #[error("{0}, {1} is not a node of the grid")]
    Node(f64, f64),
    #[error("the node {0}, {1} is not the nearest one")]
    Far(f64, f64),
}

#[derive(Deserialize)]
struct RawAnswer {
    latitude: f64,
    longitude: f64,
    /// Of the model, because the request forbids any correction.
    elevation: f64,
    utc_offset_seconds: i64,
    timezone: String,
    /// It does not come now. If it ever does, it has to be the right one.
    run: Option<Value>,
    hourly_units: BTreeMap<String, String>,
    hourly: RawHourly,
}

#[derive(Deserialize)]
struct RawHourly {
    time: Vec<String>,
    #[serde(flatten)]
    values: BTreeMap<String, Vec<Option<f32>>>,
}

/// Checked, with only those hours that are used.
#[derive(Debug, PartialEq)]
struct Node {
    surface: SurfaceNode,
    /// Hours from the start of the run without gaps.
    leads: u32,
    /// In the order of the variables.
    values: Vec<Vec<Option<f32>>>,
}

/// What stays of an answer besides its values.
#[derive(Serialize)]
struct Request {
    url: String,
    node: u32,
    received_at: String,
    sha256: String,
    last_time: String,
}

/// Says where the fields of a run have come from.
#[derive(Serialize)]
struct Description {
    format: &'static str,
    run: String,
    last_used_time: String,
    requests: Vec<Request>,
}

struct Received {
    /// By the index in the grid, several requests may give the same one.
    nodes: BTreeMap<u32, Node>,
    leads: u32,
    description: Vec<u8>,
    uri: String,
    first_seen: UtcInstant,
    received_at: UtcInstant,
}

struct Keeper {
    store: SnapshotStore,
    catalog: Catalog,
}

pub struct Loader {
    route: Route,
    source: SourceId,
    keeper: Arc<Mutex<Keeper>>,
    now: Now,
}

impl Loader {
    pub fn new(
        route: Route,
        source: SourceId,
        store: SnapshotStore,
        catalog: Catalog,
        now: Now,
    ) -> Self {
        Self {
            route,
            source,
            keeper: Arc::new(Mutex::new(Keeper { store, catalog })),
            now,
        }
    }

    /// Loads the run unless all of it is here. An error leaves nothing of it behind.
    pub async fn load(&self, run: UtcSecond) -> Result<Report, LoadError> {
        if run.unix() % RUN_PERIOD_S != 0 {
            return Err(LoadError::Run);
        }
        let known = self.known(run).await?;
        let all = expected(run, LAST_LEAD_H + 1)?.len();
        let is_whole = |one: &FieldRecord| {
            let same = known.iter().filter(|other| other.geometry == one.geometry);
            same.count() == all
        };
        if known.iter().any(is_whole) {
            return Ok(Report {
                known: all,
                ..Report::default()
            });
        }
        let received = self.receive(run).await?;
        self.keep(run, received, known).await
    }

    /// Whether the provider has a run. One that it surely must have tells apart a run that
    /// is not there yet and a request that has become wrong.
    pub async fn has(&self, run: UtcSecond) -> Result<bool, LoadError> {
        match self.body(&request(&self.route.base, CENTRE, run)).await {
            Ok(_) => Ok(true),
            Err(LoadError::Unavailable) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Bytes that all models have cost in the last 24 hours.
    pub fn spent(&self) -> Result<u64, LoadError> {
        let now = (self.now)().ok_or(LoadError::Clock)?;
        Ok(self.route.downloader.traffic().usage(now)?.nwp.spent)
    }

    /// Good fields that this version of the code has made.
    async fn known(&self, run: UtcSecond) -> Result<Vec<FieldRecord>, LoadError> {
        let (keeper, source) = (Arc::clone(&self.keeper), self.source.clone());
        let known = spawn_blocking(move || lock(&keeper).catalog.loaded(&source, run)).await??;
        let known = known.into_iter().map(|one| one.record);
        Ok(known
            .filter(|record| record.parser == PARSER && record.rejection.is_none())
            .collect())
    }

    async fn receive(&self, run: UtcSecond) -> Result<Received, LoadError> {
        let mut nodes: BTreeMap<u32, Node> = BTreeMap::new();
        let mut requests = Vec::new();
        let mut times: Option<(UtcInstant, UtcInstant)> = None;
        let points = points();
        for point in points {
            let url = request(&self.route.base, point, run);
            let body = self.body(&url).await?;
            // Small corrections of the clock must not reorder the arrival.
            let now = (self.now)().ok_or(LoadError::Clock)?;
            let (first_seen, last) = times.unwrap_or((now, now));
            let received_at = last.max(now);
            times = Some((first_seen, received_at));
            let (node, last_time) = read(&body, point, run).map_err(|source| {
                let url = url.to_string();
                LoadError::Answer { url, source }
            })?;
            requests.push(Request {
                url: url.into(),
                node: node.surface.index,
                received_at: received_at.to_string(),
                sha256: Sha256Digest::of(&body).to_string(),
                last_time: last_time.to_string(),
            });
            if nodes.values().any(|other| other.leads != node.leads) {
                return Err(LoadError::Conflict("they have other hours"));
            }
            if let Some(same) = nodes.get(&node.surface.index) {
                if *same != node {
                    return Err(LoadError::Conflict("one node has two forecasts"));
                }
            } else {
                nodes.insert(node.surface.index, node);
            }
        }
        let has_values = |node: &Node| node.values.iter().flatten().any(Option::is_some);
        let central = requests.get(points.len() / 2).map(|one| one.url.clone());
        let (Some((first_seen, received_at)), Some(leads), Some(central), true) = (
            times,
            nodes.values().map(|node| node.leads).min(),
            central,
            nodes.values().any(has_values),
        ) else {
            return Err(LoadError::Answer {
                url: self.route.base.to_string(),
                source: AnswerError::Empty,
            });
        };
        let last_used_time = run.checked_add(i64::from(leads - 1) * HOUR_S)?;
        let description = serde_json::to_vec(&Description {
            format: "ala-single-run-1",
            run: run.to_string(),
            last_used_time: last_used_time.to_string(),
            requests,
        })?;
        Ok(Received {
            nodes,
            leads,
            uri: format!("{central}#requests={}", Sha256Digest::of(&description)),
            description,
            first_seen,
            received_at,
        })
    }

    async fn body(&self, url: &Url) -> Result<Vec<u8>, LoadError> {
        let ask = Ask {
            url: url.clone(),
            part: None,
            version: None,
            limit: ANSWER_MAX_BYTES,
            purpose: Purpose::Data,
        };
        match self.route.downloader.get(&self.route.provider, &ask).await {
            Ok(answer) => Ok(answer.body.to_vec()),
            Err(failed) if matches!(failed.error, DownloadError::Status(400)) => {
                Err(LoadError::Unavailable)
            }
            Err(failed) => Err(LoadError::Download {
                url: url.to_string(),
                source: Box::new(failed),
            }),
        }
    }

    /// Keeps the bytes first, the catalog may refer only to what is there.
    async fn keep(
        &self,
        run: UtcSecond,
        received: Received,
        known: Vec<FieldRecord>,
    ) -> Result<Report, LoadError> {
        let surfaces = received.nodes.values().map(|node| node.surface).collect();
        // The request has turned the correction off.
        let geometry = Geometry::new(surfaces, HeightCorrection::None)?;
        let (id, place) = (geometry.id(), geometry.place());
        let decoded_at = (self.now)().ok_or(LoadError::Clock)?;
        let decoded_at = decoded_at.max(received.received_at);
        let mut report = Report::default();
        if received.leads <= LAST_LEAD_H {
            report.set_unpublished(None, received.leads);
        }
        let mut taken = Vec::new();
        for (number, lead_h, timing) in expected(run, received.leads)? {
            let variable = &VARIABLES[number];
            let is_known = |record: &FieldRecord| {
                record.geometry == id
                    && record.key.variable == variable.name
                    && record.key.timing == timing
            };
            if known.iter().any(is_known) {
                report.known += 1;
                continue;
            }
            let values: Vec<Option<f32>> = received
                .nodes
                .values()
                .map(|node| node.values[number][lead_h as usize])
                .collect();
            let rejection = variable.rejection(&values);
            let contents = Excerpt::new(variable.step / 2.0, values)?.encode()?;
            let record = FieldRecord {
                key: FieldKey {
                    source: self.source.clone(),
                    access: Access::SingleRunApi,
                    grid: GRID.to_owned(),
                    place,
                    run,
                    member: None,
                    variable: variable.name.to_owned(),
                    level: variable.level,
                    timing,
                },
                geometry: id,
                unit: variable.unit,
                model_version: None,
                parser: PARSER.to_owned(),
                uri: received.uri.clone(),
                published_at: None,
                first_seen: received.first_seen,
                received_at: received.received_at,
                decoded_at,
                sha256: Sha256Digest::of(&contents),
                bytes: contents.len() as u64,
                rejection,
            };
            taken.push((record, contents));
        }
        if taken.is_empty() {
            return Ok(report);
        }
        let (keeper, now) = (Arc::clone(&self.keeper), Arc::clone(&self.now));
        spawn_blocking(move || {
            let mut keeper = lock(&keeper);
            keeper.store.put_object(&received.description)?;
            for (_, contents) in &taken {
                keeper.store.put_object(contents)?;
            }
            keeper.catalog.put_geometry(&geometry)?;
            let records: Vec<FieldRecord> = taken.into_iter().map(|(record, _)| record).collect();
            let now = || now().map(|now| now.max(decoded_at));
            let admissions = keeper.catalog.admit(Origin::Live, &records, now)?;
            let is_new = |one: &&Admission| matches!(one, Admission::New(_));
            report.new = admissions.iter().filter(is_new).count();
            report.rejected = records.iter().filter(|one| one.rejection.is_some()).count();
            Ok(report)
        })
        .await?
    }
}

/// Fields of so many first hours: the number of the variable, the lead and the time.
fn expected(run: UtcSecond, leads: u32) -> Result<Vec<(usize, u32, Timing)>, TimeError> {
    let mut all = Vec::new();
    for lead_h in 0..leads {
        for (number, variable) in VARIABLES.iter().enumerate() {
            if let Some(timing) = variable.timing(run, lead_h)? {
                all.push((number, lead_h, timing));
            }
        }
    }
    Ok(all)
}

/// Latitudes and longitudes that are asked for, the centre is in the middle.
fn points() -> [(f64, f64); 9] {
    let rounded = |degrees: f64| (degrees * 1e6).round() / 1e6;
    std::array::from_fn(|number| {
        (
            rounded(CENTRE.0 + OFFSETS_DEG[number / 3]),
            rounded(CENTRE.1 + OFFSETS_DEG[number % 3]),
        )
    })
}

fn request(url: &Url, (lat, lon): (f64, f64), run: UtcSecond) -> Url {
    let names: Vec<&str> = VARIABLES.iter().map(|variable| variable.name).collect();
    let mut url = url.clone();
    // Without `elevation=nan` the provider moves the values to the height of the ground.
    url.set_query(Some(&format!(
        "latitude={lat}&longitude={lon}&timezone=UTC&elevation=nan&cell_selection=nearest\
         &wind_speed_unit=ms&forecast_days=5&hourly={}&models={MODEL}&run={}",
        names.join(","),
        label(run)
    )));
    url
}

/// Time as the provider writes it.
fn label(time: UtcSecond) -> String {
    let mut text = time.to_string();
    text.truncate("2026-12-29T00:00".len());
    text
}

/// Checks an answer and leaves the hours from the start of the run to the last used one.
/// Returns the last time of the whole answer too.
fn read(body: &[u8], point: (f64, f64), run: UtcSecond) -> Result<(Node, UtcSecond), AnswerError> {
    let answer: RawAnswer = serde_json::from_slice(body)?;
    if let Some(told) = &answer.run
        && !told
            .as_str()
            .is_some_and(|told| told.starts_with(&label(run)))
    {
        return Err(AnswerError::Run);
    }
    if answer.utc_offset_seconds != 0 || !["GMT", "UTC"].contains(&answer.timezone.as_str()) {
        return Err(AnswerError::Zone);
    }
    let hourly = answer.hourly;
    let times = hourly
        .time
        .iter()
        .map(|text| {
            format!("{text}:00Z")
                .parse::<UtcSecond>()
                .map_err(|_| AnswerError::Label(text.clone()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let last_time = *times.last().ok_or(AnswerError::Empty)?;
    // Sums and maxima of an hour would mean something else with another step.
    if answer.hourly_units.get("time").map(String::as_str) != Some("iso8601")
        || !times
            .windows(2)
            .all(|pair| pair[1].unix() - pair[0].unix() == HOUR_S)
    {
        return Err(AnswerError::Hours);
    }
    // The first time is not always the start of the run, but the start has to be there.
    let first = times
        .iter()
        .position(|time| *time == run)
        .ok_or(AnswerError::Run)?;
    let end = times.len().min(first + LAST_LEAD_H as usize + 1);
    let mut values = Vec::with_capacity(VARIABLES.len());
    for variable in &VARIABLES {
        let name = variable.name;
        if answer.hourly_units.get(name).map(String::as_str) != Some(variable.label) {
            return Err(AnswerError::Unit(name));
        }
        let all = hourly.values.get(name).ok_or(AnswerError::Absent(name))?;
        if all.len() != times.len() {
            return Err(AnswerError::Length(name));
        }
        values.push(all[first..end].to_vec());
    }
    let (lat, lon) = (answer.latitude, answer.longitude);
    let place = Place::of(lat, lon).ok_or(AnswerError::Node(lat, lon))?;
    if (lat - point.0).abs() > ROW_DEG || (lon - point.1).abs() > place.step_deg {
        return Err(AnswerError::Far(lat, lon));
    }
    let node = Node {
        surface: SurfaceNode {
            index: place.index,
            lat,
            lon,
            surface_m: Some(answer.elevation),
        },
        leads: (end - first) as u32,
        values,
    };
    Ok((node, last_time))
}

/// Rows between a pole and the equator, the first one has 20 nodes and each next one 4
/// more.
const HALF_ROWS: u32 = 1280;
/// Between two rows.
const ROW_DEG: f64 = 180.0 / (2.0 * HALF_ROWS as f64 + 0.5);
/// The answers have six digits after the point, but of numbers in single precision.
const PLACE_ERROR_DEG: f64 = 2e-5;

/// Node of the octahedral grid O1280 in the northern hemisphere.
struct Place {
    /// From the north pole along the rows, as in the files of ECMWF.
    index: u32,
    /// Between the nodes of the row.
    step_deg: f64,
}

impl Place {
    /// Nothing when there is no node, then the values are of another product.
    fn of(lat: f64, lon: f64) -> Option<Self> {
        // Asymptotic formula for the Gaussian latitudes, far from the pole it is exact
        // to a millionth of a degree.
        let row = ((90.0 - lat) / ROW_DEG + 0.25).round();
        if !(1.0..=f64::from(HALF_ROWS)).contains(&row) {
            return None;
        }
        let row_lat = 90.0 - (row - 0.25) * ROW_DEG;
        let row = row as u32;
        let count = 4 * row + 16;
        let step_deg = 360.0 / f64::from(count);
        let column = (lon.rem_euclid(360.0) / step_deg).round();
        let error = (lon.rem_euclid(360.0) - column * step_deg).abs();
        if (lat - row_lat).abs() > PLACE_ERROR_DEG || error > PLACE_ERROR_DEG {
            return None;
        }
        let before = 2 * row * (row - 1) + 16 * (row - 1);
        Some(Self {
            index: before + column as u32 % count,
            step_deg,
        })
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    // Every change is a transaction.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
