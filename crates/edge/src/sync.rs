//! Private API of the valley server, the only way to change what the node holds.

use std::error::Error;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::Response;
use axum::routing::get;
use rustls::time_provider::TimeProvider;
use tokio::net::TcpListener;
use tokio::runtime::{self, Runtime};
use tokio::time;

use ala::config::{EdgeSettings, Loaded};
use ala::domain::StreamId;
use ala::node::log;
use ala::store::{ReleaseStore, free_bytes};
use ala::wire::{Moment, SyncStatus};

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
        .fallback(async || Refusal::NOT_FOUND)
        .method_not_allowed_fallback(async || Refusal::METHOD)
        .with_state(sync)
}

async fn status(State(sync): State<Arc<Sync>>) -> Result<Response, Refusal> {
    let status = blocking(move || sync.status()).await?;
    let body = serde_json::to_vec(&status).map_err(|_| Refusal::INTERNAL)?;
    Ok(changing_json(StatusCode::OK, body))
}

#[derive(Debug)]
struct Sync {
    stream: StreamId,
    root: PathBuf,
    clock: Arc<SharedClock>,
    store: Mutex<ReleaseStore>,
}

impl Sync {
    /// Answers with any clock and with a damaged release, so that both can be seen.
    fn status(&self) -> Result<SyncStatus, Refusal> {
        let failed = |error: &dyn std::fmt::Display| {
            log("sync", format_args!("status is not available: {error}"));
            Refusal::INTERNAL
        };
        let store = self.store.lock().unwrap_or_else(PoisonError::into_inner);
        let high_water = store.high_water().map_err(|error| failed(&error))?;
        let active = store.active().map_err(|error| failed(&error))?;
        drop(store);
        Ok(SyncStatus {
            stream: self.stream.clone(),
            high_water,
            active: active.map_or(0, |seq| seq.get()),
            pending: 0,
            free_bytes: free_bytes(&self.root).map_err(|error| failed(&error))?,
            clock_ok: matches!(self.clock.moment(), Ok(Moment::Trusted(_))),
        })
    }
}
