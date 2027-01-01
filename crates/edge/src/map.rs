//! Public read-only API of the map. A process of its own, it never writes.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::error::Error;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::get;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::runtime;

use ala::config::{EdgeSettings, Loaded, NodeSettings};
use ala::domain::{Mode, Seq, Sha256Digest, StreamId, UtcInstant};
use ala::geo::{Cell, Grid};
use ala::node::{READY, SharedClock, log};
use ala::store::{ReleaseError, ReleaseReader, StoredRelease};
use ala::wire::{
    Freshness, Hour, HourField, MAX_HOURS, MIN_HOURS, Moment, Object, ObjectId, PlaneField, Point,
    PublicStatus, ReleaseState, Static,
};

use crate::basemap::Basemap;
use crate::http::{
    ASK, BINARY, Form, JPEG, JSON, Limits, Listener, Refusal, Tag, Tagged, blocking, changing_json,
    packed_json,
};
use crate::observe::camera::{CameraError, FrameDescription, LastFrame};
use crate::page;
use crate::place::Place;
use crate::series::{Cache, Series};

const LIMITS: Limits = Limits {
    connections: 128,
    // Longer than the minute between two questions of the page, so that a touch after a pause
    // does not have to wait for a new connection.
    headers: Duration::from_secs(75),
    connection: Duration::from_secs(300),
};
const NETWORK_THREADS: usize = 1;
/// Threads that read the disk.
const DISK_THREADS: usize = 4;

/// How often a new release is looked for, so that it is prepared before anybody asks.
const LOOK: Duration = Duration::from_secs(1);
/// Longest time that a new release is kept back for its preparation. The Raspberry Pi 4 of the
/// hut needed 9 s for 84 hours of a grid with half as many cells, measured with one client, and
/// this is about three times what the present one should take.
const PREPARATION: Duration = Duration::from_secs(60);

/// Name of the thread that prepares a release.
const PREPARING: &str = "series";

/// Damages that are remembered to log each of them once.
const MAX_NOTICED: usize = 1000;

const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const UNKNOWN: Refusal = Refusal::new(StatusCode::NOT_FOUND, "release_unknown");
const GONE: Refusal = Refusal::new(StatusCode::GONE, "release_gone");
const OUTSIDE: Refusal = Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, "outside_window");
const CLOCK_UNKNOWN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unknown");
const CLOCK_FAILED: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unavailable");
const DAMAGED: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "release_damaged");
const NO_FRAME: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "frame_damaged");
const FOREIGN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "release_foreign");

pub fn run(config: &Loaded<EdgeSettings>) -> Result<Infallible, Box<dyn Error>> {
    let map = Arc::new(Map::new(config)?);
    let runtime = runtime::Builder::new_multi_thread()
        .worker_threads(NETWORK_THREADS)
        .max_blocking_threads(DISK_THREADS)
        .enable_all()
        .build()?;
    let watching = Arc::clone(&map);
    thread::Builder::new().spawn(move || {
        loop {
            // A problem is logged there, and the next request meets it as well.
            let _ = watching.release();
            thread::sleep(LOOK);
        }
    })?;
    let place = Place::new(config)?;
    let basemap = Basemap::open(config).unwrap_or_else(|error| {
        log("map", format_args!("there is no background: {error}"));
        Basemap::blank(&place)
    });
    let map_settings = &config.node.map;
    let departures = (map_settings.departures).then_some(map_settings.departure_marks);
    // The page is packed once, before anybody can ask for it.
    let router = router(
        map,
        page::routes(&place, basemap, departures)?,
        Bytes::from(place.json()?),
    );
    let address = config.node.map.listen;
    runtime.block_on(async {
        let socket = TcpListener::bind(address)
            .await
            .map_err(|error| format!("cannot listen on {address}: {error}"))?;
        log("map", format_args!("listening on {address}"));
        writeln!(io::stdout(), "{READY}")?;
        let listener = Listener {
            name: "map",
            socket,
            limits: LIMITS,
            tls: None,
        };
        Ok(listener.serve(router).await)
    })
}

fn router(map: Arc<Map>, page: Router<Arc<Map>>, place: Bytes) -> Router {
    Router::new()
        .merge(page)
        .route(
            "/map/v1/place",
            get(async move |headers: HeaderMap| described(&place, &headers)),
        )
        .route("/map/v1/status", get(status))
        .route("/map/v1/camera", get(camera))
        .route("/map/v1/camera/{sha256}", get(frame))
        .route("/map/v1/releases/{seq}", get(manifest))
        .route("/map/v1/releases/{seq}/static", get(terrain))
        .route("/map/v1/releases/{seq}/layers/{hour}/{field}", get(layer))
        .route("/map/v1/releases/{seq}/point", get(point))
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(map)
}

