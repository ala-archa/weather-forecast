//! Loads a run of GFS: from the indexes to the revisions of the catalog. The parts that
//! do not depend on the format of the provider serve the other sources too.

#[cfg(test)]
mod tests;

use std::fmt::Display;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use thiserror::Error;
use tokio::sync::Semaphore;
use tokio::task::{JoinError, JoinSet, spawn_blocking};
use url::Url;

use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, GeometryError, HeightCorrection, Origin, Sha256Digest,
    SourceId, SurfaceNode, TimeError, Timing, UtcInstant, UtcSecond,
};
use ala::geo::LonLat;
use ala::ingest::{DecodeError, Excerpt};
use ala::store::{
    Admission, Catalog, CatalogError, Channel, Purpose, SnapshotStore, StoreError, TrafficError,
};

use super::gfs::{self, Unlike, Variable};
use super::grib::{GribError, read_message};
use super::index::{ByteRange, Index, IndexError, NoaaKey, Period};
use crate::download::{Answer, Ask, DownloadError, Downloader, Failed, Part, Provider};

/// Version of everything that makes the kept bytes from the received ones.
const PARSER: &str = "gfs-1";
pub(super) const INDEX_MAX_BYTES: u64 = 1_000_000;
pub(super) const MESSAGE_MAX_BYTES: u64 = 32_000_000;
/// Limits of the provider.
const IN_FLIGHT: usize = 4;
const STARTS_PER_SECOND: u32 = 4;
/// Every one holds a field of the whole Earth.
pub(super) const DECODERS: usize = 3;
/// After so many files in a row without a single field the others are left alone.
pub(super) const USELESS_MAX: u32 = 4;

pub type Now = Arc<dyn Fn() -> Option<UtcInstant> + Send + Sync>;

