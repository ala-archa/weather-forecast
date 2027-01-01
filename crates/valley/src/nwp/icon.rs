//! Loads a run of ICON: from the lists of files to the revisions of the catalog.
//!
//! Every field is a file of its own on a grid of triangles. Where its nodes lie is said
//! only by two other files, which are read once for every version of the grid.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use tokio::task::{JoinSet, spawn_blocking};
use url::Url;

use ala::domain::{
    self, Access, FieldKey, FieldRecord, Geometry, HeightCorrection, Interval, Sha256Digest,
    SourceUnit, SurfaceNode, TimeError, Timing, UtcInstant, UtcSecond,
};
use ala::geo::LonLat;
use ala::ingest::Excerpt;
use ala::store::{Catalog, Purpose, SnapshotStore};

use super::Statistic;
use super::grib::{self, CellGrid, DWD, Level, Parameter, read_cells};
use super::load::{
    self, Cost, DECODING, Failure, FieldError, INDEX_MAX_BYTES, LeftOut, LoadError,
    MESSAGE_MAX_BYTES, Now, Plan, Report, Taken, USELESS_MAX, judged, lock,
};
use super::product::{AREA, RUN_PERIOD_H};
use crate::download::{Ask, DownloadError, Route};

pub const SOURCE: &str = "icon13";
pub const HOST: &str = "https://opendata.dwd.de/";
pub const LAST_LEAD_H: u32 = 96;
const DIRECTORY: &str = "weather/nwp/v1/m/icon/p";
/// Version of everything that makes the kept bytes and the nodes from the received ones.
/// A change of the area needs a new one, nodes of the former version are not used then.
const PARSER: &str = "icon-1";
/// Limits of the provider.
pub(super) const IN_FLIGHT: usize = 2;
pub(super) const STARTS_PER_SECOND: u32 = 1;
/// Most variables have every hour up to this one and then every third.
const HOURLY_TO_H: u32 = 78;
const STEP_H: usize = 3;
/// About two cells on every side of the area.
const MARGIN: f64 = 0.25;
/// A sphere with the radius of 6371229 m.
const EARTH_SHAPE: u8 = 6;
const MEAN_SEA: Level = Level::Other(101);

type Field = grib::Field<CellGrid>;
pub type Loader = load::Loader<()>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// Only at the start of the run.
    Static,
    Instant,
    /// From the start of the run.
    Sum,
    /// Over the last hour, for every hour to the end.
    HourlyMax,
}

#[derive(Debug)]
struct Variable {
    /// Directory of the provider.
    name: &'static str,
    level: domain::Level,
    kind: Kind,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    /// Outside of it a value is damaged and not rare weather.
    limits: (f64, f64),
}

const fn variable(
    name: &'static str,
    level: domain::Level,
    kind: Kind,
    parameter: (u8, u8, u8),
    unit: SourceUnit,
    limits: (f64, f64),
) -> Variable {
    Variable {
        name,
        level,
        kind,
        parameter,
        unit,
        limits,
    }
}

const GROUND: domain::Level = domain::Level::Surface;
const AT_2_M: domain::Level = domain::Level::AboveGroundM(2);
const AT_10_M: domain::Level = domain::Level::AboveGroundM(10);

/// Height of the model surface, all other values belong to it.
static SURFACE: Variable = variable(
    "HSURF",
    GROUND,
    Kind::Static,
    (0, 3, 6),
    SourceUnit::Metre,
    (-500.0, 9000.0),
);
static LATITUDE: Variable = variable(
    "CLAT",
    GROUND,
    Kind::Static,
    (0, 191, 1),
    SourceUnit::Degree,
    (-90.0, 90.0),
);
static LONGITUDE: Variable = variable(
    "CLON",
    GROUND,
    Kind::Static,
    (0, 191, 2),
    SourceUnit::Degree,
    (-180.0, 180.0),
);

