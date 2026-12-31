//! Public read-only API of the map. A process of its own, it never writes.

use std::convert::Infallible;
use std::error::Error;
use std::io::{self, Write};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use tokio::net::TcpListener;
use tokio::{runtime, task, time};

use ala::config::{EdgeSettings, Loaded};
use ala::domain::{Mode, StreamId};
use ala::node::{READY, TrustedClock, log};
use ala::store::{ReleaseReader, StoredRelease};
use ala::wire::{Freshness, Moment, PublicStatus};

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
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(map)
}

async fn status(State(map): State<Arc<Map>>) -> Result<Response, Refusal> {
    let status = blocking(move || map.status()).await?;
    let body = serde_json::to_vec(&status).map_err(|_| Refusal::INTERNAL)?;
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
        if let Some(release) = &release {
            let found = release.manifest().release();
            if found.mode != self.mode || found.stream != self.stream {
                let (mode, stream) = (found.mode, &found.stream);
                let problem = format!("active release belongs to {mode} stream {stream}");
                self.report(Some(problem));
                return Err(FOREIGN);
            }
        }
        Ok(release)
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
