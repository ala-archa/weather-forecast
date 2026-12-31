//! Requests to the servers inside the hut.

use std::io;
use std::time::Duration;

use http_body_util::{BodyExt, Empty, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1;
use hyper::header::HOST;
use hyper::{Request, StatusCode};
use hyper_util::rt::TokioIo;
use thiserror::Error;
use tokio::net::TcpStream;
use tokio::runtime::{self, Runtime};
use tokio::time;
use url::{Position, Url};

/// The address may be secret, so no message names it.
#[derive(Debug, Error)]
pub enum FetchError {
    #[error("no connection: {0}")]
    Connect(#[from] io::Error),
    #[error("connection is broken: {0}")]
    Http(#[from] hyper::Error),
    #[error("no answer in time")]
    Timeout,
    #[error("the answer has code {0}")]
    Status(StatusCode),
    #[error("the answer is broken or larger than {0} bytes")]
    Body(usize),
    #[error("the address cannot be used")]
    Address,
}

/// Belongs to one thread, so a silent server delays nobody else.
#[derive(Debug)]
pub struct Fetcher {
    timeout: Duration,
    runtime: Runtime,
}

impl Fetcher {
    pub fn new(timeout: Duration) -> io::Result<Self> {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        Ok(Self { timeout, runtime })
    }

    /// Reads a whole answer. Redirections are not followed.
    pub fn get(&self, url: &Url, max_bytes: usize) -> Result<Bytes, FetchError> {
        self.runtime.block_on(async {
            time::timeout(self.timeout, exchange(url, max_bytes))
                .await
                .unwrap_or(Err(FetchError::Timeout))
        })
    }
}

async fn exchange(url: &Url, max_bytes: usize) -> Result<Bytes, FetchError> {
    let host = url.host_str().ok_or(FetchError::Address)?;
    let port = url.port_or_known_default().ok_or(FetchError::Address)?;
    // Brackets of an IPv6 address belong only to the URL.
    let name = host.trim_start_matches('[').trim_end_matches(']');
    let stream = TcpStream::connect((name, port)).await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(stream)).await?;
    let request = Request::get(&url[Position::BeforePath..Position::AfterQuery])
        .header(HOST, format!("{host}:{port}"))
        .body(Empty::<Bytes>::new())
        .map_err(|_| FetchError::Address)?;
    let connection = tokio::spawn(connection);
    let answer = sender.send_request(request).await?;
    if answer.status() != StatusCode::OK {
        return Err(FetchError::Status(answer.status()));
    }
    let body = Limited::new(answer.into_body(), max_bytes).collect();
    let body = body.await.map_err(|_| FetchError::Body(max_bytes))?;
    connection.abort();
    Ok(body.to_bytes())
}