static VARIABLES: [Variable; 8] = {
    use Kind::{HourlyMax, Instant, Sum};
    use SourceUnit::{Kelvin, KilogramPerSquareMetre, MetrePerSecond, Pascal, Percent};
    let wind = (-150.0, 150.0);
    let gust = (0.0, 150.0);
    // Air near saturation may be a little above it.
    let humidity = (0.0, 110.0);
    let rain = KilogramPerSquareMetre;
    [
        variable("T_2M", AT_2_M, Instant, (0, 0, 0), Kelvin, (170.0, 340.0)),
        variable("RELHUM_2M", AT_2_M, Instant, (0, 1, 1), Percent, humidity),
        variable("PS", GROUND, Instant, (0, 3, 0), Pascal, (3e4, 1.1e5)),
        variable("U_10M", AT_10_M, Instant, (0, 2, 2), MetrePerSecond, wind),
        variable("V_10M", AT_10_M, Instant, (0, 2, 3), MetrePerSecond, wind),
        variable("TOT_PREC", GROUND, Sum, (0, 1, 52), rain, (0.0, 5e3)),
        variable("CLCT", GROUND, Instant, (0, 6, 1), Percent, (0.0, 100.0)),
        variable(
            "VMAX_10M",
            AT_10_M,
            HourlyMax,
            (0, 2, 22),
            MetrePerSecond,
            gust,
        ),
    ]
};

impl Variable {
    /// Leads of the files that are needed.
    fn leads(&self) -> Vec<u32> {
        let sparse = (HOURLY_TO_H..=LAST_LEAD_H).step_by(STEP_H).skip(1);
        match self.kind {
            Kind::Static => vec![0],
            Kind::Instant => (0..=HOURLY_TO_H).chain(sparse).collect(),
            // Nothing has been collected at the start of the run.
            Kind::Sum => (1..=HOURLY_TO_H).chain(sparse).collect(),
            Kind::HourlyMax => (1..=LAST_LEAD_H).collect(),
        }
    }

    /// Time of a field in the catalog.
    fn timing(&self, run: UtcSecond, lead_h: u32) -> Result<Timing, TimeError> {
        let time = |hours: u32| run.checked_add(i64::from(hours) * 3600);
        let end = time(lead_h)?;
        let over = |start, statistic| Ok(Timing::Over(Interval::new(start, end)?, statistic));
        match self.kind {
            Kind::Static | Kind::Instant => Ok(Timing::Instant(end)),
            Kind::Sum => over(run, domain::Statistic::Sum),
            Kind::HourlyMax => over(time(lead_h.saturating_sub(1))?, domain::Statistic::Max),
        }
    }

    /// Compares a message with what its file has to hold.
    fn check(&self, field: &Field, run: UtcSecond, lead_h: u32) -> Result<(), FieldError> {
        let (start, end, statistic) = match self.timing(run, lead_h).map_err(LoadError::from)? {
            Timing::Instant(time) => (time, time, Statistic::Instant),
            Timing::Over(interval, domain::Statistic::Sum) => {
                (interval.start(), interval.end(), Statistic::Sum)
            }
            Timing::Over(interval, _) => (interval.start(), interval.end(), Statistic::Max),
        };
        let level = match self.level {
            domain::Level::AboveGroundM(height) => Level::AboveGround(height.into()),
            _ => Level::Surface,
        };
        // The height is that of the ground above the sea.
        let level_to = (self.name == SURFACE.name).then_some(MEAN_SEA);
        let (discipline, category, number) = self.parameter;
        let parameter = Parameter {
            discipline,
            category,
            number,
        };
        for (is_same, what) in [
            (field.centre == DWD, "centre"),
            (field.run == run, "run"),
            (field.member.is_none(), "member"),
            (field.parameter == parameter, "parameter"),
            (field.unit == self.unit, "unit"),
            ((field.level, field.level_to) == (level, level_to), "level"),
            (field.statistic == statistic, "statistic"),
            (field.start == start, "start"),
            (field.end == end, "end"),
            (field.grid.earth_shape == EARTH_SHAPE, "shape of the Earth"),
        ] {
            if !is_same {
                return Err(unlike(what));
            }
        }
        Ok(())
    }

    /// Why the values must not be used.
    fn rejection(&self, values: &[Option<f32>], packing_error: f64) -> Option<String> {
        let (low, high) = self.limits;
        let limits = low - packing_error..=high + packing_error;
        let mut present = values.iter().flatten().map(|value| f64::from(*value));
        if let Some(wrong) = present.clone().find(|value| !limits.contains(value)) {
            return Some(format!("{wrong} {} is not possible", self.unit));
        }
        present.next().is_none().then(|| "no values".to_owned())
    }
}

fn unlike(what: &str) -> FieldError {
    FieldError::Unlike(format!("the message has another {what}"))
}

