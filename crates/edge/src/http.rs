//! Listener with limits and answers shared by all routes.

use std::convert::Infallible;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::header::{
    CACHE_CONTROL, CONTENT_TYPE, ETAG, HeaderValue, IF_NONE_MATCH, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::time;

use ala::domain::Sha256Digest;
use ala::node::log;

/// Pause after a failed accept, for example when no file descriptors are left.
const ACCEPT_PAUSE: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub connections: usize,
    /// For the headers of a request, also the longest silence between two requests.
    pub headers: Duration,
    /// For a whole connection, so that a slow reader cannot hold it forever.
    pub connection: Duration,
}

/// Serves connections until the runtime ends. New ones wait while there are too many.
pub async fn serve(listener: TcpListener, router: Router, limits: Limits) -> Infallible {
    let slots = Arc::new(Semaphore::new(limits.connections));
    loop {
        let Ok(slot) = Arc::clone(&slots).acquire_owned().await else {
            // Never happens, nobody closes the semaphore.
            time::sleep(ACCEPT_PAUSE).await;
            continue;
        };
        let stream = match listener.accept().await {
            Ok((stream, _)) => stream,
            Err(error) if is_of_the_client(&error) => continue,
            Err(error) => {
                log("map", format_args!("cannot accept a connection: {error}"));
                time::sleep(ACCEPT_PAUSE).await;
                continue;
            }
        };
        let service = TowerToHyperService::new(router.clone());
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(limits.headers)
            .serve_connection(TokioIo::new(stream), service);
        tokio::spawn(async move {
            // A broken connection concerns only its client.
            let _ = time::timeout(limits.connection, connection).await;
            drop(slot);
        });
    }
}

fn is_of_the_client(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::ConnectionReset
    )
}

/// Refusal with a code for programs. Details belong to the log only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal {
    pub status: StatusCode,
    pub error: &'static str,
}

impl Refusal {
    pub const NOT_FOUND: Self = Self::new(StatusCode::NOT_FOUND, "not_found");
    pub const METHOD: Self = Self::new(StatusCode::METHOD_NOT_ALLOWED, "method_not_allowed");
    pub const INTERNAL: Self = Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal");
    pub const TIMEOUT: Self = Self::new(StatusCode::SERVICE_UNAVAILABLE, "timeout");

    pub const fn new(status: StatusCode, error: &'static str) -> Self {
        Self { status, error }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let body = format!("{{\"error\":\"{}\"}}", self.error);
        changing_json(self.status, body.into_bytes())
    }
}

pub const JSON: &str = "application/json";
pub const BINARY: &str = "application/octet-stream";

/// JSON that must not be kept by the client.
pub fn changing_json(status: StatusCode, body: Vec<u8>) -> Response {
    let mut response = respond(status, "no-store", body);
    set_type(&mut response, JSON);
    response
}

fn respond(status: StatusCode, cache: &'static str, body: Vec<u8>) -> Response {
    let mut response = Response::new(Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(CACHE_CONTROL, HeaderValue::from_static(cache));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn set_type(response: &mut Response, content_type: &'static str) {
    let value = HeaderValue::from_static(content_type);
    response.headers_mut().insert(CONTENT_TYPE, value);
}

/// Bytes that never change, identified by a tag.
///
/// The client may keep them but has to ask before every use: the time to show them
/// ends, although the bytes stay the same.
#[derive(Debug)]
pub struct Tagged {
    pub tag: Tag,
    pub content_type: &'static str,
    /// Absent when the client has them already.
    pub body: Option<Vec<u8>>,
}

impl IntoResponse for Tagged {
    fn into_response(self) -> Response {
        let Ok(tag) = HeaderValue::from_str(&self.tag.0) else {
            return Refusal::INTERNAL.into_response();
        };
        let mut response = match self.body {
            Some(body) => {
                let mut response = respond(StatusCode::OK, "no-cache", body);
                set_type(&mut response, self.content_type);
                response
            }
            None => respond(StatusCode::NOT_MODIFIED, "no-cache", Vec::new()),
        };
        response.headers_mut().insert(ETAG, tag);
        response
    }
}

/// Strong entity tag with its quotes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag(String);

impl Tag {
    pub fn whole(digest: Sha256Digest) -> Self {
        Self(format!("\"{digest}\""))
    }

    /// A named part of the contents with this digest.
    pub fn part(digest: Sha256Digest, name: &str) -> Self {
        Self(format!("\"{digest}.{name}\""))
    }

    /// Whether the client names this tag among those it has.
    pub fn is_known(&self, headers: &HeaderMap) -> bool {
        headers
            .get_all(IF_NONE_MATCH)
            .iter()
            .filter_map(|value| value.to_str().ok())
            // Our own tags hold no commas, so others may be torn apart.
            .flat_map(|value| value.split(','))
            .map(str::trim)
            .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == self.0)
    }
}

#[cfg(test)]
mod tests;
