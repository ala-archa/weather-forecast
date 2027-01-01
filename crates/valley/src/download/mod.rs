//! Downloads from external sources within the common budget.

mod retry;

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io::ErrorKind;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use http_body_util::{BodyExt, Full};
use hyper::body::{Body, Bytes, Incoming};
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{
    ACCEPT_ENCODING, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, HOST,
    HeaderMap, IF_MATCH, RANGE, RETRY_AFTER, USER_AGENT,
};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, RootCertStore, version};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpSocket, TcpStream};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;
use tokio::time::{self, Instant};
use tokio_rustls::TlsConnector;
use url::{Origin, Url};

use ala::domain::UtcInstant;
use ala::store::{Channel, Lease, Purpose, Traffic, TrafficError};

use self::retry::{ATTEMPTS, Next, PAUSES, Trouble};
use crate::pace::Pace;

/// Connecting, the head of an answer and every part of a body have to come within it.
const TIMEOUT: Duration = Duration::from_secs(30);
/// The slowest body worth waiting for.
const LONGEST: Duration = Duration::from_secs(30 * 60);
/// Largest part of a body that is read at once.
const PART_BYTES: usize = 64 * 1024;
/// Of the system, the usual one may grow to megabytes.
const SOCKET_BYTES: u32 = 256 * 1024;
/// Most that can come and not be used when a body is given up: the buffers of the
/// system, of the encryption and of the client.
const UNREAD_BYTES: u64 = 512 * 1024;
/// Nobody means a longer one.
const LONGEST_PAUSE: Duration = Duration::from_secs(24 * 3600);
/// Of all providers together.
const PARALLEL: usize = 6;
const AGENT: &str = "weather-ingest/1.0";