/// The run and where its values lie.
struct Run {
    start: UtcSecond,
    /// Version of the grid.
    grid: String,
    geometry: Geometry,
    id: Sha256Digest,
    place: Sha256Digest,
    /// Fields that were kept before.
    known: Vec<FieldKey>,
}

impl Run {
    fn new(start: UtcSecond, grid: String, geometry: Geometry, known: Vec<FieldKey>) -> Self {
        Self {
            start,
            grid,
            id: geometry.id(),
            place: geometry.place(),
            geometry,
            known,
        }
    }

    fn knows(&self, variable: &Variable, lead_h: u32) -> Result<bool, TimeError> {
        let timing = variable.timing(self.start, lead_h)?;
        Ok(self.known.iter().any(|key| {
            key.variable == variable.name
                && key.level == variable.level
                && key.timing == timing
                && key.grid == self.grid
                && key.place == self.place
        }))
    }
}

/// A file that the provider has and we do not.
struct File {
    variable: &'static Variable,
    lead_h: u32,
    bytes: u64,
    first_seen: UtcInstant,
}

/// One of the files that describe the grid.
struct Constant {
    variable: &'static Variable,
    url: Url,
    received_at: UtcInstant,
    field: Field,
}

#[derive(Default)]
struct Progress {
    files: VecDeque<File>,
    /// Files or lists in a row that have given nothing.
    useless: u32,
    report: Report,
}

#[cfg(test)]
pub fn names() -> impl Iterator<Item = &'static str> {
    VARIABLES.iter().map(|one| one.name)
}

pub fn loader(
    route: Route,
    store: SnapshotStore,
    catalog: Catalog,
    now: Now,
) -> Result<Loader, domain::RecordNameError> {
    let what = (SOURCE.parse()?, LAST_LEAD_H);
    Ok(Loader::of((), route, what, store, catalog, now))
}

/// Loads what is not here yet. A repeated call continues after any failure.
pub async fn load(loader: &Arc<Loader>, start: UtcSecond) -> Result<Report, LoadError> {
    load_without(loader, start, &[]).await
}

/// Like `load`, but some fields are left out for all leads.
pub async fn load_without(
    loader: &Arc<Loader>,
    start: UtcSecond,
    left_out: LeftOut,
) -> Result<Report, LoadError> {
    check_start(start)?;
    let run = Arc::new(prepare(loader, start).await?);
    let progress = Arc::new(Mutex::new(files(loader, &run, left_out).await?));
    let mut workers = JoinSet::new();
    for _ in 0..IN_FLIGHT {
        let (loader, run) = (Arc::clone(loader), Arc::clone(&run));
        let progress = Arc::clone(&progress);
        workers.spawn(async move { work(&loader, &run, &progress).await });
    }
    while let Some(worker) = workers.join_next().await {
        if let Err(error) = worker {
            lock(&progress).report.stopped = Some(error.into());
        }
    }
    let mut report = std::mem::take(&mut lock(&progress).report);
    report.failures.sort_by_key(|failure| failure.lead_h);
    Ok(report)
}

fn check_start(start: UtcSecond) -> Result<(), LoadError> {
    if start.unix() % (i64::from(RUN_PERIOD_H) * 3600) != 0 {
        return Err(LoadError::Run(RUN_PERIOD_H));
    }
    Ok(())
}

/// Finds out what is left to load and how much it is, from the lists of files alone.
/// Nothing when no file is published.
pub async fn plan(loader: &Loader, start: UtcSecond) -> Result<Option<Plan>, FieldError> {
    check_start(start)?;
    let known = known(loader, start)?;
    let mut plan = Plan::default();
    let mut is_wanted = false;
    for variable in &VARIABLES {
        let mut wanted = Vec::new();
        for lead_h in variable.leads() {
            let timing = variable.timing(start, lead_h).map_err(LoadError::from)?;
            let is_it =
                |one: &FieldRecord| one.key.variable == variable.name && one.key.timing == timing;
            if lead_h <= loader.last_lead_h && !known.iter().any(is_it) {
                wanted.push(lead_h);
            }
        }
        if wanted.is_empty() {
            continue;
        }
        is_wanted = true;
        let (published, _) = list(loader, start, variable).await?;
        let sizes = wanted.iter().filter_map(|lead_h| published.get(lead_h));
        let (requests, bytes) = sizes.fold((0, 0), |sum, bytes| (sum.0 + 1, sum.1 + bytes));
        if requests > 0 {
            plan.fields.insert(variable.name, Cost { requests, bytes });
        }
    }
    Ok((!is_wanted || !plan.fields.is_empty()).then_some(plan))
}

