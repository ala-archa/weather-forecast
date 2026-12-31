//! Private API of the node in the hut, as its only client sees it.

use std::error::Error;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use http_body_util::{BodyExt, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{CONTENT_TYPE, HOST, RETRY_AFTER};
use hyper::{Method, Request, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::client::Resumption;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, version};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::task::JoinHandle;
use tokio::time;
use tokio_rustls::TlsConnector;

use ala::config::ValleyLink;
use ala::domain::{Seq, Sha256Digest};
use ala::node::SharedClock;
use ala::store::Cursor;
use ala::tls::{Identity, Role};
use ala::wire::{Ack, BlockId, Manifest, Missing, Page, SyncStatus};

use crate::pace::{Pace, PacedBody};

/// A full page of observations with the longest names is the largest one.
const ANSWER_MAX_BYTES: usize = 256 * 1024;
const HTTPS_PORT: u16 = 443;

#[derive(Debug, Error)]
pub enum LinkError {
    #[error("no connection: {0}")]
    Connect(#[source] std::io::Error),
    #[error("connection is broken: {}", with_causes(.0))]
    Http(#[from] hyper::Error),
    #[error("no answer in time")]
    Timeout,
    #[error("the node refuses with {status}: {error}")]
    Refused {
        status: u16,
        error: String,
        retry_after: Option<Duration>,
    },
    #[error("the answer does not follow the contract")]
    Answer,
    #[error("request cannot be made")]
    Request,
}

impl LinkError {
    /// Whether the link failed and not the node behind it.
    pub fn is_broken(&self) -> bool {
        matches!(self, Self::Connect(_) | Self::Http(_) | Self::Timeout)
    }
}

/// The library names only the kind of a failure. A refused certificate of ours is
/// among the causes.
fn with_causes(error: &hyper::Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text = format!("{text}: {error}");
        cause = error.source();
    }
    text
}

/// What does not change between connections.
pub struct Client {
    host: String,
    port: u16,
    /// Path of the API, without a slash at the end.
    base: String,
    name: ServerName<'static>,
    identity: Identity,
    tls: TlsConnector,
    pace: Pace,
    timeout: Duration,
}

impl Client {
    pub fn new(link: &ValleyLink, clock: Arc<SharedClock>) -> Result<Self, Box<dyn Error>> {
        let (identity, key) =
            Identity::load(Role::Client, &link.client_cert, &link.client_key, &link.ca)?;
        let mut tls = ClientConfig::builder_with_details(Arc::clone(&identity.provider), clock)
            .with_protocol_versions(&[&version::TLS13])?
            .with_root_certificates(Arc::clone(&identity.roots))
            .with_client_auth_cert(identity.chain.clone(), key)?;
        // Every connection checks the certificate of the node again.
        tls.resumption = Resumption::disabled();
        let host = link
            .url
            .host_str()
            .ok_or("the link has no host")?
            .to_owned();
        Ok(Self {
            name: ServerName::try_from(host.clone())?,
            host,
            port: link.url.port().unwrap_or(HTTPS_PORT),
            base: link.url.path().trim_end_matches('/').to_owned(),
            identity,
            tls: TlsConnector::from(Arc::new(tls)),
            pace: Pace::new(link.rate_bps),
            timeout: Duration::from_secs(link.timeout_s.into()),
        })
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    pub async fn connect(&self) -> Result<Session, LinkError> {
        let connect = async {
            let socket = TcpStream::connect((self.host.as_str(), self.port)).await?;
            socket.set_nodelay(true)?;
            self.tls.connect(self.name.clone(), socket).await
        };
        let stream = time::timeout(self.timeout, connect)
            .await
            .unwrap_or_else(|_| Err(ErrorKind::TimedOut.into()))
            .map_err(LinkError::Connect)?;
        let (sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
        Ok(Session {
            sender,
            // Its errors reach the requests.
            driver: tokio::spawn(async {
                let _ = connection.await;
            }),
            authority: format!("{}:{}", self.host, self.port),
            base: self.base.clone(),
            pace: self.pace.clone(),
            timeout: self.timeout,
        })
    }
}

/// One connection. After an error it is of no use.
pub struct Session {
    sender: SendRequest<PacedBody>,
    driver: JoinHandle<()>,
    authority: String,
    base: String,
    pace: Pace,
    timeout: Duration,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.driver.abort();
    }
}

impl Session {
    pub async fn status(&mut self) -> Result<SyncStatus, LinkError> {
        self.json(Method::GET, "/status", Bytes::new()).await
    }

    /// Events from the cursor on, without one from the beginning of the journal. The last
    /// known event is asked again: a hut that has gone back to an earlier copy of its
    /// journal uses the numbers for other events.
    pub async fn observations(&mut self, cursor: Option<&Cursor>) -> Result<Page, LinkError> {
        let path = match cursor {
            Some(Cursor { epoch, through }) => {
                let after = through.saturating_sub(1);
                format!("/observations?after={after}&epoch={epoch}")
            }
            None => "/observations?after=0".to_owned(),
        };
        self.json(Method::GET, &path, Bytes::new()).await
    }

    pub async fn confirm(&mut self, ack: &Ack) -> Result<(), LinkError> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/observations/ack", self.base))
            .header(CONTENT_TYPE, "application/json");
        let body = serde_json::to_vec(ack).map_err(|_| LinkError::Request)?;
        self.done(request, body.into()).await
    }

    pub async fn announce(&mut self, manifest: &Manifest) -> Result<Missing, LinkError> {
        let path = format!("/releases/{}", manifest.release().seq);
        let body = Bytes::copy_from_slice(manifest.body());
        self.json(Method::PUT, &path, body).await
    }

    pub async fn missing(&mut self, seq: Seq) -> Result<Missing, LinkError> {
        let path = format!("/releases/{seq}");
        self.json(Method::GET, &path, Bytes::new()).await
    }

    pub async fn put_block(
        &mut self,
        seq: Seq,
        id: BlockId,
        bytes: &[u8],
    ) -> Result<(), LinkError> {
        let request = Request::builder()
            .method(Method::PUT)
            .uri(format!(
                "{}/releases/{seq}/objects/{}/blocks/{}",
                self.base, id.object, id.block
            ))
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("X-Block-SHA256", Sha256Digest::of(bytes).to_string());
        self.done(request, Bytes::copy_from_slice(bytes)).await
    }

    pub async fn commit(&mut self, seq: Seq, sha256: Sha256Digest) -> Result<(), LinkError> {
        let request = Request::builder()
            .method(Method::POST)
            .uri(format!("{}/releases/{seq}/commit", self.base))
            .header(CONTENT_TYPE, "application/json");
        let body = format!("{{\"manifest_sha256\":\"{sha256}\"}}");
        self.done(request, body.into()).await
    }

    async fn json<T: DeserializeOwned>(
        &mut self,
        method: Method,
        path: &str,
        body: Bytes,
    ) -> Result<T, LinkError> {
        let request = Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header(CONTENT_TYPE, "application/json");
        let (status, answer) = self.exchange(request, body).await?;
        if status != StatusCode::OK {
            return Err(LinkError::Answer);
        }
        serde_json::from_slice(&answer).map_err(|_| LinkError::Answer)
    }

    async fn done(
        &mut self,
        request: hyper::http::request::Builder,
        body: Bytes,
    ) -> Result<(), LinkError> {
        match self.exchange(request, body).await? {
            (StatusCode::NO_CONTENT, _) => Ok(()),
            _ => Err(LinkError::Answer),
        }
    }

    async fn exchange(
        &mut self,
        request: hyper::http::request::Builder,
        body: Bytes,
    ) -> Result<(StatusCode, Bytes), LinkError> {
        // The limited speed is not the fault of the node.
        let timeout = self.timeout + self.pace.time_for(body.len());
        let request = request
            .header(HOST, &self.authority)
            .body(self.pace.body(body))
            .map_err(|_| LinkError::Request)?;
        let answer = async {
            self.sender.ready().await?;
            let answer = self.sender.send_request(request).await?;
            let (head, body) = answer.into_parts();
            let body = Limited::new(body, ANSWER_MAX_BYTES).collect().await;
            let body = body.map_err(|_| LinkError::Answer)?.to_bytes();
            Ok::<_, LinkError>((head, body))
        };
        let (head, body) = time::timeout(timeout, answer)
            .await
            .map_err(|_| LinkError::Timeout)??;
        if head.status.is_success() {
            return Ok((head.status, body));
        }
        let retry_after = head.headers.get(RETRY_AFTER);
        let retry_after = retry_after.and_then(|value| value.to_str().ok()?.parse().ok());
        Err(LinkError::Refused {
            status: head.status.as_u16(),
            error: reason(&body),
            retry_after: retry_after.map(Duration::from_secs),
        })
    }
}

/// Reason in the words of the contract. Anything else must not reach the log.
fn reason(body: &[u8]) -> String {
    #[derive(Deserialize)]
    struct Refusal {
        error: String,
    }

    let is_plain = |text: &String| {
        let known = |byte: u8| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte);
        (1..=80).contains(&text.len()) && text.bytes().all(known)
    };
    serde_json::from_slice::<Refusal>(body)
        .ok()
        .map(|refusal| refusal.error)
        .filter(is_plain)
        .unwrap_or_else(|| "no reason".to_owned())
}