/// The area and the station. The page has the same inside, this is for other programs.
fn described(place: &Bytes, headers: &HeaderMap) -> Tagged {
    let form = Form::only(Tag::whole(Sha256Digest::of(place)), headers);
    Tagged {
        body: (!form.is_known()).then(|| place.clone()),
        content_type: JSON,
        cache: ASK,
        form,
    }
}

async fn status(State(map): State<Arc<Map>>) -> Result<Response, Refusal> {
    let status = blocking(move || map.status()).await?;
    let body = serde_json::to_vec(&status).map_err(|_| Refusal::INTERNAL)?;
    Ok(changing_json(StatusCode::OK, body))
}

/// The camera of the hut. It has nothing to do with the forecast and is shown without one too.
#[derive(Debug, Serialize)]
struct CameraStatus {
    /// Whether frames are shown here at all.
    enabled: bool,
    /// Absent while the clock cannot be trusted, then the age of a frame is unknown.
    now: Option<UtcInstant>,
    frame: Option<FrameDescription>,
}

async fn camera(State(map): State<Arc<Map>>) -> Result<Response, Refusal> {
    let status = blocking(move || map.camera()).await?;
    let body = serde_json::to_vec(&status).map_err(|_| Refusal::INTERNAL)?;
    Ok(changing_json(StatusCode::OK, body))
}