/// Good fields that this version of the code has made.
fn known(loader: &Loader, start: UtcSecond) -> Result<Vec<FieldRecord>, LoadError> {
    let known = lock(&loader.keeper).catalog.loaded(&loader.source, start)?;
    Ok(known
        .into_iter()
        .map(|one| one.record)
        .filter(|record| record.parser == PARSER && record.rejection.is_none())
        .collect())
}

/// Finds out what is here already, which grid the run has and where its surface is.
async fn prepare(loader: &Arc<Loader>, start: UtcSecond) -> Result<Run, LoadError> {
    let known = known(loader, start)?;
    let surface = known
        .iter()
        .find(|record| record.key.variable == SURFACE.name);
    let Some(surface) = surface else {
        return describe_grid(loader, start)
            .await
            .map_err(|error| match error {
                FieldError::Stop(error) => error,
                FieldError::Broken(url, failed) => LoadError::Download {
                    url,
                    source: Box::new(failed),
                },
                other => LoadError::NoSurface(other.to_string()),
            });
    };
    let geometry = lock(&loader.keeper).catalog.geometry(surface.geometry)?;
    let grid = surface.key.grid.clone();
    let known = known.into_iter().map(|record| record.key).collect();
    Ok(Run::new(start, grid, geometry, known))
}

/// Joins the heights of this run with the nodes of its grid.
async fn describe_grid(loader: &Arc<Loader>, start: UtcSecond) -> Result<Run, FieldError> {
    let surface = constant(loader, start, &SURFACE).await?;
    let grid = surface.field.grid.name();
    let same = lock(&loader.keeper)
        .catalog
        .last_geometry(&loader.source, &grid, PARSER)
        .map_err(LoadError::from)?;
    let mut constants = Vec::new();
    let nodes: Vec<(u32, LonLat)> = match same {
        // Only the places. The heights may have changed on the same grid.
        Some(geometry) => geometry
            .nodes()
            .iter()
            .map(|node| {
                let (lat, lon) = (node.lat, node.lon);
                (node.index, LonLat { lon, lat })
            })
            .collect(),
        None => {
            let lat = constant(loader, start, &LATITUDE).await?;
            let lon = constant(loader, start, &LONGITUDE).await?;
            if [&lat, &lon].map(|one| one.field.grid.name()) != [&grid, &grid].map(String::as_str) {
                return Err(unlike("grid"));
            }
            let nodes = around(&lat.field, &lon.field)?;
            constants.extend([lat, lon]);
            nodes
        }
    };
    constants.push(surface);

    let indexes: Vec<u32> = nodes.iter().map(|(index, _)| *index).collect();
    let mut cuts = Vec::new();
    for one in &constants {
        let (excerpt, rejection) = excerpt(&one.field, one.variable, &indexes)?;
        if let Some(reason) = rejection {
            return Err(LoadError::NoSurface(reason).into());
        }
        cuts.push(excerpt);
    }
    let heights = cuts.last().map(Excerpt::values).unwrap_or_default();
    let nodes = nodes
        .iter()
        .zip(heights)
        .map(|((index, place), height)| {
            let height =
                height.ok_or_else(|| LoadError::NoSurface("a node has no height".to_owned()))?;
            Ok(SurfaceNode {
                index: *index,
                lat: place.lat,
                lon: place.lon,
                surface_m: Some(height.into()),
            })
        })
        .collect::<Result<Vec<_>, LoadError>>()?;
    let geometry = Geometry::new(nodes, HeightCorrection::None).map_err(LoadError::from)?;
    lock(&loader.keeper)
        .catalog
        .put_geometry(&geometry)
        .map_err(LoadError::from)?;

    let mut run = Run::new(start, grid, geometry, Vec::new());
    let mut taken = Vec::new();
    for (one, excerpt) in constants.iter().zip(&cuts) {
        let times = (one.received_at, one.received_at);
        let what = (one.variable, 0);
        taken.push(describe(
            loader, &run, what, &one.url, times, excerpt, None,
        )?);
    }
    run.known = taken.iter().map(|one| one.record.key.clone()).collect();
    loader.keep(taken).await?;
    Ok(run)
}

