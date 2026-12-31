//! Private API of the valley server, the only way to change what the node holds.

use std::error::Error;
use std::future::poll_fn;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::rejection::{PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use rustls::time_provider::TimeProvider;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::runtime::{self, Runtime};
use tokio::time;

use ala::config::{EdgeSettings, Loaded};
use ala::domain::{Seq, Sha256Digest, StreamId, UtcInstant};
use ala::node::{SharedClock, log};
use ala::store::{Installed, Journal, JournalError, ReleaseError, ReleaseStore, free_bytes};
use ala::wire::{
    Ack, AdmissionError, BLOCK_BYTES, BlockId, MANIFEST_MAX_BYTES, Manifest, ManifestError,
    Missing, Moment, Name, ObjectError, ObjectId, Page, SyncStatus,
};

use crate::http::{Limits, Listener, Refusal, blocking, changing_json};
use crate::observe::SharedJournal;
use crate::tls;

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
const COMMIT_MAX_BYTES: usize = 1024;
const ACK_MAX_BYTES: usize = 1024;
/// Greatest number of the contract, any program reads it exactly.
const NUMBER_MAX: u64 = (1 << 53) - 1;
const BLOCK_DIGEST_HEADER: &str = "x-block-sha256";

const BAD_REQUEST: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "bad_request");
const TOO_LARGE: Refusal = Refusal::new(StatusCode::PAYLOAD_TOO_LARGE, "too_large");
const MALFORMED: Refusal = Refusal::new(StatusCode::BAD_REQUEST, "manifest_malformed");
const CLOCK_UNKNOWN: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "clock_unknown");
const NO_SPACE: Refusal = Refusal::new(StatusCode::INSUFFICIENT_STORAGE, "no_space");
const UNKNOWN: Refusal = Refusal::new(StatusCode::NOT_FOUND, "release_unknown");
const GONE: Refusal = Refusal::new(StatusCode::GONE, "release_gone");
// The valley server has to read the journal from its beginning.
const OTHER_EPOCH: Refusal = Refusal::new(StatusCode::CONFLICT, "epoch_changed");
const AHEAD: Refusal = Refusal::new(StatusCode::CONFLICT, "cursor_ahead");
const EVENTS_GONE: Refusal = Refusal::new(StatusCode::GONE, "events_gone");
const NO_JOURNAL: Refusal = Refusal::new(StatusCode::SERVICE_UNAVAILABLE, "journal_unavailable");
// The valley server has to choose another number.
const CONFLICT: Refusal = Refusal::new(StatusCode::CONFLICT, "digest_conflict");
const OLD_NUMBER: Refusal = Refusal::new(StatusCode::CONFLICT, "old_number");
const INCOMPLETE: Refusal = Refusal::new(StatusCode::CONFLICT, "release_incomplete");
const COMPLETE: Refusal = Refusal::new(StatusCode::CONFLICT, "release_complete");
const BLOCK_CONFLICT: Refusal = Refusal::new(StatusCode::CONFLICT, "block_conflict");
// Damaged on the way, or on the disk. It may be sent again.
const BLOCK_DIGEST: Refusal = unprocessable("block_digest");
const OBJECT_DIGEST: Refusal = unprocessable("object_digest");
// Sending the same release again is of no use.
const INVALID: Refusal = unprocessable("manifest_invalid");
const OTHER_NUMBER: Refusal = unprocessable("seq_mismatch");
const FOREIGN: Refusal = unprocessable("release_foreign");
const FUTURE: Refusal = unprocessable("release_from_future");
const EXPIRED: Refusal = unprocessable("release_expired");
const OLD_ANCHOR: Refusal = unprocessable("old_anchor");

const INCONSISTENT: Refusal = unprocessable("release_invalid");
const NO_BLOCK: Refusal = unprocessable("block_unknown");
const BLOCK_LENGTH: Refusal = unprocessable("block_length");
const OBJECT_INVALID: Refusal = unprocessable("object_invalid");

const fn unprocessable(error: &'static str) -> Refusal {
    Refusal::new(StatusCode::UNPROCESSABLE_ENTITY, error)
}

