//! Public read-only API of the map. A process of its own, it never writes.

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::error::Error;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use axum::Router;
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use serde::Deserialize;
use tokio::net::TcpListener;
use tokio::{runtime, task, time};

use ala::config::{EdgeSettings, Loaded};
use ala::domain::{Mode, Seq, StreamId};
use ala::geo::Cell;
use ala::node::{READY, TrustedClock, log};
use ala::store::{ReleaseError, ReleaseReader, StoredRelease};
use ala::wire::{
    Freshness, MAX_HOURS, MIN_HOURS, Moment, Object, ObjectId, Point, PublicStatus, ReleaseState,
};

use crate::http::{Limits, Refusal, changing_json, serve};

const LIMITS: Limits = Limits {
    connections: 64,
    headers: Duration::from_secs(30),
    connection: Duration::from_secs(300),
};
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const NETWORK_THREADS: usize = 1;
/// Threads that read the disk.
const DISK_THREADS: usize = 4;
/// Small corrections of an idle clock must not add up to a jump.
const CLOCK_PERIOD: Duration = Duration::from_secs(30);

/// Damages that are remembered to log each of them once.
const MAX_NOTICED: usize = 1000;

const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const UNKNOWN: Refusal = Refusal::new(StatusCode::NOT_FOUND, "release_unknown");
const GONE: Refusal = Refusal::new(StatusCode::GONE, "release_gone");
const OUTSIDE: Refusal = Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, "outside_window");
const CLOCK_UNKNOWN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unknown");
const CLOCK_FAILED: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unavailable");
const DAMAGED: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "release_damaged");
const FOREIGN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "release_foreign");

pub fn run(config: &Loaded<EdgeSettings>) -> Result<Infallible, Box<dyn Error>> {
    let map = Arc::new(Map::new(config)?);
    let watched = Arc::clone(&map);
    thread::Builder::new().spawn(move || {
        loop {
            watched.moment().ok();
            thread::sleep(CLOCK_PERIOD);
        }
    })?;

    let runtime = runtime::Builder::new_multi_thread()
        .worker_threads(NETWORK_THREADS)
        .max_blocking_threads(DISK_THREADS)
        .enable_all()
        .build()?;
    let address = config.node.map.listen;
    runtime.block_on(async {
        let listener = TcpListener::bind(address)
            .await
            .map_err(|error| format!("cannot listen on {address}: {error}"))?;
        log("map", format_args!("listening on {address}"));
        writeln!(io::stdout(), "{READY}")?;
        Ok(serve(listener, router(map), LIMITS).await)
    })
}

fn router(map: Arc<Map>) -> Router {
    Router::new()
        .route("/map/v1/status", get(status))
        .route("/map/v1/releases/{seq}/point", get(point))
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(map)
}

async fn status(State(map): State<Arc<Map>>) -> Result<Response, Refusal> {
    let status = blocking(move || map.status()).await?;
    let body = serde_json::to_vec(&status).map_err(|_| Refusal::INTERNAL)?;
    Ok(changing_json(StatusCode::OK, body))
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
    let point = blocking(move || map.point(seq, cell, first, count)).await?;
    let body = serde_json::to_vec(&point).map_err(|_| Refusal::INTERNAL)?;
    // The hours that may be shown change with time, a kept answer would outlive them.
    Ok(changing_json(StatusCode::OK, body))
}

/// Runs work with files outside of the threads that serve the network.
async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    match time::timeout(REQUEST_TIMEOUT, task::spawn_blocking(work)).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(Refusal::INTERNAL),
        Err(_) => Err(Refusal::TIMEOUT),
    }
}

/// Everything the answers are made of.
#[derive(Debug)]
struct Map {
    mode: Mode,
    stream: StreamId,
    freshness: Freshness,
    releases: ReleaseReader,
    clock: Mutex<TrustedClock>,
    /// The last logged problem, clients repeat their requests endlessly.
    problem: Mutex<Option<String>>,
    /// Damaged parts of releases that are already in the log.
    noticed: Mutex<BTreeSet<String>>,
}