/// Reads one of the files that are the same for the whole run.
async fn constant(
    loader: &Arc<Loader>,
    start: UtcSecond,
    variable: &'static Variable,
) -> Result<Constant, FieldError> {
    let url = url(loader, start, variable, Some(0));
    let ask = whole(&url, MESSAGE_MAX_BYTES, Purpose::Data);
    let answer = match loader.get(&ask).await {
        Ok(answer) => answer,
        Err(failed) if matches!(failed.error, DownloadError::Missing) => {
            return Err(LoadError::Unpublished.into());
        }
        Err(failed) => return Err(judged(&url, failed)),
    };
    let received_at = loader.now()?;
    // Nobody closes the semaphore.
    let _place = DECODING.acquire().await;
    let field = spawn_blocking(move || read(&answer.body, variable, start, 0))
        .await
        .map_err(LoadError::from)??;
    Ok(Constant {
        variable,
        url,
        received_at,
        field,
    })
}

/// Nodes of the area and of its neighbourhood in the order of their indexes.
fn around(lat: &Field, lon: &Field) -> Result<Vec<(u32, LonLat)>, FieldError> {
    let damaged = |reason: &str| FieldError::Damaged(reason.to_owned());
    let (mut lat_ends, mut lon_ends) = ((f64::MAX, f64::MIN), (f64::MAX, f64::MIN));
    let widen = |ends: &mut (f64, f64), value: f64| {
        *ends = (ends.0.min(value), ends.1.max(value));
    };
    let [south, north, west, east] =
        [AREA.lat.0, AREA.lat.1, AREA.lon.0, AREA.lon.1].map(f64::from);
    let mut nodes = Vec::new();
    for (index, position) in (0..lat.grid.cells).zip(0..) {
        let (Some(lat), Some(lon)) = (lat.value(position), lon.value(position)) else {
            return Err(damaged("a node has no place"));
        };
        let place = LonLat {
            lon: lon.into(),
            lat: lat.into(),
        };
        widen(&mut lat_ends, place.lat);
        widen(&mut lon_ends, place.lon);
        if (south - MARGIN..=north + MARGIN).contains(&place.lat)
            && (west - MARGIN..=east + MARGIN).contains(&place.lon)
        {
            nodes.push((index, place));
        }
    }
    // Radians would end much earlier, and longitudes from 0 to 360 degrees later.
    let covers = |(low, high): (f64, f64), limit: f64| {
        (-limit..=-0.9 * limit).contains(&low) && (0.9 * limit..=limit).contains(&high)
    };
    if !covers(lat_ends, 90.0) || !covers(lon_ends, 180.0) {
        return Err(damaged(
            "the coordinates are not degrees of the whole Earth",
        ));
    }
    let has = |is_there: &dyn Fn(&LonLat) -> bool| nodes.iter().any(|(_, place)| is_there(place));
    if has(&|one| one.lat < south)
        && has(&|one| one.lat > north)
        && has(&|one| one.lon < west)
        && has(&|one| one.lon > east)
    {
        Ok(nodes)
    } else {
        Err(damaged("the grid does not cover the area"))
    }
}

/// Finds the files that the provider has. Those of the nearest hours come first.
async fn files(loader: &Loader, run: &Run, left_out: LeftOut) -> Result<Progress, LoadError> {
    let mut progress = Progress::default();
    let report = &mut progress.report;
    let mut files = Vec::new();
    let wanted_ones = VARIABLES.iter().filter(|one| !left_out.contains(&one.name));
    for variable in wanted_ones {
        let mut wanted = Vec::new();
        for lead_h in variable.leads() {
            if lead_h > loader.last_lead_h {
                break;
            }
            if run.knows(variable, lead_h)? {
                report.known += 1;
            } else {
                wanted.push(lead_h);
            }
        }
        let Some(first) = wanted.first() else {
            continue;
        };
        let (published, first_seen) = match list(loader, run.start, variable).await {
            Ok(list) => {
                progress.useless = 0;
                list
            }
            Err(FieldError::Stop(error)) => {
                report.stopped = Some(error);
                break;
            }
            Err(error) => {
                report.is_broken |= matches!(error, FieldError::Broken(..));
                report.failures.push(Failure {
                    lead_h: *first,
                    field: variable.name.to_owned(),
                    reason: format!("list of files: {error}"),
                });
                progress.useless += 1;
                if progress.useless >= USELESS_MAX {
                    report.stopped = Some(LoadError::Useless);
                    break;
                }
                continue;
            }
        };
        let last = published.keys().next_back();
        for lead_h in wanted {
            let reason = match published.get(&lead_h) {
                Some(bytes @ 1..=MESSAGE_MAX_BYTES) => {
                    files.push(File {
                        variable,
                        lead_h,
                        bytes: *bytes,
                        first_seen,
                    });
                    continue;
                }
                Some(bytes) => format!("a file of {bytes} bytes"),
                None if last.is_some_and(|last| *last > lead_h) => {
                    "later files are there, but not this one".to_owned()
                }
                None => {
                    report.set_unpublished(None, lead_h);
                    break;
                }
            };
            report.failures.push(Failure {
                lead_h,
                field: variable.name.to_owned(),
                reason,
            });
        }
    }
    files.sort_by_key(|file| file.lead_h);
    progress.useless = 0;
    progress.files = files.into();
    Ok(progress)
}