/// Ends the whole load, another field would fail in the same way.
#[derive(Debug, Error)]
pub enum LoadError {
    #[error("the run has to start at 00, 06, 12 or 18 UTC")]
    Run,
    #[error("the time is not known")]
    Clock,
    #[error("{url}: {source}")]
    Download { url: String, source: Box<Failed> },
    #[error("files give nothing any more")]
    Useless,
    #[error("no model surface: {0}")]
    NoSurface(String),
    #[error("model surface: {0}")]
    Surface(#[from] GeometryError),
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

/// Why there is no field.
#[derive(Debug, Error)]
pub(super) enum FieldError {
    #[error(transparent)]
    Stop(#[from] LoadError),
    /// The file is not the one that was there a moment ago.
    #[error("the file changes: {0}")]
    Changed(String),
    #[error("the index does not fit the file: {0}")]
    Unlike(String),
    #[error("{0}")]
    Damaged(String),
    /// All attempts have ended without an answer.
    #[error(transparent)]
    Broken(Failed),
}

impl From<Unlike> for FieldError {
    fn from(error: Unlike) -> Self {
        Self::Unlike(error.to_string())
    }
}

impl From<GribError> for FieldError {
    fn from(error: GribError) -> Self {
        Self::Damaged(error.to_string())
    }
}

impl From<DecodeError> for FieldError {
    fn from(error: DecodeError) -> Self {
        Self::Damaged(error.to_string())
    }
}

/// What a load has given.
#[derive(Debug, Default)]
pub struct Report {
    /// Fields that were here before.
    pub known: usize,
    pub new: usize,
    /// Received fields that must not be used. They are asked for again every time.
    pub rejected: usize,
    /// Fields that could not be loaded.
    pub failures: Vec<Failure>,
    /// The provider does not have files from this lead on yet.
    pub unpublished_from: Option<u32>,
    pub stopped: Option<LoadError>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty()
            && self.rejected == 0
            && self.unpublished_from.is_none()
            && self.stopped.is_none()
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Failure {
    pub lead_h: u32,
    pub field: String,
    pub reason: String,
}

pub(super) struct Keeper {
    store: SnapshotStore,
    pub(super) catalog: Catalog,
}

/// Received and checked, but not kept yet.
pub(super) struct Taken {
    pub(super) record: FieldRecord,
    pub(super) contents: Vec<u8>,
}

/// With the digest of its bytes and the time when it came.
type ReadIndex = (Index<NoaaKey>, Sha256Digest, UtcInstant);

/// Contents of a message that belong to our area.
struct Cut {
    nodes: Vec<(u32, LonLat)>,
    excerpt: Excerpt,
    rejection: Option<String>,
}

/// The run and where its values lie.
struct Run {
    start: UtcSecond,
    geometry: Geometry,
    id: Sha256Digest,
    place: Sha256Digest,
    /// Fields that were kept before.
    known: Vec<FieldKey>,
}

/// One field that is looked for in one file.
struct Wish {
    variable: &'static Variable,
    /// From the best to the last resort.
    periods: Vec<Period>,
}

struct Progress {
    next_h: u32,
    /// Exclusive, moves back when a file is not there yet.
    end_h: u32,
    /// Files in a row that have only failures.
    useless: u32,
    report: Report,
}

pub struct Loader {
    pub(super) downloader: Downloader,
    pub(super) provider: Provider,
    pub(super) host: Url,
    pub(super) last_lead_h: u32,
    pub(super) source: SourceId,
    pub(super) keeper: Mutex<Keeper>,
    pub(super) decoders: Semaphore,
    now: Now,
    last: Mutex<Option<UtcInstant>>,
}

impl Loader {
    pub fn new(
        downloader: Downloader,
        host: Url,
        last_lead_h: u32,
        source: SourceId,
        store: SnapshotStore,
        catalog: Catalog,
        now: Now,
    ) -> Self {
        Self {
            downloader,
            provider: Provider::new("aws_noaa", Channel::Nwp, IN_FLIGHT, STARTS_PER_SECOND),
            host,
            last_lead_h,
            source,
            keeper: Mutex::new(Keeper { store, catalog }),
            decoders: Semaphore::new(DECODERS),
            now,
            last: Mutex::new(None),
        }
    }

    /// Loads what is not here yet. A repeated call continues after any failure.
    pub async fn load(self: &Arc<Self>, start: UtcSecond) -> Result<Report, LoadError> {
        if start.unix() % (i64::from(gfs::RUN_PERIOD_H) * 3600) != 0 {
            return Err(LoadError::Run);
        }
        let run = Arc::new(self.prepare(start).await?);
        let progress = Arc::new(Mutex::new(Progress {
            next_h: 0,
            end_h: self.last_lead_h + 1,
            useless: 0,
            report: Report::default(),
        }));
        let mut workers = JoinSet::new();
        for _ in 0..IN_FLIGHT {
            let (loader, run) = (Arc::clone(self), Arc::clone(&run));
            let progress = Arc::clone(&progress);
            workers.spawn(async move { loader.work(&run, &progress).await });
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

    /// Bytes that all models have cost in the last 24 hours.
    pub fn spent(&self) -> Result<u64, LoadError> {
        Ok(self.downloader.traffic().usage(self.now()?)?.nwp.spent)
    }

    async fn work(self: &Arc<Self>, run: &Arc<Run>, progress: &Mutex<Progress>) {
        loop {
            let lead_h = {
                let mut progress = lock(progress);
                if progress.next_h >= progress.end_h || progress.report.stopped.is_some() {
                    return;
                }
                progress.next_h += 1;
                progress.next_h - 1
            };
            let wishes = self.wishes(run, lead_h);
            let (known, wishes) = match wishes {
                Ok(wishes) => wishes,
                Err(error) => {
                    lock(progress).report.stopped = Some(error);
                    return;
                }
            };
            lock(progress).report.known += known;
            if wishes.is_empty() {
                continue;
            }
            let mut file = Report::default();
            let result = self.file(run, lead_h, &wishes, &mut file).await;
            let mut progress = lock(progress);
            let end_h = progress.end_h;
            if file.new > 0 {
                progress.useless = 0;
            } else if !file.failures.is_empty() {
                progress.useless += 1;
            }
            let useless = progress.useless;
            let report = &mut progress.report;
            report.new += file.new;
            report.rejected += file.rejected;
            report.failures.append(&mut file.failures);
            match result {
                // The first reason explains the others.
                Err(error) => {
                    report.stopped.get_or_insert(error);
                }
                Ok(()) if useless >= USELESS_MAX => {
                    report.stopped.get_or_insert(LoadError::Useless);
                }
                Ok(()) => {}
            }
            if file.unpublished_from.is_some() {
                let first = end_h.min(lead_h);
                report.unpublished_from = Some(first);
                progress.end_h = first;
            }
        }
    }

    /// Finds out what is here already and where the model surface is.
    async fn prepare(self: &Arc<Self>, start: UtcSecond) -> Result<Run, LoadError> {
        let known = lock(&self.keeper).catalog.loaded(&self.source, start)?;
        let known: Vec<FieldRecord> = known
            .into_iter()
            .map(|one| one.record)
            // A new version of the code has to read the messages again, and instead of
            // damaged values the provider may have others.
            .filter(|record| record.parser == PARSER && record.rejection.is_none())
            .collect();
        let surface = known.iter().find(|record| {
            // The levels of pressure have heights of the same name.
            let (name, level) = (gfs::SURFACE.name, gfs::SURFACE.level());
            record.key.variable == name && record.key.level == level
        });
        let geometry = match surface {
            Some(record) => lock(&self.keeper).catalog.geometry(record.geometry)?,
            None => self.surface(start).await?,
        };
        Ok(Run {
            start,
            id: geometry.id(),
            place: geometry.place(),
            geometry,
            known: known.into_iter().map(|record| record.key).collect(),
        })
    }

    async fn surface(self: &Arc<Self>, start: UtcSecond) -> Result<Geometry, LoadError> {
        let periods = gfs::SURFACE.wanted(0).concat();
        let wish = Wish {
            variable: &gfs::SURFACE,
            periods,
        };
        let no_surface = |error: FieldError| match error {
            FieldError::Stop(error) => error,
            other => LoadError::NoSurface(other.to_string()),
        };
        let url = self.url(start, 0);
        let (index, _, first_seen) = self
            .index(&url)
            .await
            .map_err(no_surface)?
            .ok_or_else(|| LoadError::NoSurface("the run is not published yet".to_owned()))?;
        let (range, period) =
            find(&index, &wish, start).map_err(|error| LoadError::NoSurface(error.to_string()))?;
        let (answer, received_at) = self.message(&url, range, None).await.map_err(no_surface)?;
        let cut = self
            .cut(&answer, wish.variable, start, period)
            .await
            .map_err(no_surface)?;
        if let Some(reason) = cut.rejection {
            return Err(LoadError::NoSurface(reason));
        }
        let nodes = cut.nodes.iter().zip(cut.excerpt.values());
        let nodes = nodes
            .map(|((index, place), height)| {
                let height = height
                    .ok_or_else(|| LoadError::NoSurface("a node has no height".to_owned()))?;
                Ok(SurfaceNode {
                    index: *index,
                    lat: place.lat,
                    lon: place.lon,
                    surface_m: Some(height.into()),
                })
            })
            .collect::<Result<Vec<_>, LoadError>>()?;
        let geometry = Geometry::new(nodes, HeightCorrection::None)?;
        lock(&self.keeper).catalog.put_geometry(&geometry)?;
        let run = Run {
            start,
            id: geometry.id(),
            place: geometry.place(),
            geometry,
            known: Vec::new(),
        };
        let taken = self
            .describe(
                &run,
                (wish.variable, period),
                (&url, range),
                (first_seen, received_at),
                &cut.excerpt,
                None,
            )
            .map_err(no_surface)?;
        self.keep(vec![taken]).await?;
        Ok(run.geometry)
    }

    /// Splits the fields of a file into those that are here and those that are not.
    fn wishes(&self, run: &Run, lead_h: u32) -> Result<(usize, Vec<Wish>), LoadError> {
        let mut known = 0;
        let mut wishes = Vec::new();
        for variable in gfs::VARIABLES.iter() {
            for periods in variable.wanted(lead_h) {
                let times = periods
                    .iter()
                    .map(|period| gfs::timing(run.start, *period))
                    .collect::<Result<Vec<Timing>, _>>()?;
                let is_known = run.known.iter().any(|key| {
                    key.variable == variable.name
                        && key.level == variable.level()
                        && key.place == run.place
                        && times.contains(&key.timing)
                });
                if is_known {
                    known += 1;
                } else {
                    wishes.push(Wish { variable, periods });
                }
            }
        }
        Ok((known, wishes))
    }

    /// Loads and keeps the fields of one file and adds to the report what has come of it.
    async fn file(
        self: &Arc<Self>,
        run: &Arc<Run>,
        lead_h: u32,
        wishes: &[Wish],
        report: &mut Report,
    ) -> Result<(), LoadError> {
        let failure = |field: &dyn Display, reason: &dyn Display| Failure {
            lead_h,
            field: field.to_string(),
            reason: reason.to_string(),
        };
        let url = self.url(run.start, lead_h);
        // A file may be replaced while it is read, then everything starts again.
        for is_last in [false, true] {
            report.failures.clear();
            let (index, digest, first_seen) = match self.index(&url).await {
                Ok(Some(index)) => index,
                Ok(None) => {
                    report.unpublished_from = Some(lead_h);
                    return Ok(());
                }
                Err(FieldError::Stop(error)) => return Err(error),
                Err(error) => {
                    report.failures.push(failure(&"index", &error));
                    return Ok(());
                }
            };
            let mut version = None;
            let mut taken = Vec::new();
            let mut stopped = None;
            let mut is_changed = false;
            let mut broken = 0;
            for wish in wishes {
                let name = wish.variable;
                let (range, period) = match find(&index, wish, run.start) {
                    Ok(found) => found,
                    Err(error) => {
                        report.failures.push(failure(name, &error));
                        continue;
                    }
                };
                let field = self
                    .field(run, wish, (&url, range, period), &mut version, first_seen)
                    .await;
                let error = match field {
                    Ok(field) => {
                        taken.push(field);
                        continue;
                    }
                    Err(error) => error,
                };
                report.failures.push(failure(name, &error));
                match error {
                    FieldError::Stop(error) => {
                        report.failures.pop();
                        stopped = Some(error);
                        break;
                    }
                    FieldError::Changed(_) => is_changed = true,
                    // Another index explains it, with the same one only this field is bad.
                    FieldError::Unlike(_) => match self.index(&url).await {
                        Ok(Some((_, now, _))) => is_changed = now != digest,
                        Err(FieldError::Stop(error)) => {
                            stopped = Some(error);
                            break;
                        }
                        Ok(None) | Err(_) => is_changed = true,
                    },
                    FieldError::Broken(_) => broken += 1,
                    FieldError::Damaged(_) => {}
                }
                // Not only this field is out of reach.
                if is_changed || broken > 1 {
                    break;
                }
            }
            if !is_changed {
                // Good fields are kept whatever has happened to the others.
                let (new, rejected) = self.keep(taken).await?;
                report.new += new;
                report.rejected += rejected;
                return stopped.map_or(Ok(()), Err);
            }
            if is_last {
                break;
            }
        }
        Ok(())
    }

    async fn field(
        self: &Arc<Self>,
        run: &Run,
        wish: &Wish,
        (url, range, period): (&Url, ByteRange, Period),
        version: &mut Option<String>,
        first_seen: UtcInstant,
    ) -> Result<Taken, FieldError> {
        let (answer, received_at) = self.message(url, range, version.clone()).await?;
        if version.is_none() {
            version.clone_from(&answer.version);
        }
        let cut = self.cut(&answer, wish.variable, run.start, period).await?;
        let is_same_place = |((index, place), node): (&(u32, LonLat), &SurfaceNode)| {
            (*index, place.lat, place.lon) == (node.index, node.lat, node.lon)
        };
        let nodes = run.geometry.nodes();
        if cut.nodes.len() != nodes.len() || !cut.nodes.iter().zip(nodes).all(is_same_place) {
            return Err(FieldError::Unlike("other nodes".to_owned()));
        }
        self.describe(
            run,
            (wish.variable, period),
            (url, range),
            (first_seen, received_at),
            &cut.excerpt,
            cut.rejection,
        )
    }

    fn describe(
        &self,
        run: &Run,
        (variable, period): (&Variable, Period),
        (url, range): (&Url, ByteRange),
        (first_seen, received_at): (UtcInstant, UtcInstant),
        excerpt: &Excerpt,
        rejection: Option<String>,
    ) -> Result<Taken, FieldError> {
        let contents = excerpt.encode()?;
        let last = range.offset + (range.length - 1);
        let timing = gfs::timing(run.start, period).map_err(LoadError::from)?;
        let record = FieldRecord {
            key: FieldKey {
                source: self.source.clone(),
                access: Access::NativeGrib,
                grid: gfs::GRID.to_owned(),
                place: run.place,
                run: run.start,
                member: None,
                variable: variable.name.to_owned(),
                level: variable.level(),
                timing,
            },
            geometry: run.id,
            unit: variable.unit(),
            model_version: None,
            parser: PARSER.to_owned(),
            uri: format!("{url}#bytes={}-{last}", range.offset),
            published_at: None,
            first_seen,
            received_at,
            decoded_at: self.now()?,
            sha256: Sha256Digest::of(&contents),
            bytes: contents.len() as u64,
            rejection,
        };
        Ok(Taken { record, contents })
    }

    /// Nothing when there is no index, the file comes together with it.
    async fn index(&self, url: &Url) -> Result<Option<ReadIndex>, FieldError> {
        let mut url = url.clone();
        let path = format!("{}.idx", url.path());
        url.set_path(&path);
        let ask = Ask {
            url: url.clone(),
            part: None,
            version: None,
            limit: INDEX_MAX_BYTES,
            purpose: Purpose::Service,
        };
        match self.downloader.get(&self.provider, &ask).await {
            Ok(answer) => {
                let seen = self.now()?;
                let index = Index::noaa(&answer.body, None)
                    .map_err(|error| FieldError::Damaged(error.to_string()))?;
                Ok(Some((index, Sha256Digest::of(&answer.body), seen)))
            }
            Err(failed) if matches!(failed.error, DownloadError::Missing) => Ok(None),
            Err(failed) => Err(judged(&url, failed)),
        }
    }

    async fn message(
        &self,
        url: &Url,
        range: ByteRange,
        version: Option<String>,
    ) -> Result<(Answer, UtcInstant), FieldError> {
        let ask = Ask {
            url: url.clone(),
            part: Some(Part {
                first: range.offset,
                last: range.offset + (range.length - 1),
            }),
            version,
            limit: MESSAGE_MAX_BYTES,
            purpose: Purpose::Data,
        };
        let answer = self.downloader.get(&self.provider, &ask).await;
        let answer = answer.map_err(|failed| judged(url, failed))?;
        Ok((answer, self.now()?))
    }

    /// Reads a message on a thread for heavy work and leaves only our area of it.
    async fn cut(
        &self,
        answer: &Answer,
        variable: &'static Variable,
        run: UtcSecond,
        period: Period,
    ) -> Result<Cut, FieldError> {
        // Nobody closes the semaphore.
        let _place = self.decoders.acquire().await;
        let body = answer.body.clone();
        spawn_blocking(move || cut(&body, variable, run, period))
            .await
            .map_err(LoadError::from)?
    }

    /// Keeps the bytes first, the catalog may refer only to what is there.
    pub(super) async fn keep(
        self: &Arc<Self>,
        taken: Vec<Taken>,
    ) -> Result<(usize, usize), LoadError> {
        let loader = Arc::clone(self);
        spawn_blocking(move || {
            let mut keeper = lock(&loader.keeper);
            for one in &taken {
                keeper.store.put_object(&one.contents)?;
            }
            let records: Vec<FieldRecord> = taken.into_iter().map(|one| one.record).collect();
            let now = || loader.now().ok();
            let admissions = keeper.catalog.admit(Origin::Live, &records, now)?;
            let is_new = |one: &&Admission| matches!(one, Admission::New(_));
            let new = admissions.iter().filter(is_new).count();
            let rejected = records.iter().filter(|one| one.rejection.is_some()).count();
            Ok((new, rejected))
        })
        .await?
    }

    fn url(&self, run: UtcSecond, lead_h: u32) -> Url {
        let mut url = self.host.clone();
        url.set_path(&gfs::path(run, lead_h));
        url
    }

    /// Never goes back, small corrections of the clock must not reorder the arrival.
    pub(super) fn now(&self) -> Result<UtcInstant, LoadError> {
        let now = (self.now)().ok_or(LoadError::Clock)?;
        let mut last = lock(&self.last);
        let now = last.map_or(now, |last| last.max(now));
        *last = Some(now);
        Ok(now)
    }
}

/// Finds the best period of a field that the file has.
fn find(
    index: &Index<NoaaKey>,
    wish: &Wish,
    run: UtcSecond,
) -> Result<(ByteRange, Period), IndexError> {
    let mut first = None;
    for period in &wish.periods {
        match index.find(&wish.variable.key(run, *period)) {
            Ok(range) => return Ok((range, *period)),
            Err(error) => first = first.or(Some(error)),
        }
    }
    Err(first.unwrap_or_else(|| IndexError::Missing(wish.variable.name.to_owned())))
}

/// Tells a failure of one object from that of the whole provider.
pub(super) fn judged(url: &Url, failed: Failed) -> FieldError {
    match failed.error {
        DownloadError::Changed | DownloadError::Missing => {
            FieldError::Changed(failed.error.to_string())
        }
        DownloadError::Refused(_)
        | DownloadError::Limited(_)
        | DownloadError::Paused(_)
        | DownloadError::Clock
        | DownloadError::Traffic(_)
        // The provider would send the whole files.
        | DownloadError::WholeObject => FieldError::Stop(LoadError::Download {
            url: url.to_string(),
            source: Box::new(failed),
        }),
        _ if failed.poll_after.is_some() => FieldError::Broken(failed),
        _ => FieldError::Damaged(failed.to_string()),
    }
}

fn cut(
    body: &[u8],
    variable: &Variable,
    run: UtcSecond,
    period: Period,
) -> Result<Cut, FieldError> {
    let fields = read_message(body)?;
    let [field] = &fields[..] else {
        return Err(FieldError::Unlike(format!("{} fields", fields.len())));
    };
    variable.check(field, run, period)?;
    let nodes = field
        .grid
        .around(gfs::AREA)
        .ok_or_else(|| FieldError::Damaged("the grid does not cover the area".to_owned()))?;
    let values: Vec<Option<f32>> = nodes
        .iter()
        .map(|(index, _)| {
            usize::try_from(*index)
                .ok()
                .and_then(|index| field.value(index))
        })
        .collect();
    let rejection = variable.rejection(&values, field.packing_error);
    Ok(Cut {
        nodes,
        excerpt: Excerpt::new(field.packing_error, values)?,
        rejection,
    })
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic of a thread ends the load, the data of the others stay whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
