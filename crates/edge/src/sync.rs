//! Private API of the valley server, the only way to change what the node holds.

use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::PathRejection;
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Request, State};
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use rustls::time_provider::TimeProvider;
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::runtime::{self, Runtime};
use tokio::time;

use ala::config::{EdgeSettings, Loaded};
use ala::domain::{Seq, StreamId, UtcInstant};
use ala::node::log;
use ala::store::{ReleaseError, ReleaseStore, free_bytes};
use ala::wire::{
    AdmissionError, MANIFEST_MAX_BYTES, Manifest, ManifestError, Missing, Moment, SyncStatus,
};

use crate::clock::SharedClock;
use crate::http::{Limits, Listener, Refusal, blocking, changing_json};
use crate::tls::Identity;

/// There is one client. The rest is for its connections that are not closed yet.
const LIMITS: Limits = Limits {
    connections: 16,
    headers: Duration::from_secs(10),
    connection: Duration::from_secs(300),
};
const NETWORK_THREADS: usize = 1;
const DISK_THREADS: usize = 2;
const CERTIFICATE_PERIOD: Duration = Duration::from_secs(24 * 3600);

/// For the body of one request.
const BODY_TIMEOUT: Duration = Duration::from_secs(30);

const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const TOO_LARGE: Refusal = Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
const MALFORMED: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "manifest_malformed");
const CLOCK_UNKNOWN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unknown");
const NO_SPACE: Refusal = Refusal::new(StatusCode::INSUFFICIENT_STORAGE, "no_space");
const UNKNOWN: Refusal = Refusal::new(StatusCode::NOT_FOUND, "release_unknown");
const GONE: Refusal = Refusal::new(StatusCode::GONE, "release_gone");
// The valley server has to choose another number.
const CONFLICT: Refusal = Refusal::new(StatusCode::CONFLICT, "digest_conflict");
const OLD_NUMBER: Refusal = Refusal::new(StatusCode::CONFLICT, "old_number");
// Sending the same release again is of no use.
const INVALID: Refusal = unprocessable("manifest_invalid");
const OTHER_NUMBER: Refusal = unprocessable("seq_mismatch");
const FOREIGN: Refusal = unprocessable("release_foreign");
const FUTURE: Refusal = unprocessable("release_from_future");
const EXPIRED: Refusal = unprocessable("release_expired");
const OLD_ANCHOR: Refusal = unprocessable("old_anchor");

const fn unprocessable(error: &'static str) -> Refusal {
    Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, error)
}

/// Serves the API until the returned runtime is dropped.
pub fn start(
    config: &Loaded<EdgeSettings>,
    store: ReleaseStore,
) -> Result<Runtime, Box<dyn Error>> {
    let clock = SharedClock::open(config)?;
    let (identity, tls) = Identity::load(&config.node.sync, Arc::clone(&clock))?;
    let sync = Arc::new(Sync {
        stream: config.node.stream.clone(),
        root: config.node.root.clone(),
        reserve: u64::from(config.node.map.min_free_mib) << 20,
        clock: Arc::clone(&clock),
        store: Mutex::new(store),
    });
    let runtime = runtime::Builder::new_multi_thread()
        .worker_threads(NETWORK_THREADS)
        .max_blocking_threads(DISK_THREADS)
        .enable_all()
        .build()?;
    let address = config.node.sync.listen;
    let socket = runtime
        .block_on(TcpListener::bind(address))
        .map_err(|error| format!("cannot listen on {address}: {error}"))?;
    log("sync", format_args!("listening on {address}"));
    let listener = Listener {
        name: "sync",
        socket,
        limits: LIMITS,
        tls: Some(tls),
    };
    runtime.spawn(listener.serve(router(sync)));
    runtime.spawn(async move {
        loop {
            if let Some(now) = clock.current_time() {
                identity.check(now);
            }
            time::sleep(CERTIFICATE_PERIOD).await;
        }
    });
    Ok(runtime)
}

fn router(sync: Arc<Sync>) -> Router {
    Router::new()
        .route("/sync/v1/status", get(status))
        .route(
            "/sync/v1/releases/{seq}",
            get(missing)
                .put(register)
                .layer(DefaultBodyLimit::max(MANIFEST_MAX_BYTES)),
        )
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(sync)
}

async fn status(State(sync): State<Arc<Sync>>) -> Result<Response, Refusal> {
    json(&blocking(move || sync.status()).await?)
}

async fn missing(
    State(sync): State<Arc<Sync>>,
    seq: Result<Path<u64>, PathRejection>,
) -> Result<Response, Refusal> {
    let seq = number(seq)?;
    let missing = blocking(move || sync.store().missing(seq).map_err(|error| refuse(&error)));
    json(&missing.await?)
}