/// Leads and sizes of the published files of a variable. Nothing when there is no list,
/// the provider makes it together with the first file.
async fn list(
    loader: &Loader,
    start: UtcSecond,
    variable: &Variable,
) -> Result<(BTreeMap<u32, u64>, UtcInstant), FieldError> {
    let url = url(loader, start, variable, None);
    let ask = whole(&url, INDEX_MAX_BYTES, Purpose::Service);
    let published = match loader.get(&ask).await {
        Ok(answer) => {
            read_list(&answer.body, url.path()).map_err(|reason| FieldError::Damaged(reason.into()))
        }
        Err(failed) if matches!(failed.error, DownloadError::Missing) => Ok(BTreeMap::new()),
        Err(failed) => Err(judged(&url, failed)),
    }?;
    Ok((published, loader.now()?))
}

/// Reads the page of a directory. Files of other names are not for us.
fn read_list(page: &[u8], path: &str) -> Result<BTreeMap<u32, u64>, &'static str> {
    let page = str::from_utf8(page).map_err(|_| "it is not UTF-8")?;
    if !page.contains(&format!(
        "<title>Index of /{}<",
        path.trim_start_matches('/')
    )) {
        return Err("it is not of this directory");
    }
    if !page.trim_end().ends_with("</html>") {
        return Err("it is cut off");
    }
    let number = |text: &str| {
        let is_plain = text.bytes().all(|byte| byte.is_ascii_digit());
        is_plain.then(|| text.parse::<u64>().ok())?
    };
    let mut files = BTreeMap::new();
    for line in page.lines() {
        let lead_h = line
            .split_once("<a href=\"PT")
            .and_then(|(_, rest)| rest.split_once("H00M.grib2\">"))
            .filter(|(lead, _)| lead.len() == 3)
            .and_then(|(lead, _)| u32::try_from(number(lead)?).ok());
        let Some(lead_h) = lead_h else {
            continue;
        };
        let bytes = line.split_whitespace().next_back().and_then(number);
        files.insert(lead_h, bytes.ok_or("a file has no size")?);
    }
    Ok(files)
}

async fn work(loader: &Arc<Loader>, run: &Arc<Run>, progress: &Mutex<Progress>) {
    loop {
        let file = {
            let mut progress = lock(progress);
            if progress.report.stopped.is_some() {
                return;
            }
            progress.files.pop_front()
        };
        let Some(file) = file else {
            return;
        };
        let result = field(loader, run, &file).await;
        let mut progress = lock(progress);
        match result {
            Ok((new, rejected)) => {
                progress.useless = 0;
                progress.report.new += new;
                progress.report.rejected += rejected;
            }
            // The first reason explains the others.
            Err(FieldError::Stop(error)) => {
                progress.report.stopped.get_or_insert(error);
            }
            Err(error) => {
                progress.report.is_broken |= matches!(error, FieldError::Broken(..));
                progress.report.failures.push(Failure {
                    lead_h: file.lead_h,
                    field: file.variable.name.to_owned(),
                    reason: error.to_string(),
                });
                progress.useless += 1;
                if progress.useless >= USELESS_MAX {
                    progress.report.stopped.get_or_insert(LoadError::Useless);
                }
            }
        }
    }
}

