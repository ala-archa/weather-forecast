//! Loads a run of a model: from the indexes to the revisions of the catalog. The parts
//! that do not depend on the format of the provider serve the other sources too.

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, VecDeque};
use std::fmt::{self, Display};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use thiserror::Error;
use tokio::sync::Semaphore;
use tokio::task::{JoinError, JoinSet, spawn_blocking};
use url::Url;

use ala::core::geopotential_height;
use ala::domain::{
    Access, FieldKey, FieldRecord, Geometry, GeometryError, HeightCorrection, Origin,
    RecordNameError, Sha256Digest, SourceId, SourceUnit, SurfaceNode, TimeError, Timing,
    UtcInstant, UtcSecond,
};
use ala::geo::LonLat;
use ala::ingest::{DecodeError, Excerpt};
use ala::store::{
    Admission, Catalog, CatalogError, Channel, Purpose, SnapshotStore, StoreError, TrafficError,
};

use super::grib::{GribError, read_message};
use super::index::{ByteRange, EcmwfKey, Index, IndexError, NoaaKey, Period};
use super::product::{self, Product, Publisher, Unlike, Variable};
use crate::download::{Answer, Ask, DownloadError, Downloader, Failed, Part, Provider};

/// That of an ensemble has 2 MB.
pub(super) const INDEX_MAX_BYTES: u64 = 4_000_000;
pub(super) const MESSAGE_MAX_BYTES: u64 = 32_000_000;
/// Limits of a provider, NOAA and ECMWF have the same ones.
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
    #[error("name of the source: {0}")]
    Source(#[from] RecordNameError),
    #[error("host of the source: {0}")]
    Host(#[from] url::ParseError),
    #[error("the source is loaded only for every {0}th hour from 00 UTC")]
    Run(u8),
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
    /// The provider does not have files from these leads on yet. Members of an ensemble
    /// that have files of their own come one by one.
    pub unpublished_from: BTreeMap<Option<u8>, u32>,
    pub stopped: Option<LoadError>,
}

impl Report {
    pub fn is_complete(&self) -> bool {
        self.failures.is_empty()
            && self.rejected == 0
            && self.unpublished_from.is_empty()
            && self.stopped.is_none()
    }

    pub(super) fn set_unpublished(&mut self, member: Option<u8>, lead_h: u32) {
        let first = self.unpublished_from.entry(member).or_insert(lead_h);
        *first = lead_h.min(*first);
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

/// Index of one file.
enum Listing {
    Noaa(Index<NoaaKey>),
    Ecmwf(Index<EcmwfKey>),
}

impl Listing {
    fn has_own_control(&self) -> bool {
        matches!(self, Self::Ecmwf(index) if index.has_control())
    }
}

/// With the digest of its bytes and the time when it came.
type ReadIndex = (Listing, Sha256Digest, UtcInstant);

/// Contents of a message that belong to our area.
struct Cut {
    nodes: Vec<(u32, LonLat)>,
    excerpt: Excerpt,
    rejection: Option<String>,
    /// Which one of the wanted it is.
    period: Period,
}

/// The run and where its values lie.
struct Run {
    start: UtcSecond,
    geometry: Geometry,
    id: Sha256Digest,
    place: Sha256Digest,
    /// Fields that were kept before.
    known: Vec<FieldKey>,
    /// The same of the deterministic run that is the control of this ensemble.
    control: Vec<FieldKey>,
}

/// One field that is looked for in one file.
struct Wish {
    variable: &'static Variable,
    member: Option<u8>,
    /// From the best to the last resort.
    periods: Vec<Period>,
    /// The deterministic run already has it, but the file may show that it is not the
    /// control.
    is_borrowed: bool,
}

impl Display for Wish {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.variable)?;
        self.member
            .map_or(Ok(()), |member| write!(f, " of member {member}"))
    }
}

struct Progress {
    /// Leads and members of the files that are left.
    files: VecDeque<(u32, Option<u8>)>,
    /// Files in a row that have only failures.
    useless: u32,
    report: Report,
}

/// Where the files of a source are and how far they are taken.
pub(super) struct Endpoint {
    pub(super) provider: Provider,
    pub(super) host: Url,
    pub(super) source: SourceId,
    pub(super) last_lead_h: u32,
}

/// A source with files of another kind has no product here, but the rest is the same.
pub struct Loader<P = &'static Product> {
    product: P,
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

impl<P: Send + Sync + 'static> Loader<P> {
    pub(super) fn of(
        product: P,
        endpoint: Endpoint,
        downloader: Downloader,
        store: SnapshotStore,
        catalog: Catalog,
        now: Now,
    ) -> Self {
        Self {
            product,
            downloader,
            provider: endpoint.provider,
            host: endpoint.host,
            last_lead_h: endpoint.last_lead_h,
            source: endpoint.source,
            keeper: Mutex::new(Keeper { store, catalog }),
            decoders: Semaphore::new(DECODERS),
            now,
            last: Mutex::new(None),
        }
    }

    /// Bytes that all models have cost in the last 24 hours.
    pub fn spent(&self) -> Result<u64, LoadError> {
        Ok(self.downloader.traffic().usage(self.now()?)?.nwp.spent)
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

    /// Never goes back, small corrections of the clock must not reorder the arrival.
    pub(super) fn now(&self) -> Result<UtcInstant, LoadError> {
        let now = (self.now)().ok_or(LoadError::Clock)?;
        let mut last = lock(&self.last);
        let now = last.map_or(now, |last| last.max(now));
        *last = Some(now);
        Ok(now)
    }
}

impl Loader {
    pub fn new(
        downloader: Downloader,
        product: &'static Product,
        last_lead_h: u32,
        store: SnapshotStore,
        catalog: Catalog,
        now: Now,
    ) -> Result<Self, LoadError> {
        let provider = product.provider;
        let endpoint = Endpoint {
            provider: Provider::new(provider, Channel::Nwp, IN_FLIGHT, STARTS_PER_SECOND),
            host: product.host.parse()?,
            source: product.source.parse()?,
            last_lead_h,
        };
        Ok(Self::of(product, endpoint, downloader, store, catalog, now))
    }

    /// Loads what is not here yet. A repeated call continues after any failure.
    pub async fn load(self: &Arc<Self>, start: UtcSecond) -> Result<Report, LoadError> {
        let period_h = self.product.run_period_h;
        if start.unix() % (i64::from(period_h) * 3600) != 0 {
            return Err(LoadError::Run(period_h));
        }
        let run = Arc::new(self.prepare(start).await?);
        let step = usize::try_from(self.product.step_h).unwrap_or(usize::MAX);
        let leads = (0..=self.last_lead_h).step_by(step);
        let members = self.product.members.files();
        let files = leads.flat_map(|lead_h| members.iter().map(move |one| (lead_h, *one)));
        let progress = Arc::new(Mutex::new(Progress {
            files: files.collect(),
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

    async fn work(self: &Arc<Self>, run: &Arc<Run>, progress: &Mutex<Progress>) {
        loop {
            let (lead_h, member) = {
                let mut progress = lock(progress);
                if progress.report.stopped.is_some() {
                    return;
                }
                let Some((lead_h, member)) = progress.files.pop_front() else {
                    return;
                };
                let end_h = progress.report.unpublished_from.get(&member);
                if end_h.is_some_and(|end_h| lead_h >= *end_h) {
                    continue;
                }
                (lead_h, member)
            };
            let wishes = self.wishes(run, lead_h, member);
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
            let result = self.file(run, (lead_h, member), &wishes, &mut file).await;
            let mut progress = lock(progress);
            if file.new > 0 {
                progress.useless = 0;
            } else if !file.failures.is_empty() {
                progress.useless += 1;
            }
            let useless = progress.useless;
            let report = &mut progress.report;
            report.new += file.new;
            report.known += file.known;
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
            if !file.unpublished_from.is_empty() {
                report.set_unpublished(member, lead_h);
            }
        }
    }

    /// Finds out what is here already and where the model surface is.
    async fn prepare(self: &Arc<Self>, start: UtcSecond) -> Result<Run, LoadError> {
        let known = self.known(self.product, start)?;
        let control = match self.product.control {
            Some(control) => self.known(control, start)?,
            None => Vec::new(),
        };
        let mut owners = if self.product.control.is_some() {
            control.iter()
        } else {
            known.iter()
        };
        let surface = owners.find(|record| {
            // The levels of pressure have fields of the same name.
            let wanted = &self.product.surface;
            record.key.variable == wanted.name && record.key.level == wanted.level()
        });
        let geometry = match (surface, self.product.control) {
            (Some(record), _) => lock(&self.keeper).catalog.geometry(record.geometry)?,
            (None, None) => self.surface(start).await?,
            (None, Some(control)) => {
                let reason = format!("{} of the same run has to be loaded first", control.source);
                return Err(LoadError::NoSurface(reason));
            }
        };
        let keys = |records: Vec<FieldRecord>| records.into_iter().map(|one| one.key).collect();
        Ok(Run {
            start,
            id: geometry.id(),
            place: geometry.place(),
            geometry,
            known: keys(known),
            control: keys(control),
        })
    }

    /// Fields of a run that need not be loaded again.
    fn known(&self, product: &Product, start: UtcSecond) -> Result<Vec<FieldRecord>, LoadError> {
        let source = product.source.parse()?;
        let known = lock(&self.keeper).catalog.loaded(&source, start)?;
        Ok(known
            .into_iter()
            .map(|one| one.record)
            // A new version of the code has to read the messages again, and instead of
            // damaged values the provider may have others.
            .filter(|record| record.parser == product.parser && record.rejection.is_none())
            .collect())
    }

    async fn surface(self: &Arc<Self>, start: UtcSecond) -> Result<Geometry, LoadError> {
        let variable = &self.product.surface;
        let periods = variable.wanted(0).concat();
        let member = self.product.members.files().first().copied().flatten();
        let wish = Wish {
            variable,
            member,
            periods,
            is_borrowed: false,
        };
        let no_surface = |error: FieldError| match error {
            FieldError::Stop(error) => error,
            other => LoadError::NoSurface(other.to_string()),
        };
        let (url, index_url) = self.urls(start, 0, member);
        let (index, _, first_seen) = self
            .index(&index_url)
            .await
            .map_err(no_surface)?
            .ok_or_else(|| LoadError::NoSurface("the run is not published yet".to_owned()))?;
        let (range, periods) = find(self.product, &index, &wish, start)
            .map_err(|error| LoadError::NoSurface(error.to_string()))?;
        let (answer, received_at) = self.message(&url, range, None).await.map_err(no_surface)?;
        let cut = self
            .cut(&answer, &wish, start, periods)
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
                let height = f64::from(height);
                Ok(SurfaceNode {
                    index: *index,
                    lat: place.lat,
                    lon: place.lon,
                    surface_m: Some(match variable.unit() {
                        SourceUnit::SquareMetrePerSquareSecond => geopotential_height(height),
                        _ => height,
                    }),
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
            control: Vec::new(),
        };
        let taken = self
            .describe(
                &run,
                (&wish, cut.period),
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
    fn wishes(
        &self,
        run: &Run,
        lead_h: u32,
        file: Option<u8>,
    ) -> Result<(usize, Vec<Wish>), LoadError> {
        let members = self.product.members.of_file(file);
        // One run has one control: its own one, or else the deterministic run.
        let is_control = |key: &FieldKey| key.member == Some(0);
        let may_borrow = self.product.control.is_some() && !run.known.iter().any(is_control);
        let mut known = 0;
        let mut wishes = Vec::new();
        for variable in &self.product.variables {
            for periods in variable.wanted(lead_h) {
                let times = periods
                    .iter()
                    .map(|period| product::timing(run.start, *period))
                    .collect::<Result<Vec<Timing>, _>>()?;
                let is_here = |keys: &[FieldKey], member: Option<u8>| {
                    keys.iter().any(|key| {
                        key.member == member.map(u16::from)
                            && key.variable == variable.name
                            && key.level == variable.level()
                            && key.place == run.place
                            && times.contains(&key.timing)
                    })
                };
                for member in &members {
                    if is_here(&run.known, *member) {
                        known += 1;
                        continue;
                    }
                    wishes.push(Wish {
                        variable,
                        member: *member,
                        periods: periods.clone(),
                        is_borrowed: may_borrow
                            && *member == Some(0)
                            && is_here(&run.control, None),
                    });
                }
            }
        }
        // The file is not read only to see whether it has a control of its own.
        if wishes.iter().all(|wish| wish.is_borrowed) {
            known += wishes.len();
            wishes.clear();
        }
        Ok((known, wishes))
    }

    /// Loads and keeps the fields of one file and adds to the report what has come of it.
    async fn file(
        self: &Arc<Self>,
        run: &Arc<Run>,
        (lead_h, member): (u32, Option<u8>),
        wishes: &[Wish],
        report: &mut Report,
    ) -> Result<(), LoadError> {
        let failure = |field: &dyn Display, reason: &dyn Display| Failure {
            lead_h,
            field: field.to_string(),
            reason: reason.to_string(),
        };
        let (url, index_url) = self.urls(run.start, lead_h, member);
        // A file may be replaced while it is read, then everything starts again.
        for is_last in [false, true] {
            report.failures.clear();
            report.known = 0;
            let (index, digest, first_seen) = match self.index(&index_url).await {
                Ok(Some(index)) => index,
                Ok(None) => {
                    report.set_unpublished(member, lead_h);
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
                let (range, periods) = match find(self.product, &index, wish, run.start) {
                    Ok(found) => found,
                    Err(IndexError::Missing(_))
                        if self.product.control.is_some()
                            && wish.member == Some(0)
                            && !index.has_own_control() =>
                    {
                        if wish.is_borrowed {
                            report.known += 1;
                        } else {
                            let reason = "neither this file nor the deterministic run has it";
                            report.failures.push(failure(wish, &reason));
                        }
                        continue;
                    }
                    Err(error) => {
                        report.failures.push(failure(wish, &error));
                        continue;
                    }
                };
                let field = self
                    .field(run, wish, (&url, range, periods), &mut version, first_seen)
                    .await;
                let error = match field {
                    Ok(field) => {
                        taken.push(field);
                        continue;
                    }
                    Err(error) => error,
                };
                report.failures.push(failure(wish, &error));
                match error {
                    FieldError::Stop(error) => {
                        report.failures.pop();
                        stopped = Some(error);
                        break;
                    }
                    FieldError::Changed(_) => is_changed = true,
                    // Another index explains it, with the same one only this field is bad.
                    FieldError::Unlike(_) => match self.index(&index_url).await {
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
        (url, range, periods): (&Url, ByteRange, Vec<Period>),
        version: &mut Option<String>,
        first_seen: UtcInstant,
    ) -> Result<Taken, FieldError> {
        let (answer, received_at) = self.message(url, range, version.clone()).await?;
        if version.is_none() {
            version.clone_from(&answer.version);
        }
        let cut = self.cut(&answer, wish, run.start, periods).await?;
        let is_same_place = |((index, place), node): (&(u32, LonLat), &SurfaceNode)| {
            (*index, place.lat, place.lon) == (node.index, node.lat, node.lon)
        };
        let nodes = run.geometry.nodes();
        if cut.nodes.len() != nodes.len() || !cut.nodes.iter().zip(nodes).all(is_same_place) {
            return Err(FieldError::Unlike("other nodes".to_owned()));
        }
        self.describe(
            run,
            (wish, cut.period),
            (url, range),
            (first_seen, received_at),
            &cut.excerpt,
            cut.rejection,
        )
    }

    fn describe(
        &self,
        run: &Run,
        (wish, period): (&Wish, Period),
        (url, range): (&Url, ByteRange),
        (first_seen, received_at): (UtcInstant, UtcInstant),
        excerpt: &Excerpt,
        rejection: Option<String>,
    ) -> Result<Taken, FieldError> {
        let variable = wish.variable;
        let contents = excerpt.encode()?;
        let last = range.offset + (range.length - 1);
        let timing = product::timing(run.start, period).map_err(LoadError::from)?;
        let record = FieldRecord {
            key: FieldKey {
                source: self.source.clone(),
                access: Access::NativeGrib,
                grid: self.product.grid.to_owned(),
                place: run.place,
                run: run.start,
                member: wish.member.map(u16::from),
                variable: variable.name.to_owned(),
                level: variable.level(),
                timing,
            },
            geometry: run.id,
            unit: variable.unit(),
            model_version: None,
            parser: self.product.parser.to_owned(),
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
                let index = match self.product.publisher {
                    Publisher::Noaa => Index::noaa(&answer.body, None).map(Listing::Noaa),
                    Publisher::Ecmwf { .. } => Index::ecmwf(&answer.body, None).map(Listing::Ecmwf),
                };
                let index = index.map_err(|error| FieldError::Damaged(error.to_string()))?;
                Ok(Some((index, Sha256Digest::of(&answer.body), seen)))
            }
            Err(failed) if matches!(failed.error, DownloadError::Missing) => Ok(None),
            Err(failed) => Err(judged(url, failed)),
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
        wish: &Wish,
        run: UtcSecond,
        periods: Vec<Period>,
    ) -> Result<Cut, FieldError> {
        // Nobody closes the semaphore.
        let _place = self.decoders.acquire().await;
        let body = answer.body.clone();
        let field = (self.product, wish.variable, wish.member);
        spawn_blocking(move || cut(&body, field, run, &periods))
            .await
            .map_err(LoadError::from)?
    }

    /// Of a file and of its index.
    fn urls(&self, run: UtcSecond, lead_h: u32, member: Option<u8>) -> (Url, Url) {
        let (mut file, mut index) = (self.host.clone(), self.host.clone());
        let paths = self.product.paths(run, lead_h, member);
        file.set_path(&paths.0);
        index.set_path(&paths.1);
        (file, index)
    }
}

/// Finds a field and the periods that it may have. NOAA tells the period in the index,
/// then it is the best one that the file has.
fn find(
    product: &Product,
    index: &Listing,
    wish: &Wish,
    run: UtcSecond,
) -> Result<(ByteRange, Vec<Period>), IndexError> {
    let mut first = None;
    match index {
        Listing::Noaa(index) => {
            for period in &wish.periods {
                match index.find(&wish.variable.noaa_key(wish.member, run, *period)) {
                    Ok(range) => return Ok((range, vec![*period])),
                    Err(error) => first = first.or(Some(error)),
                }
            }
        }
        Listing::Ecmwf(index) => {
            // All periods of a wish have the same end.
            let lead_h = wish.periods.first().map(|period| period.end_h);
            for key in lead_h
                .into_iter()
                .flat_map(|h| product.ecmwf_keys(wish.variable, wish.member, run, h))
            {
                match index.find(&key) {
                    Ok(range) => return Ok((range, wish.periods.clone())),
                    Err(error) => first = first.or(Some(error)),
                }
            }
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
    (product, variable, member): (&Product, &Variable, Option<u8>),
    run: UtcSecond,
    periods: &[Period],
) -> Result<Cut, FieldError> {
    let fields = read_message(body)?;
    let [field] = &fields[..] else {
        return Err(FieldError::Unlike(format!("{} fields", fields.len())));
    };
    let period = product.check(variable, member, field, run, periods)?;
    let nodes = field
        .grid
        .around(product::AREA)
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
        period,
    })
}

pub(super) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic of a thread ends the load, the data of the others stay whole.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