async fn register(
    State(sync): State<Arc<Sync>>,
    seq: Result<Path<u64>, PathRejection>,
    request: Request,
) -> Result<Response, Refusal> {
    let seq = number(seq)?;
    let body = body(request).await?;
    json(&blocking(move || sync.register(seq, body.into())).await?)
}

fn number(seq: Result<Path<u64>, PathRejection>) -> Result<Seq, Refusal> {
    let Path(seq) = seq.map_err(|_| BAD_REQUEST)?;
    Seq::try_from(seq).map_err(|_| BAD_REQUEST)
}

/// Reads a body within the limits of its route.
async fn body(request: Request) -> Result<Bytes, Refusal> {
    match time::timeout(BODY_TIMEOUT, Bytes::from_request(request, &())).await {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(error)) if error.status() == StatusCode::PAYLOAD_TOO_LARGE => Err(TOO_LARGE),
        Ok(Err(_)) => Err(BAD_REQUEST),
        Err(_) => Err(Refusal::TIMEOUT),
    }
}

fn json(answer: &impl Serialize) -> Result<Response, Refusal> {
    let body = serde_json::to_vec(answer).map_err(|_| Refusal::INTERNAL)?;
    Ok(changing_json(StatusCode::OK, body))
}

/// Tells the valley server what to do next, the details stay in the log.
fn refuse(error: &ReleaseError) -> Refusal {
    log("sync", format_args!("request refused: {error}"));
    match error {
        ReleaseError::Conflict(_) => CONFLICT,
        ReleaseError::OldNumber { .. } => OLD_NUMBER,
        ReleaseError::OldAnchor { .. } => OLD_ANCHOR,
        ReleaseError::NoSpace { .. } => NO_SPACE,
        ReleaseError::Unknown(_) => UNKNOWN,
        ReleaseError::Gone(_) => GONE,
        ReleaseError::NotAdmitted(error) => match error {
            AdmissionError::Mode(_) | AdmissionError::Stream(_) | AdmissionError::Grid => FOREIGN,
            AdmissionError::Future(_) => FUTURE,
            AdmissionError::Expired => EXPIRED,
        },
        _ => Refusal::INTERNAL,
    }
}

#[derive(Debug)]
struct Sync {
    stream: StreamId,
    root: PathBuf,
    /// Space that releases must leave free.
    reserve: u64,
    clock: Arc<SharedClock>,
    store: Mutex<ReleaseStore>,
}

impl Sync {
    fn store(&self) -> MutexGuard<'_, ReleaseStore> {
        // The database undoes what a panic has left unfinished.
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Result<UtcInstant, Refusal> {
        match self.clock.moment() {
            Ok(Moment::Trusted(now)) => Ok(now),
            Ok(Moment::Untrusted(_)) | Err(_) => Err(CLOCK_UNKNOWN),
        }
    }

    fn register(&self, seq: Seq, body: Vec<u8>) -> Result<Missing, Refusal> {
        let manifest = Manifest::parse(body).map_err(|error| {
            log("sync", format_args!("manifest {seq} refused: {error}"));
            match error {
                ManifestError::TooLarge(_) => TOO_LARGE,
                ManifestError::Json(_) => MALFORMED,
                _ => INVALID,
            }
        })?;
        if manifest.release().seq != seq {
            return Err(OTHER_NUMBER);
        }
        let free = free_bytes(&self.root).map_err(|error| {
            log("sync", format_args!("free space is not known: {error}"));
            Refusal::INTERNAL
        })?;
        let free = free.saturating_sub(self.reserve);
        let mut store = self.store();
        let before = store.state().map_err(|error| refuse(&error))?;
        let missing = store
            .register(&manifest, self.now()?, free)
            .map_err(|error| refuse(&error))?;
        if before.high_water < seq.get() {
            log("sync", format_args!("release {seq} is announced"));
        }
        Ok(missing)
    }

    /// Answers with any clock and with a damaged release, so that both can be seen.
    fn status(&self) -> Result<SyncStatus, Refusal> {
        let failed = |error: &dyn std::fmt::Display| {
            log("sync", format_args!("status is not available: {error}"));
            Refusal::INTERNAL
        };
        let state = self.store().state().map_err(|error| failed(&error))?;
        Ok(SyncStatus {
            stream: self.stream.clone(),
            high_water: state.high_water,
            active: state.active.map_or(0, Seq::get),
            pending: state.pending.map_or(0, Seq::get),
            free_bytes: free_bytes(&self.root).map_err(|error| failed(&error))?,
            clock_ok: matches!(self.clock.moment(), Ok(Moment::Trusted(_))),
        })
    }
}
