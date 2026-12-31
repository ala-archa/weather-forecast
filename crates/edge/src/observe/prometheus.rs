//! Client of the Prometheus server next to the station.

use std::io;
use std::time::Duration;

use hyper::body::Bytes;

use ala::config::LocalUrl;
use ala::domain::UtcSecond;

use super::fetch::{FetchError, Fetcher};

/// Fifteen minutes of all series take less than 100 kB.
const ANSWER_MAX_BYTES: usize = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug)]
pub struct Prometheus {
    url: LocalUrl,
    fetcher: Fetcher,
}

impl Prometheus {
    pub fn new(url: LocalUrl) -> io::Result<Self> {
        let fetcher = Fetcher::new(TIMEOUT)?;
        Ok(Self { url, fetcher })
    }

    /// Answers a question as of the given time. Without a step the samples come with
    /// their own times.
    pub fn ask(&self, question: &str, at: UtcSecond) -> Result<Bytes, FetchError> {
        let mut url = self.url.expose().clone();
        url.path_segments_mut()
            .map_err(|()| FetchError::Address)?
            .pop_if_empty()
            .extend(["api", "v1", "query"]);
        url.query_pairs_mut()
            .append_pair("query", question)
            .append_pair("time", &at.to_string());
        self.fetcher.get(&url, ANSWER_MAX_BYTES)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]

    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;
    use std::thread;

    use super::*;

    /// Asks a server that gives the prepared answer, returns its first line as well.
    fn ask(answer: String) -> (Result<Bytes, FetchError>, String) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/base/", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(stream.try_clone().unwrap()).lines();
            let first = lines.next().unwrap().unwrap();
            while !lines.next().unwrap().unwrap().is_empty() {}
            // The client may stop reading.
            let _ = stream.write_all(answer.as_bytes());
            first
        });
        let client = Prometheus::new(LocalUrl::parse(&url).unwrap()).unwrap();
        let result = client.ask("up[5m]", "2026-12-30T10:00:00Z".parse().unwrap());
        (result, server.join().unwrap())
    }

    #[test]
    fn answer_is_read_in_any_form() {
        let chunked = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                       3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n";
        let (body, line) = ask(chunked.to_owned());
        assert_eq!(body.unwrap(), "abcde");
        let expected = "GET /base/api/v1/query?query=up%5B5m%5D\
                        &time=2026-12-30T10%3A00%3A00Z HTTP/1.1";
        assert_eq!(line, expected);
    }

    #[test]
    fn bad_answers_are_refused() {
        let (refused, _) = ask("HTTP/1.1 422 X\r\nContent-Length: 0\r\n\r\n".to_owned());
        assert!(matches!(refused, Err(FetchError::Status(code)) if code == 422));
        let large = "x".repeat(ANSWER_MAX_BYTES + 1);
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", large.len());
        let (refused, _) = ask(head + &large);
        assert!(matches!(refused, Err(FetchError::Body(ANSWER_MAX_BYTES))));
        let (refused, _) = ask(String::new());
        assert!(matches!(refused, Err(FetchError::Http(_))), "{refused:?}");
    }
}