#[derive(Debug, Error)]
pub enum DownloadError {
    #[error("the object is not there")]
    Missing,
    /// Its index does not describe it any more.
    #[error("the object has changed")]
    Changed,
    #[error("access is refused with {0}")]
    Refused(u16),
    #[error("too many requests")]
    Limited(Option<Duration>),
    /// The provider has asked for a pause, nothing was sent.
    #[error("the provider is on a pause")]
    Paused(Duration),
    #[error("the server answers with {status}")]
    Server {
        status: u16,
        retry_after: Option<Duration>,
    },
    #[error("unexpected answer {0}")]
    Status(u16),
    #[error("no connection: {0}")]
    Connect(#[source] std::io::Error),
    #[error("connection is broken: {0}")]
    Http(#[from] hyper::Error),
    #[error("no answer in time")]
    Timeout,
    #[error("the answer ends after {received} bytes of {expected}")]
    Short { received: u64, expected: u64 },
    #[error("the answer is larger than {0} bytes")]
    TooLarge(u64),
    #[error("the whole object comes instead of its part")]
    WholeObject,
    #[error("wrong {0} of the answer")]
    Header(&'static str),
    #[error("request cannot be made: {0}")]
    Request(&'static str),
    #[error("the time is not known")]
    Clock,
    #[error(transparent)]
    Traffic(#[from] TrafficError),
}

impl DownloadError {
    fn trouble(&self) -> Trouble {
        match self {
            Self::Missing => Trouble::Missing,
            Self::Limited(asked) => Trouble::Limited(*asked),
            Self::Paused(left) => Trouble::Later(Some(*left)),
            // Bytes leave the window and clocks get set.
            Self::Clock | Self::Traffic(TrafficError::Exhausted { .. }) => Trouble::Later(None),
            Self::Server { retry_after, .. } => Trouble::Broken(*retry_after),
            Self::Connect(_) | Self::Http(_) | Self::Timeout | Self::Short { .. } => {
                Trouble::Broken(None)
            }
            Self::Changed
            | Self::Refused(_)
            | Self::Status(_)
            | Self::TooLarge(_)
            | Self::WholeObject
            | Self::Header(_)
            | Self::Request(_)
            | Self::Traffic(_) => Trouble::Final,
        }
    }
}

/// A poll that has ended without the object.
#[derive(Debug, Error)]
#[error("{error}, attempts: {attempts}")]
pub struct Failed {
    #[source]
    pub error: DownloadError,
    pub attempts: u32,
    /// Another poll makes sense after this time, none makes sense without it.
    pub poll_after: Option<Duration>,
}

impl Failed {
    /// Whether another host with the same files may answer better. The budget and the
    /// limits of the provider are common to all its hosts.
    pub fn is_of_host(&self) -> bool {
        matches!(
            self.error,
            DownloadError::Refused(_)
                | DownloadError::Server { .. }
                | DownloadError::Connect(_)
                | DownloadError::Http(_)
                | DownloadError::Timeout
                | DownloadError::Short { .. }
        )
    }
}

/// Limits of a provider, common to all its hosts.
pub struct Provider {
    name: String,
    channel: Channel,
    in_flight: Semaphore,
    start_period: Duration,
    /// After an answer.
    rest: Duration,
    next_start: Mutex<Instant>,
}

impl Provider {
    pub fn new(name: &str, channel: Channel, in_flight: usize, starts_per_second: u32) -> Self {
        Self {
            name: name.to_owned(),
            channel,
            in_flight: Semaphore::new(in_flight.max(1)),
            start_period: Duration::from_secs(1) / starts_per_second.max(1),
            rest: Duration::ZERO,
            next_start: Mutex::new(Instant::now()),
        }
    }

    /// For a service that is asked slowly: one question at a time, and as much silence
    /// after the answer as before the next question.
    pub fn patient(name: &str, channel: Channel, pause: Duration) -> Self {
        Self {
            start_period: pause,
            rest: pause,
            ..Self::new(name, channel, 1, 1)
        }
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Waits for the next start, but not through a long pause. A pause that begins
    /// meanwhile counts too.
    async fn turn(&self, longest: Duration) -> Result<(), DownloadError> {
        loop {
            let start = {
                let mut next = lock(&self.next_start);
                let now = Instant::now();
                if *next <= now {
                    *next = now + self.start_period;
                    return Ok(());
                }
                if *next - now > longest {
                    return Err(DownloadError::Paused(*next - now));
                }
                *next
            };
            time::sleep_until(start).await;
        }
    }

    fn pause(&self, pause: Duration) {
        let mut next = lock(&self.next_start);
        *next = (*next).max(Instant::now() + pause);
    }
}

/// A place where a provider keeps its files, and what is shared on the way there.
#[derive(Clone)]
pub struct Route {
    pub downloader: Arc<Downloader>,
    pub provider: Arc<Provider>,
    pub base: Url,
}

/// Bytes of an object, the last one included.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Part {
    pub first: u64,
    pub last: u64,
}

impl Part {
    fn len(self) -> Option<u64> {
        self.last.checked_sub(self.first)?.checked_add(1)
    }
}

#[derive(Debug, Clone)]
pub struct Ask {
    pub url: Url,
    pub part: Option<Part>,
    /// Version of the object that an earlier answer has told.
    pub version: Option<String>,
    /// Upper limit of the body, reserved before the request.
    pub limit: u64,
    pub purpose: Purpose,
}

/// Question to a server that takes no other than in a body.
#[derive(Debug, Clone)]
pub struct Form {
    pub json: Bytes,
    pub headers: &'static [(&'static str, &'static str)],
}

#[derive(Debug)]
pub struct Answer {
    pub body: Bytes,
    /// Size of the whole object, when the server tells it.
    pub object_bytes: Option<u64>,
    /// Strong ETag, the same bytes always have the same one.
    pub version: Option<String>,
}

enum Transport {
    Tls(TlsConnector),
    /// The emulator of the tests.
    #[cfg(test)]
    Plain,
}

/// The only way to external sources.
pub struct Downloader {
    transport: Transport,
    /// Trusted time only.
    now: Box<dyn Fn() -> Option<UtcInstant> + Send + Sync>,
    traffic: Mutex<Traffic>,
    /// Downloads of all providers together.
    in_flight: Semaphore,
    /// Connections whose last answer has been read to its end.
    idle: Mutex<Vec<Connection>>,
    all: Pace,
    nwp: Pace,
    pauses: [Duration; 3],
    timeout: Duration,
}

impl Downloader {
    /// Trusts the certificates of the system.
    pub fn new(
        traffic: Traffic,
        all_bps: u32,
        nwp_bps: u32,
        now: impl Fn() -> Option<UtcInstant> + Send + Sync + 'static,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let mut roots = RootCertStore::empty();
        roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
        if roots.is_empty() {
            return Err("no trusted certificates in the system".into());
        }
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let tls = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&version::TLS13])?
            .with_root_certificates(roots)
            .with_no_client_auth();
        let transport = Transport::Tls(TlsConnector::from(Arc::new(tls)));
        Ok(Self::over(transport, traffic, all_bps, nwp_bps, now))
    }

    /// For the emulators of the tests, without encryption and with short pauses.
    #[cfg(test)]
    pub fn plain(
        traffic: Traffic,
        bps: u32,
        now: impl Fn() -> Option<UtcInstant> + Send + Sync + 'static,
    ) -> Self {
        Self {
            pauses: [Duration::from_millis(20); 3],
            timeout: Duration::from_millis(500),
            ..Self::over(Transport::Plain, traffic, bps, bps, now)
        }
    }

    fn over(
        transport: Transport,
        traffic: Traffic,
        all_bps: u32,
        nwp_bps: u32,
        now: impl Fn() -> Option<UtcInstant> + Send + Sync + 'static,
    ) -> Self {
        Self {
            transport,
            now: Box::new(now),
            traffic: Mutex::new(traffic),
            in_flight: Semaphore::new(PARALLEL),
            idle: Mutex::default(),
            all: Pace::new(all_bps),
            nwp: Pace::new(nwp_bps),
            pauses: PAUSES,
            timeout: TIMEOUT,
        }
    }

    pub fn traffic(&self) -> MutexGuard<'_, Traffic> {
        lock(&self.traffic)
    }

    /// One poll for an object, with its repeated attempts.
    pub async fn get(&self, provider: &Provider, ask: &Ask) -> Result<Answer, Failed> {
        self.poll(provider, ask, None).await
    }

    /// Like `get`. The question must change nothing at the server, it is repeated as well.
    pub async fn post(
        &self,
        provider: &Provider,
        ask: &Ask,
        form: &Form,
    ) -> Result<Answer, Failed> {
        self.poll(provider, ask, Some(form)).await
    }

    async fn poll(
        &self,
        provider: &Provider,
        ask: &Ask,
        form: Option<&Form>,
    ) -> Result<Answer, Failed> {
        let mut attempt = 1;
        let mut previous = None;
        loop {
            let purpose = if attempt == 1 {
                ask.purpose
            } else {
                Purpose::Service
            };
            let error = match self.attempt(provider, ask, form, purpose).await {
                Ok(answer) => return Ok(answer),
                Err(error) => error,
            };
            let trouble = error.trouble();
            let next = retry::next(trouble, attempt, self.pauses, random());
            if let (Trouble::Limited(_), Next::Again(pause) | Next::Poll(pause)) = (trouble, next) {
                provider.pause(pause);
            }
            let poll_after = match next {
                Next::Again(pause) if attempt < ATTEMPTS => {
                    previous = Some(error);
                    time::sleep(pause).await;
                    attempt += 1;
                    continue;
                }
                Next::Again(pause) | Next::Poll(pause) => Some(pause),
                Next::Stop => None,
            };
            // A repeat that was not even sent does not explain the failure.
            let (error, attempts) = match (previous, trouble) {
                (Some(previous), Trouble::Later(_)) => (previous, attempt - 1),
                _ => (error, attempt),
            };
            return Err(Failed {
                error,
                attempts,
                poll_after,
            });
        }
    }

    async fn attempt(
        &self,
        provider: &Provider,
        ask: &Ask,
        form: Option<&Form>,
        purpose: Purpose,
    ) -> Result<Answer, DownloadError> {
        let host = ask
            .url
            .host_str()
            .ok_or(DownloadError::Request("no host"))?;
        let limit = match ask.part {
            Some(part) => match part.len() {
                Some(bytes) if bytes <= ask.limit => bytes,
                _ => return Err(DownloadError::Request("wrong part")),
            },
            None => ask.limit,
        };
        // Nobody closes the semaphore.
        let _permit = provider.in_flight.acquire().await;
        provider.turn(self.pauses[2] * 2).await?;
        // Taken last: a provider on a pause must not hold the others.
        let _place = self.in_flight.acquire().await;
        let now = (self.now)().ok_or(DownloadError::Clock)?;
        let lease = {
            let mut traffic = self.traffic();
            // Another request may have been refused while this one waited.
            if let Some(refusal) = traffic.refusal(host)? {
                return Err(DownloadError::Refused(refusal.status));
            }
            let bytes = limit
                .checked_add(UNREAD_BYTES + PART_BYTES as u64)
                .ok_or(DownloadError::Request("too much"))?;
            traffic.reserve(now, &provider.name, provider.channel, purpose, bytes)?
        };
        let mut charge = Charge {
            downloader: self,
            lease,
            received: 0,
            unread: 0,
            is_settled: false,
        };
        let result = time::timeout(
            LONGEST,
            self.transfer(provider, ask, form, limit, &mut charge),
        )
        .await
        .unwrap_or(Err(DownloadError::Timeout));
        // What is not written now is written before the next reserve, or that one fails.
        let _ = charge.settle();
        if !provider.rest.is_zero() {
            provider.pause(provider.rest);
        }
        if let Err(DownloadError::Refused(status)) = &result {
            self.traffic().refuse(host, *status, now)?;
        }
        result
    }

    async fn transfer(
        &self,
        provider: &Provider,
        ask: &Ask,
        form: Option<&Form>,
        limit: u64,
        charge: &mut Charge<'_>,
    ) -> Result<Answer, DownloadError> {
        let (answer, mut connection) = loop {
            let idle = self.idle(&ask.url);
            let is_used = idle.is_some();
            let mut connection = match idle {
                Some(connection) => connection,
                None => self.open(&ask.url).await?,
            };
            match self.send(ask, form, &mut connection, charge).await {
                // The server may close a quiet connection at any moment, a new one tells
                // whether something is really wrong.
                Err(DownloadError::Http(_)) if is_used => {}
                answer => break (answer?, connection),
            }
        };
        let expected = answer.body().size_hint().exact();
        charge.unread = UNREAD_BYTES.min(expected.unwrap_or(u64::MAX));
        let object_bytes = check_head(ask, &answer, limit)?;
        let version = strong_etag(answer.headers());
        if ask.version.is_some() && version.is_some() && version != ask.version {
            return Err(DownloadError::Changed);
        }
        let mut incoming = answer.into_body();
        let mut body = Vec::new();
        while let Some(frame) = self.in_time(incoming.frame()).await? {
            let Ok(data) = frame?.into_data() else {
                continue;
            };
            charge.received += data.len() as u64;
            if let Some(expected) = expected {
                charge.unread = UNREAD_BYTES.min(expected.saturating_sub(charge.received));
            }
            if charge.received > limit {
                return Err(DownloadError::TooLarge(limit));
            }
            body.extend_from_slice(&data);
            self.all.pass(data.len()).await;
            if provider.channel == Channel::Nwp {
                self.nwp.pass(data.len()).await;
            }
        }
        charge.unread = 0;
        let expected = ask.part.and_then(Part::len).or(expected);
        match expected {
            Some(expected) if expected != charge.received => Err(DownloadError::Short {
                received: charge.received,
                expected,
            }),
            _ => {
                // Any other end closes the connection, whatever is still on the way.
                connection.used_at = Instant::now();
                lock(&self.idle).push(connection);
                Ok(Answer {
                    body: body.into(),
                    object_bytes,
                    version,
                })
            }
        }
    }

    /// Takes a connection to the same server that nobody uses. After a long silence the
    /// other side may have forgotten it without a word.
    fn idle(&self, url: &Url) -> Option<Connection> {
        let mut idle = lock(&self.idle);
        idle.retain(|one| !one.sender.is_closed() && one.used_at.elapsed() < self.timeout);
        let origin = url.origin();
        let place = idle.iter().rposition(|one| one.origin == origin)?;
        Some(idle.swap_remove(place))
    }

    async fn open(&self, url: &Url) -> Result<Connection, DownloadError> {
        match &self.transport {
            Transport::Tls(tls) => {
                if url.scheme() != "https" {
                    return Err(DownloadError::Request("not https"));
                }
                let host = url.host_str().unwrap_or_default().to_owned();
                let name =
                    ServerName::try_from(host).map_err(|_| DownloadError::Request("wrong host"))?;
                let connect = async { tls.connect(name, self.connect(url).await?).await };
                let stream = self.in_time(connect).await?;
                Connection::over(url, stream.map_err(DownloadError::Connect)?).await
            }
            #[cfg(test)]
            Transport::Plain => {
                let stream = self.in_time(self.connect(url)).await?;
                Connection::over(url, stream.map_err(DownloadError::Connect)?).await
            }
        }
    }

    async fn connect(&self, url: &Url) -> std::io::Result<TcpStream> {
        let host = url.host_str().ok_or(ErrorKind::InvalidInput)?;
        let port = url.port_or_known_default().ok_or(ErrorKind::InvalidInput)?;
        let mut last = ErrorKind::NotFound.into();
        for address in tokio::net::lookup_host((host, port)).await? {
            let socket = if address.is_ipv4() {
                TcpSocket::new_v4()?
            } else {
                TcpSocket::new_v6()?
            };
            socket.set_recv_buffer_size(SOCKET_BYTES)?;
            match socket.connect(address).await {
                Ok(stream) => return Ok(stream),
                Err(error) => last = error,
            }
        }
        Err(last)
    }

    async fn send(
        &self,
        ask: &Ask,
        form: Option<&Form>,
        connection: &mut Connection,
        charge: &mut Charge<'_>,
    ) -> Result<Response<Incoming>, DownloadError> {
        let url = &ask.url;
        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let host = url.host_str().unwrap_or_default();
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        let mut request = match form {
            Some(_) => Request::post(target),
            None => Request::get(target),
        };
        request = request
            .header(HOST, authority)
            .header(USER_AGENT, AGENT)
            .header(ACCEPT_ENCODING, "identity");
        if let Some(Part { first, last }) = ask.part {
            request = request.header(RANGE, format!("bytes={first}-{last}"));
        }
        if let Some(version) = &ask.version {
            request = request.header(IF_MATCH, version);
        }
        if let Some(form) = form {
            request = request.header(CONTENT_TYPE, "application/json");
            for (name, value) in form.headers {
                request = request.header(*name, *value);
            }
        }
        // The length of a body is told by itself, an empty one adds no header.
        let request = request
            .body(Full::new(
                form.map(|form| form.json.clone()).unwrap_or_default(),
            ))
            .map_err(|_| DownloadError::Request("wrong address"))?;
        charge.unread = UNREAD_BYTES;
        let sender = &mut connection.sender;
        let answer = async {
            sender.ready().await?;
            sender.send_request(request).await
        };
        Ok(self.in_time(answer).await??)
    }

    async fn in_time<T>(&self, work: impl Future<Output = T>) -> Result<T, DownloadError> {
        time::timeout(self.timeout, work)
            .await
            .map_err(|_| DownloadError::Timeout)
    }
}

/// Closed when it is dropped.
struct Connection {
    origin: Origin,
    sender: SendRequest<Full<Bytes>>,
    used_at: Instant,
    task: JoinHandle<()>,
}

impl Connection {
    async fn over(
        url: &Url,
        stream: impl AsyncRead + AsyncWrite + Unpin + Send + 'static,
    ) -> Result<Self, DownloadError> {
        let (sender, connection) = http1::Builder::new()
            .max_buf_size(PART_BYTES)
            .handshake(TokioIo::new(stream))
            .await?;
        let task = tokio::spawn(async {
            let _ = connection.await;
        });
        Ok(Self {
            origin: url.origin(),
            sender,
            used_at: Instant::now(),
            task,
        })
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Charges what has come, also when the download is dropped in the middle.
struct Charge<'a> {
    downloader: &'a Downloader,
    lease: Lease,
    received: u64,
    /// More bytes than those received may have come already.
    unread: u64,
    is_settled: bool,
}

impl Charge<'_> {
    fn settle(&mut self) -> Result<(), TrafficError> {
        self.is_settled = true;
        let spent = self.received.saturating_add(self.unread);
        let now = (self.downloader.now)();
        self.downloader.traffic().settle(&self.lease, now, spent)
    }
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        if !self.is_settled {
            let _ = self.settle();
        }
    }
}

/// Checks the answer before its body is read. Returns the size of the whole object.
fn check_head(
    ask: &Ask,
    answer: &Response<Incoming>,
    limit: u64,
) -> Result<Option<u64>, DownloadError> {
    let headers = answer.headers();
    let status = answer.status();
    match (status, ask.part) {
        (StatusCode::PARTIAL_CONTENT, Some(_)) | (StatusCode::OK, None) => {}
        (StatusCode::OK, Some(_)) => return Err(DownloadError::WholeObject),
        (StatusCode::NOT_FOUND, _) => return Err(DownloadError::Missing),
        (StatusCode::PRECONDITION_FAILED | StatusCode::RANGE_NOT_SATISFIABLE, _) => {
            return Err(DownloadError::Changed);
        }
        (StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN, _) => {
            return Err(DownloadError::Refused(status.as_u16()));
        }
        (StatusCode::TOO_MANY_REQUESTS, _) => {
            return Err(DownloadError::Limited(retry_after(headers)));
        }
        _ if status.is_server_error() => {
            return Err(DownloadError::Server {
                status: status.as_u16(),
                retry_after: retry_after(headers),
            });
        }
        _ => return Err(DownloadError::Status(status.as_u16())),
    }
    if headers
        .get(CONTENT_ENCODING)
        .is_some_and(|value| value != "identity")
    {
        return Err(DownloadError::Header("encoding"));
    }
    let range = headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok());
    if let (Some(part), Some(range)) = (ask.part, range)
        && is_cut(range, part)
    {
        return Err(DownloadError::Changed);
    }
    let length = headers
        .get(CONTENT_LENGTH)
        .map(|value| {
            value
                .to_str()
                .ok()
                .and_then(|text| text.parse::<u64>().ok())
        })
        .map(|length| length.ok_or(DownloadError::Header("length")))
        .transpose()?;
    if length.is_some_and(|length| length > limit) {
        return Err(DownloadError::TooLarge(limit));
    }
    let Some(part) = ask.part else {
        return Ok(length);
    };
    if length.is_some() && length != part.len() {
        return Err(DownloadError::Header("length"));
    }
    range
        .and_then(|range| object_size(range, part))
        .ok_or(DownloadError::Header("range"))
}