impl Map {
    fn new(config: &Loaded<EdgeSettings>) -> Result<Self, Box<dyn Error>> {
        let clock = &config.project.clock;
        Ok(Self {
            mode: config.node.mode,
            stream: config.node.stream.clone(),
            freshness: Freshness {
                aging_after_h: clock.aging_after_h,
                stale_after_h: clock.stale_after_h,
                clock_error_s: clock.clock_error_s,
            },
            releases: ReleaseReader::new(&config.node.root),
            clock: Mutex::new(TrustedClock::open(config)?),
            problem: Mutex::new(None),
            noticed: Mutex::new(BTreeSet::new()),
        })
    }

    fn status(&self) -> Result<PublicStatus, Refusal> {
        let release = self.release()?;
        let manifest = release.as_ref().map(StoredRelease::manifest);
        let moment = self.moment()?;
        let stream = self.stream.clone();
        let status = PublicStatus::new(stream, manifest, moment, &self.freshness);
        self.report(None);
        Ok(status)
    }

    /// The active release, if it belongs to this node.
    fn release(&self) -> Result<Option<StoredRelease>, Refusal> {
        let release = self.releases.active().map_err(|error| {
            self.report(Some(format!("active release is unusable: {error}")));
            DAMAGED
        })?;
        if let Some(release) = &release
            && !self.owns(release)
        {
            let found = release.manifest().release();
            let (mode, stream) = (found.mode, &found.stream);
            let problem = format!("active release belongs to {mode} stream {stream}");
            self.report(Some(problem));
            return Err(FOREIGN);
        }
        Ok(release)
    }

    fn owns(&self, release: &StoredRelease) -> bool {
        let found = release.manifest().release();
        found.mode == self.mode && found.stream == self.stream
    }

    /// Series of one cell. All of it comes from one release, or there is no answer.
    fn point(&self, seq: Seq, cell: Cell, first: u32, count: u32) -> Result<Point, Refusal> {
        let release = self
            .releases
            .release(seq)
            .map_err(|error| self.refuse(&error))?
            .ok_or(UNKNOWN)?;
        if !self.owns(&release) {
            return Err(FOREIGN);
        }
        let manifest = release.manifest();
        let (state, window) = self.freshness.judge(Some(manifest), self.moment()?);
        if state == ReleaseState::ClockUnknown {
            return Err(CLOCK_UNKNOWN);
        }
        if !window.contains(first, count) {
            return Err(OUTSIDE);
        }

        let Object::Static(terrain) = self.object(&release, ObjectId::Static)? else {
            return Err(DAMAGED);
        };
        let mut point = Point::new(seq, cell, &terrain);
        let anchor = manifest.release().anchor;
        for offset in first..first + count {
            let id = ObjectId::hour(offset).ok_or(OUTSIDE)?;
            let start = anchor
                .checked_add(i64::from(offset))
                .map_err(|_| Refusal::INTERNAL)?;
            let Object::Hour(hour) = self.object(&release, id)? else {
                return Err(DAMAGED);
            };
            point.push(start, &hour);
        }
        Ok(point)
    }

    fn object(&self, release: &StoredRelease, id: ObjectId) -> Result<Object, Refusal> {
        release
            .object(id)
            .map_err(|error| self.refuse(&error))?
            .ok_or(DAMAGED)
    }

    /// Answer to a request for a release that cannot be read.
    fn refuse(&self, error: &ReleaseError) -> Refusal {
        if matches!(error, ReleaseError::Gone(_)) {
            return GONE;
        }
        let mut noticed = self.noticed.lock().unwrap_or_else(PoisonError::into_inner);
        if noticed.len() >= MAX_NOTICED {
            noticed.clear();
        }
        let message = error.to_string();
        if !noticed.contains(&message) {
            log("map", &message);
            noticed.insert(message);
        }
        DAMAGED
    }

    fn moment(&self) -> Result<Moment, Refusal> {
        let mut clock = self.clock.lock().unwrap_or_else(PoisonError::into_inner);
        clock
            .now()
            .map(Moment::Trusted)
            .or_else(|_| clock.shown().map(Moment::Untrusted))
            .map_err(|error| {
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