/// Loads and keeps one field, returns how many new and rejected ones it has given.
async fn field(
    loader: &Arc<Loader>,
    run: &Arc<Run>,
    file: &File,
) -> Result<(usize, usize), FieldError> {
    let (variable, lead_h) = (file.variable, file.lead_h);
    let url = url(loader, run.start, variable, Some(lead_h));
    let ask = whole(&url, file.bytes, Purpose::Data);
    let answer = loader.get(&ask).await;
    let answer = answer.map_err(|failed| judged(&url, failed))?;
    let received_at = loader.now()?;
    let (excerpt, rejection) = {
        // Nobody closes the semaphore.
        let _place = DECODING.acquire().await;
        let run = Arc::clone(run);
        spawn_blocking(move || cut(&answer.body, variable, &run, lead_h))
            .await
            .map_err(LoadError::from)??
    };
    let times = (file.first_seen, received_at);
    let what = (variable, lead_h);
    let taken = describe(loader, run, what, &url, times, &excerpt, rejection)?;
    Ok(loader.keep(vec![taken]).await?)
}

/// Reads a message and leaves only the nodes of the run.
fn cut(
    body: &[u8],
    variable: &Variable,
    run: &Run,
    lead_h: u32,
) -> Result<(Excerpt, Option<String>), FieldError> {
    let field = read(body, variable, run.start, lead_h)?;
    // The nodes of the former grid say nothing about the new one.
    if field.grid.name() != run.grid {
        return Err(unlike("grid"));
    }
    let nodes = run.geometry.nodes().iter();
    let indexes: Vec<u32> = nodes.map(|node| node.index).collect();
    excerpt(&field, variable, &indexes)
}

fn read(
    body: &[u8],
    variable: &Variable,
    run: UtcSecond,
    lead_h: u32,
) -> Result<Field, FieldError> {
    let mut fields = read_cells(body)?;
    let (Some(field), true) = (fields.pop(), fields.is_empty()) else {
        return Err(FieldError::Unlike("not a single field".to_owned()));
    };
    variable.check(&field, run, lead_h)?;
    Ok(field)
}

fn excerpt(
    field: &Field,
    variable: &Variable,
    indexes: &[u32],
) -> Result<(Excerpt, Option<String>), FieldError> {
    let value = |index: &u32| field.value(usize::try_from(*index).ok()?);
    let values: Vec<Option<f32>> = indexes.iter().map(value).collect();
    let rejection = variable.rejection(&values, field.packing_error);
    Ok((Excerpt::new(field.packing_error, values)?, rejection))
}

fn describe(
    loader: &Loader,
    run: &Run,
    (variable, lead_h): (&Variable, u32),
    url: &Url,
    (first_seen, received_at): (UtcInstant, UtcInstant),
    excerpt: &Excerpt,
    rejection: Option<String>,
) -> Result<Taken, FieldError> {
    let contents = excerpt.encode()?;
    let timing = variable
        .timing(run.start, lead_h)
        .map_err(LoadError::from)?;
    let record = FieldRecord {
        key: FieldKey {
            source: loader.source.clone(),
            access: Access::NativeGrib,
            grid: run.grid.clone(),
            place: run.place,
            run: run.start,
            member: None,
            variable: variable.name.to_owned(),
            level: variable.level,
            timing,
        },
        geometry: run.id,
        unit: variable.unit,
        model_version: None,
        parser: PARSER.to_owned(),
        uri: url.to_string(),
        published_at: None,
        first_seen,
        received_at,
        decoded_at: loader.now()?,
        sha256: Sha256Digest::of(&contents),
        bytes: contents.len() as u64,
        rejection,
    };
    Ok(Taken { record, contents })
}

fn whole(url: &Url, limit: u64, purpose: Purpose) -> Ask {
    Ask {
        url: url.clone(),
        part: None,
        version: None,
        limit,
        purpose,
    }
}

/// Address of a file, or of the list of all files without a lead.
fn url(loader: &Loader, run: UtcSecond, variable: &Variable, lead_h: Option<u32>) -> Url {
    let run = run.to_string();
    let run = run.trim_end_matches(":00Z");
    let file = lead_h.map_or(String::new(), |lead_h| format!("PT{lead_h:03}H00M.grib2"));
    let mut url = loader.route.base.clone();
    url.set_path(&format!("{DIRECTORY}/{}/r/{run}/s/{file}", variable.name));
    url
}