async fn frame(
    State(map): State<Arc<Map>>,
    sha256: Result<Path<String>, PathRejection>,
    headers: HeaderMap,
) -> Result<Tagged, Refusal> {
    let Path(sha256) = sha256.map_err(|_| BAD_REQUEST)?;
    let sha256 = sha256.parse().map_err(|_| BAD_REQUEST)?;
    blocking(move || map.frame(sha256, &headers)).await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PointQuery {
    col: u32,
    row: u32,
    first: u32,
    count: u32,
}

async fn point(
    State(map): State<Arc<Map>>,
    seq: Result<Path<u64>, PathRejection>,
    query: Result<Query<PointQuery>, QueryRejection>,
    headers: HeaderMap,
) -> Result<Response, Refusal> {
    let (Ok(Path(seq)), Ok(Query(query))) = (seq, query) else {
        return Err(BAD_REQUEST);
    };
    let seq = Seq::try_from(seq).map_err(|_| BAD_REQUEST)?;
    let cell = Cell::new(query.row, query.col).ok_or(BAD_REQUEST)?;
    let (first, count) = (query.first, query.count);
    if first >= MAX_HOURS || !(1..=MIN_HOURS).contains(&count) {
        return Err(BAD_REQUEST);
    }
    blocking(move || {
        let point = map.point(seq, cell, first, count)?;
        let body = serde_json::to_vec(&point).map_err(|_| Refusal::INTERNAL)?;
        // The hours that may be shown change with time, a kept answer would outlive them.
        packed_json(body, &headers)
    })
    .await
}

/// Bytes of a release that are given away as they are.
#[derive(Debug, Clone, Copy)]
enum Part {
    Manifest,
    Static,
    Layer(u32, HourField),
}

async fn manifest(
    State(map): State<Arc<Map>>,
    seq: Result<Path<u64>, PathRejection>,
    headers: HeaderMap,
) -> Result<Tagged, Refusal> {
    let Path(seq) = seq.map_err(|_| BAD_REQUEST)?;
    part(map, seq, Part::Manifest, headers).await
}

async fn terrain(
    State(map): State<Arc<Map>>,
    seq: Result<Path<u64>, PathRejection>,
    headers: HeaderMap,
) -> Result<Tagged, Refusal> {
    let Path(seq) = seq.map_err(|_| BAD_REQUEST)?;
    part(map, seq, Part::Static, headers).await
}

async fn layer(
    State(map): State<Arc<Map>>,
    path: Result<Path<(u64, u32, String)>, PathRejection>,
    headers: HeaderMap,
) -> Result<Tagged, Refusal> {
    let Path((seq, hour, field)) = path.map_err(|_| BAD_REQUEST)?;
    let field = HourField::named(&field).ok_or(BAD_REQUEST)?;
    if hour >= MAX_HOURS {
        return Err(BAD_REQUEST);
    }
    part(map, seq, Part::Layer(hour, field), headers).await
}

async fn part(map: Arc<Map>, seq: u64, part: Part, headers: HeaderMap) -> Result<Tagged, Refusal> {
    let seq = Seq::try_from(seq).map_err(|_| BAD_REQUEST)?;
    blocking(move || map.part(seq, part, &headers)).await
}

/// Everything the answers are made of.
#[derive(Debug)]
struct Map {
    mode: Mode,
    stream: StreamId,
    grid: Grid,
    freshness: Freshness,
    releases: ReleaseReader,
    /// Present when everybody may see it.
    last_frame: Option<LastFrame>,
    clock: Arc<SharedClock>,
    /// The last logged problem, clients repeat their requests endlessly.
    problem: Mutex<Option<String>>,
    /// Damaged parts of releases and frames that are already in the log.
    noticed: Mutex<BTreeSet<String>>,
    cache: Mutex<Cache>,
    shown: Mutex<Shown>,
}

/// The release that the state tells about. It follows the active one.
#[derive(Debug, Default)]
struct Shown {
    release: Option<StoredRelease>,
    /// Since when there is a newer one.
    outdated: Option<Instant>,
}

impl Map {
    fn new(config: &Loaded<EdgeSettings>) -> Result<Self, Box<dyn Error>> {
        let clock = &config.project.clock;
        Ok(Self {
            mode: config.node.mode,
            stream: config.node.stream.clone(),
            grid: config.project.area.grid(),
            freshness: Freshness {
                aging_after_h: clock.aging_after_h,
                stale_after_h: clock.stale_after_h,
                clock_error_s: clock.clock_error_s,
            },
            releases: ReleaseReader::new(config.node.channel_root()),
            last_frame: LastFrame::open(config),
            clock: SharedClock::open(config)?,
            problem: Mutex::new(None),
            noticed: Mutex::new(BTreeSet::new()),
            cache: Mutex::new(Cache::new((config.node.map.cache_mib as usize) << 20)),
            shown: Mutex::default(),
        })
    }

    fn status(self: &Arc<Self>) -> Result<PublicStatus, Refusal> {
        let release = self.release()?;
        let manifest = release.as_ref().map(StoredRelease::manifest);
        let moment = self.moment()?;
        let stream = self.stream.clone();
        let status = PublicStatus::new(stream, manifest, moment, &self.freshness);
        self.report(None);
        Ok(status)
    }

    fn camera(&self) -> Result<CameraStatus, Refusal> {
        let now = self.clock.trusted();
        let frame = match (&self.last_frame, now) {
            (Some(last), Some(now)) => last.describe(now).map_err(|error| self.no_frame(&error))?,
            _ => None,
        };
        Ok(CameraStatus {
            enabled: self.last_frame.is_some(),
            now,
            frame,
        })
    }

    fn frame(&self, sha256: Sha256Digest, headers: &HeaderMap) -> Result<Tagged, Refusal> {
        let last = self.last_frame.as_ref().ok_or(Refusal::NOT_FOUND)?;
        let now = self.clock.trusted().ok_or(CLOCK_UNKNOWN)?;
        let picture = last
            .picture(sha256, now)
            .map_err(|error| self.no_frame(&error))?
            .ok_or(Refusal::NOT_FOUND)?;
        let form = Form::only(Tag::whole(sha256), headers);
        Ok(Tagged {
            body: (!form.is_known()).then(|| picture.into()),
            content_type: JPEG,
            cache: ASK,
            form,
        })
    }

    fn no_frame(&self, error: &CameraError) -> Refusal {
        self.notice(format!("camera: {error}"));
        NO_FRAME
    }

    /// The release to show, if the active one belongs to this node. A new one is prepared for
    /// fast answers first, and the previous one is shown for these moments.
    fn release(self: &Arc<Self>) -> Result<Option<StoredRelease>, Refusal> {
        // The lock is held while the active one is read, so nobody returns to an older one.
        let mut guard = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let shown = &mut *guard;
        let Some(active) = self.active()? else {
            *shown = Shown::default();
            return Ok(None);
        };
        self.start_preparing(&active);
        if let Some(previous) = &shown.release
            && previous.manifest().sha256() != active.manifest().sha256()
        {
            let since = *shown.outdated.get_or_insert_with(Instant::now);
            if since.elapsed() < PREPARATION && self.is_worth_waiting(previous, &active)? {
                return Ok(Some(previous.clone()));
            }
        }
        *shown = Shown {
            release: Some(active.clone()),
            outdated: None,
        };
        Ok(Some(active))
    }

    /// Whether the previous release can stand in for the active one that is not ready yet.
    fn is_worth_waiting(
        &self,
        previous: &StoredRelease,
        active: &StoredRelease,
    ) -> Result<bool, Refusal> {
        let (old, new) = (previous.manifest(), active.manifest());
        let (_, window) = self.freshness.judge(Some(old), self.moment()?);
        // It may be removed, or the node itself has gone back to an earlier one.
        let is_there = matches!(self.releases.release(old.release().seq), Ok(Some(_)));
        let cache = self.cache();
        // Without fast answers of its own the previous one is no better, it may be damaged.
        Ok(cache.is_expected(new.sha256())
            && cache.get(old.sha256()).is_some()
            && window.count > 0
            && is_there)
    }

    /// A damaged release does not stand in for a newer one.
    fn stop_keeping(&self, release: &StoredRelease) {
        let mut shown = self.shown.lock().unwrap_or_else(PoisonError::into_inner);
        let digest = release.manifest().sha256();
        if (shown.release.as_ref()).is_some_and(|shown| shown.manifest().sha256() == digest) {
            shown.release = None;
        }
    }

    /// The active release, if it belongs to this node.
    fn active(&self) -> Result<Option<StoredRelease>, Refusal> {
        let release = self.releases.active().map_err(|error| {
            self.report(Some(format!("active release is unusable: {error}")));
            DAMAGED
        })?;
        if let Some(release) = &release
            && !self.owns(release)
        {
            let found = release.manifest().release();
            let (mode, stream) = (found.mode, &found.stream);
            let problem = if found.grid == self.grid {
                format!("active release belongs to {mode} stream {stream}")
            } else {
                "active release has another grid than the settings".to_owned()
            };
            self.report(Some(problem));
            return Err(FOREIGN);
        }
        Ok(release)
    }

    fn owns(&self, release: &StoredRelease) -> bool {
        let found = release.manifest().release();
        found.mode == self.mode && found.stream == self.stream && found.grid == self.grid
    }

    /// The release with this number and no other one.
    fn numbered(&self, seq: Seq) -> Result<StoredRelease, Refusal> {
        let release = self
            .releases
            .release(seq)
            .map_err(|error| self.refuse(&error))?
            .ok_or(UNKNOWN)?;
        if self.owns(&release) {
            Ok(release)
        } else {
            Err(FOREIGN)
        }
    }

    /// Refuses hours of the release that must not be shown now.
    fn require_hours(
        &self,
        release: &StoredRelease,
        first: u32,
        count: u32,
    ) -> Result<(), Refusal> {
        let manifest = Some(release.manifest());
        let (state, window) = self.freshness.judge(manifest, self.moment()?);
        if state == ReleaseState::ClockUnknown {
            Err(CLOCK_UNKNOWN)
        } else if window.contains(first, count) {
            Ok(())
        } else {
            Err(OUTSIDE)
        }
    }

    /// Unchanged bytes of a release. The body is read only when the client lacks it.
    fn part(&self, seq: Seq, part: Part, headers: &HeaderMap) -> Result<Tagged, Refusal> {
        let release = self.numbered(seq)?;
        let manifest = release.manifest();
        // Only a forecast expires, the terrain and the description do not.
        if let Part::Layer(hour, _) = part {
            self.require_hours(&release, hour, 1)?;
        }
        let digest = |id| {
            let entry = manifest.objects().iter().find(|entry| entry.id == id);
            entry.map(|entry| entry.sha256).ok_or(DAMAGED)
        };
        let (tag, content_type) = match part {
            Part::Manifest => (Tag::whole(manifest.sha256()), JSON),
            Part::Static => (Tag::whole(digest(ObjectId::Static)?), BINARY),
            Part::Layer(hour, field) => {
                let id = ObjectId::hour(hour).ok_or(OUTSIDE)?;
                (Tag::part(digest(id)?, field.spec().id), BINARY)
            }
        };
        let form = Form::agreed(tag, headers);
        let body = if form.is_known() {
            None
        } else {
            Some(form.apply(self.read(&release, part)?)?)
        };
        Ok(Tagged {
            form,
            content_type,
            cache: ASK,
            body,
        })
    }

    fn read(&self, release: &StoredRelease, part: Part) -> Result<Vec<u8>, Refusal> {
        Ok(match part {
            Part::Manifest => release.manifest().body().to_vec(),
            Part::Static => self.terrain(release)?.as_bytes().to_vec(),
            Part::Layer(hour, field) => self.hour(release, hour)?.plane(field).to_vec(),
        })
    }

    /// Series of one cell. All of it comes from one release, or there is no answer.
    fn point(
        self: &Arc<Self>,
        seq: Seq,
        cell: Cell,
        first: u32,
        count: u32,
    ) -> Result<Point, Refusal> {
        let release = self.numbered(seq)?;
        self.require_hours(&release, first, count)?;
        let anchor = release.manifest().release().anchor;
        let start = |offset: u32| {
            anchor
                .checked_add(i64::from(offset))
                .map_err(|_| Refusal::INTERNAL)
        };
        let hours = first..first + count;
        if let Some(series) = self.prepared(&release)
            && let Some(all) = series.cell(cell)
        {
            let mut point = Point::new(seq, cell, &series.terrain);
            for offset in hours {
                let hour = all.get(offset as usize).ok_or(DAMAGED)?;
                point.push(start(offset)?, hour);
            }
            return Ok(point);
        }
        let mut point = Point::new(seq, cell, &self.terrain(&release)?);
        for offset in hours {
            let hour = self.hour(&release, offset)?;
            point.push(start(offset)?, &hour.cell(cell));
        }
        Ok(point)
    }

    /// Rearranged release. Requests are answered from the files until the end of the work.
    fn prepared(self: &Arc<Self>, release: &StoredRelease) -> Option<Arc<Series>> {
        self.start_preparing(release);
        self.cache().get(release.manifest().sha256())
    }

    /// Rearranges a release in a thread of its own, unless it is done already or another one
    /// is being rearranged.
    fn start_preparing(self: &Arc<Self>, release: &StoredRelease) {
        let digest = release.manifest().sha256();
        let mut cache = self.cache();
        if cache.begin(digest) {
            let (map, release) = (Arc::clone(self), release.clone());
            let started = thread::Builder::new()
                .name(PREPARING.to_owned())
                .spawn(move || map.prepare(&release));
            if let Err(error) = started {
                log("map", format_args!("cannot prepare a release: {error}"));
                cache.end(digest, None);
            }
        }
    }

    fn prepare(&self, release: &StoredRelease) {
        let manifest = release.manifest();
        let (seq, digest) = (manifest.release().seq, manifest.sha256());
        let hours = u32::try_from(manifest.hours()).unwrap_or(0);
        let series = self
            .terrain(release)
            .and_then(|terrain| {
                Series::build(digest, terrain, hours, |offset| self.hour(release, offset))
            })
            .ok()
            .flatten();
        let message = if self.cache().end(digest, series) {
            "is ready for fast answers"
        } else {
            "is answered from its files only"
        };
        log("map", format_args!("release {seq} {message}"));
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn terrain(&self, release: &StoredRelease) -> Result<Static, Refusal> {
        match self.object(release, ObjectId::Static)? {
            Object::Static(terrain) => Ok(terrain),
            Object::Hour(_) => Err(DAMAGED),
        }
    }

    fn hour(&self, release: &StoredRelease, offset: u32) -> Result<Hour, Refusal> {
        match self.object(release, ObjectId::hour(offset).ok_or(OUTSIDE)?)? {
            Object::Hour(hour) => Ok(hour),
            Object::Static(_) => Err(DAMAGED),
        }
    }

    fn object(&self, release: &StoredRelease, id: ObjectId) -> Result<Object, Refusal> {
        let object = release.object(id).map_err(|error| {
            if !matches!(error, ReleaseError::Gone(_)) {
                self.stop_keeping(release);
            }
            self.refuse(&error)
        })?;
        object.ok_or(DAMAGED)
    }

    /// Answer to a request for a release that cannot be read.
    fn refuse(&self, error: &ReleaseError) -> Refusal {
        if matches!(error, ReleaseError::Gone(_)) {
            return GONE;
        }
        self.notice(error.to_string());
        DAMAGED
    }

    /// Logs a damage once, however often it is asked for.
    fn notice(&self, message: String) {
        let mut noticed = self.noticed.lock().unwrap_or_else(PoisonError::into_inner);
        if noticed.len() >= MAX_NOTICED {
            noticed.clear();
        }
        if !noticed.contains(&message) {
            log("map", &message);
            noticed.insert(message);
        }
    }

    fn moment(&self) -> Result<Moment, Refusal> {
        self.clock.moment().map_err(|error| {
            self.report(Some(format!("time cannot be read: {error}")));
            CLOCK_FAILED
        })
    }

    /// Logs a problem once, until it changes or goes away.
    fn report(&self, problem: Option<String>) {
        let mut last = self.problem.lock().unwrap_or_else(PoisonError::into_inner);
        if *last != problem {
            match &problem {
                Some(problem) => log("map", problem),
                None => log("map", "answers normally again"),
            }
            *last = problem;
        }
    }
}