/// Serves the API until the returned runtime is dropped.
pub fn start(
    config: &Loaded<EdgeSettings>,
    store: ReleaseStore,
    clock: Arc<SharedClock>,
    journal: SharedJournal,
) -> Result<Runtime, Box<dyn Error>> {
    if let Some(seq) = store.state()?.pending {
        let left = store.missing(seq)?.count();
        log(
            "sync",
            format_args!("release {seq} is continued, {left} blocks are missing"),
        );
    }
    let (identity, tls) = tls::acceptor(&config.node.sync, Arc::clone(&clock))?;
    let sync = Arc::new(Sync {
        stream: config.node.stream.clone(),
        root: config.node.root.clone(),
        reserve: u64::from(config.node.map.min_free_mib) << 20,
        clock: Arc::clone(&clock),
        store: Mutex::new(store),
        journal,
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
        .route("/sync/v1/observations", get(observations))
        .route(
            "/sync/v1/observations/ack",
            post(confirm).layer(DefaultBodyLimit::max(ACK_MAX_BYTES)),
        )
        .route(
            "/sync/v1/releases/{seq}",
            get(missing)
                .put(register)
                .layer(DefaultBodyLimit::max(MANIFEST_MAX_BYTES)),
        )
        .route(
            "/sync/v1/releases/{seq}/objects/{object}/blocks/{block}",
            put(put_block).layer(DefaultBodyLimit::max(BLOCK_BYTES as usize)),
        )
        .route(
            "/sync/v1/releases/{seq}/commit",
            post(commit).layer(DefaultBodyLimit::max(COMMIT_MAX_BYTES)),
        )
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(sync)
}

async fn status(State(sync): State<Arc<Sync>>) -> Result<Response, Refusal> {
    json(&blocking(move || sync.status()).await?)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct After {
    after: u64,
    epoch: Option<Name>,
}

async fn observations(
    State(sync): State<Arc<Sync>>,
    query: Result<Query<After>, QueryRejection>,
) -> Result<Response, Refusal> {
    let Query(After { after, epoch }) = query.map_err(|_| BAD_REQUEST)?;
    if after > NUMBER_MAX {
        return Err(BAD_REQUEST);
    }
    let page = blocking(move || sync.page(epoch.as_ref(), after));
    json(&page.await?)
}

async fn confirm(State(sync): State<Arc<Sync>>, request: Request) -> Result<Response, Refusal> {
    let body = body(request).await?;
    let ack: Ack = serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)?;
    if !(1..=NUMBER_MAX).contains(&ack.through) {
        return Err(BAD_REQUEST);
    }
    blocking(move || sync.confirm(&ack)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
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

async fn put_block(
    State(sync): State<Arc<Sync>>,
    path: Result<Path<(u64, ObjectId, u32)>, PathRejection>,
    headers: HeaderMap,
    request: Request,
) -> Result<Response, Refusal> {
    let size = request.body().size_hint().exact();
    let known = async {
        if size.is_some_and(|size| size > u64::from(BLOCK_BYTES)) {
            return Err(TOO_LARGE);
        }
        let Path((seq, object, block)) = path.map_err(|_| BAD_REQUEST)?;
        let seq = Seq::try_from(seq).map_err(|_| BAD_REQUEST)?;
        let id = BlockId { object, block };
        let sha256 = one_digest(&headers).ok_or(BAD_REQUEST)?;
        let sync = Arc::clone(&sync);
        let expected = blocking(move || sync.block_bytes(seq, id)).await?;
        if size.is_some_and(|size| size != u64::from(expected)) {
            return Err(BLOCK_LENGTH);
        }
        Ok((seq, id, sha256))
    };
    let (seq, id, sha256) = match known.await {
        Ok(known) => known,
        Err(refusal) => {
            // Otherwise the connection breaks before the client reads the reason.
            let _ = time::timeout(BODY_TIMEOUT, skip(request.into_body())).await;
            return Err(refusal);
        }
    };
    let bytes = body(request).await?;
    blocking(move || sync.put_block(seq, id, sha256, &bytes)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commit {
    manifest_sha256: Sha256Digest,
}

async fn commit(
    State(sync): State<Arc<Sync>>,
    seq: Result<Path<u64>, PathRejection>,
    request: Request,
) -> Result<Response, Refusal> {
    let seq = number(seq)?;
    let body = body(request).await?;
    let commit: Commit = serde_json::from_slice(&body).map_err(|_| BAD_REQUEST)?;
    blocking(move || sync.commit(seq, commit.manifest_sha256)).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

fn one_digest(headers: &HeaderMap) -> Option<Sha256Digest> {
    let mut values = headers.get_all(BLOCK_DIGEST_HEADER).iter();
    let digest = values.next()?.to_str().ok()?.parse().ok()?;
    values.next().is_none().then_some(digest)
}

/// Reads a body without keeping it, not more than two blocks: the client also has to
/// learn that a block is too large.
async fn skip(mut body: Body) {
    let mut left = 2 * BLOCK_BYTES as usize;
    while let Some(Ok(frame)) = poll_fn(|context| Pin::new(&mut body).poll_frame(context)).await {
        match left.checked_sub(frame.data_ref().map_or(0, Bytes::len)) {
            Some(rest) => left = rest,
            None => return,
        }
    }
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
        ReleaseError::OldNumber { .. } | ReleaseError::Superseded(_) => OLD_NUMBER,
        ReleaseError::Incomplete(_) => INCOMPLETE,
        ReleaseError::Invalid(_) => INCONSISTENT,
        ReleaseError::OldAnchor { .. } => OLD_ANCHOR,
        ReleaseError::NoSpace { .. } => NO_SPACE,
        ReleaseError::Io { source, .. } if source.kind() == io::ErrorKind::StorageFull => NO_SPACE,
        ReleaseError::Complete(_) => COMPLETE,
        ReleaseError::NoBlock(_) => NO_BLOCK,
        ReleaseError::BlockLength { .. } => BLOCK_LENGTH,
        ReleaseError::BlockDigest(_) => BLOCK_DIGEST,
        ReleaseError::BlockConflict(_) => BLOCK_CONFLICT,
        ReleaseError::BadObject { source, .. } => match source {
            ObjectError::Length { .. } | ObjectError::Digest => OBJECT_DIGEST,
            _ => OBJECT_INVALID,
        },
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
    journal: SharedJournal,
}

impl Sync {
    fn store(&self) -> MutexGuard<'_, ReleaseStore> {
        // The database undoes what a panic has left unfinished.
        self.store.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Works with any clock, the times of the events do not depend on it.
    fn page(&self, epoch: Option<&Name>, after: u64) -> Result<Page, Refusal> {
        self.with_journal(|journal| journal.page(epoch, after))
    }

    fn confirm(&self, ack: &Ack) -> Result<(), Refusal> {
        self.with_journal(|journal| journal.confirm(&ack.epoch, ack.through))
    }

    fn with_journal<T>(
        &self,
        work: impl FnOnce(&mut Journal) -> Result<T, JournalError>,
    ) -> Result<T, Refusal> {
        let result = work(self.journal.lock().as_mut().ok_or(NO_JOURNAL)?);
        result.map_err(|error| {
            log("sync", format_args!("observations refused: {error}"));
            if error.is_damage() {
                self.journal.condemn();
            }
            match error {
                JournalError::OtherEpoch { .. } => OTHER_EPOCH,
                JournalError::Ahead { .. } => AHEAD,
                JournalError::Gone { .. } => EVENTS_GONE,
                _ => NO_JOURNAL,
            }
        })
    }

    fn now(&self) -> Result<UtcInstant, Refusal> {
        match self.clock.moment() {
            Ok(Moment::Trusted(now)) => Ok(now),
            Ok(Moment::Untrusted(_)) | Err(_) => Err(CLOCK_UNKNOWN),
        }
    }

    /// Space that releases may still take.
    fn free(&self) -> Result<u64, Refusal> {
        let free = free_bytes(&self.root).map_err(|error| {
            log("sync", format_args!("free space is not known: {error}"));
            Refusal::INTERNAL
        })?;
        Ok(free.saturating_sub(self.reserve))
    }

    /// Refuses a useless block before it is read.
    fn block_bytes(&self, seq: Seq, id: BlockId) -> Result<u32, Refusal> {
        self.now()?;
        let expected = self.store().block_bytes(seq, id);
        expected.map_err(|error| refuse(&error))
    }

    fn put_block(
        &self,
        seq: Seq,
        id: BlockId,
        sha256: Sha256Digest,
        bytes: &[u8],
    ) -> Result<(), Refusal> {
        let mut store = self.store();
        store
            .put_block(seq, id, sha256, bytes, self.now()?, self.free()?)
            .map_err(|error| refuse(&error))
    }

    fn commit(&self, seq: Seq, manifest_sha256: Sha256Digest) -> Result<(), Refusal> {
        let mut store = self.store();
        let installed = store
            .commit(seq, manifest_sha256, self.now()?)
            .map_err(|error| refuse(&error))?;
        if installed == Installed::New {
            log("sync", format_args!("release {seq} is active"));
        }
        Ok(())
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
        let free = self.free()?;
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