/// First and last byte and the size of the object, if the server knows it.
fn content_range(text: &str) -> Option<(u64, u64, Option<u64>)> {
    let (bytes, size) = text.strip_prefix("bytes ")?.split_once('/')?;
    let (first, last) = bytes.split_once('-')?;
    let size = match size {
        "*" => None,
        size => Some(size.parse().ok()?),
    };
    Some((first.parse().ok()?, last.parse().ok()?, size))
}

/// Whether the object now ends before the end of the part.
fn is_cut(range: &str, part: Part) -> bool {
    matches!(content_range(range), Some((first, last, Some(size)))
        if first == part.first && last < part.last && last.checked_add(1) == Some(size))
}

/// Size of the object, the outer option is empty when it is not the asked part.
fn object_size(range: &str, part: Part) -> Option<Option<u64>> {
    let (first, last, size) = content_range(range)?;
    let is_asked = (first, last) == (part.first, part.last);
    (is_asked && size.is_none_or(|size| size > last)).then_some(size)
}

/// A weak one promises only a similar meaning, not the same bytes. ECMWF sends its tags
/// without quotes and wants them back as they are.
fn strong_etag(headers: &HeaderMap) -> Option<String> {
    let etag = headers.get(ETAG)?.to_str().ok()?;
    (!etag.is_empty() && !etag.starts_with("W/")).then(|| etag.to_owned())
}

/// Only seconds. A date would need the clock of the server.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let seconds = headers
        .get(RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim()
        .parse()
        .ok()?;
    Some(Duration::from_secs(seconds).min(LONGEST_PAUSE))
}

/// How long an object that is not there yet is left alone.
pub fn poll_pause() -> Duration {
    retry::spread(retry::POLL_AFTER_MISS, random())
}

fn random() -> f64 {
    let random = RandomState::new().build_hasher().finish();
    (random % 1000) as f64 / 1000.0
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every change is a single assignment or a transaction.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests;
