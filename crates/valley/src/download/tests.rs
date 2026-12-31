#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;

use ala::store::{Limits, Share};

use super::retry::next;
use super::*;

const NOW: i64 = 1_800_000_000;
const FAST: u32 = 80_000_000;
const LIMITS: Limits = Limits {
    all: 10_000_000,
    nwp: 5_000_000,
    service: 1_000_000,
};

struct Dir(PathBuf);

impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("valley-get-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn now() -> Option<UtcInstant> {
    UtcInstant::from_unix(NOW, 0).ok()
}

fn downloader(dir: &Dir) -> Downloader {
    let traffic = Traffic::open(&dir.0, LIMITS, now().unwrap()).unwrap();
    let mut downloader = Downloader::over(Transport::Plain, traffic, FAST, FAST, now);
    downloader.pauses = [Duration::from_millis(20); 3];
    downloader.timeout = Duration::from_millis(500);
    downloader
}

fn provider() -> Provider {
    Provider::new("gfs", Channel::Nwp, 4, 1000)
}

/// Gives one prepared answer to every connection and tells the requests.
fn serve(answers: Vec<Vec<u8>>) -> (Url, mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (requests, received) = mpsc::channel();
    thread::spawn(move || {
        for answer in answers {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0];
            while !request.ends_with(b"\r\n\r\n") {
                if socket.read(&mut byte).unwrap() == 0 {
                    break;
                }
                request.push(byte[0]);
            }
            requests.send(String::from_utf8(request).unwrap()).unwrap();
            // The client may leave in the middle of a body.
            let _ = socket.write_all(&answer);
            if answer.is_empty() {
                thread::sleep(Duration::from_secs(1));
            }
        }
    });
    let url = format!("http://127.0.0.1:{port}/a.grib2?run=00");
    (Url::parse(&url).unwrap(), received)
}

fn answer(status: &str, headers: &str, body: &[u8]) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{headers}\r\n",
        body.len()
    );
    [head.as_bytes(), body].concat()
}

fn part(range: &str, body: &[u8]) -> Vec<u8> {
    answer(
        "206 Partial Content",
        &format!("Content-Range: {range}\r\n"),
        body,
    )
}

fn whole(url: Url) -> Ask {
    Ask {
        url,
        part: None,
        version: None,
        limit: 1000,
        purpose: Purpose::Data,
    }
}

fn ranged(url: Url) -> Ask {
    let part = Some(Part { first: 4, last: 7 });
    Ask { part, ..whole(url) }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build();
    runtime.unwrap().block_on(work)
}

fn spent(downloader: &Downloader) -> u64 {
    let nwp = downloader.traffic().usage(now().unwrap()).unwrap().nwp;
    let Share { spent, reserved } = nwp;
    assert_eq!(reserved, 0, "every reserve is settled");
    spent
}

#[test]
fn part_of_an_object_is_asked_and_charged() {
    let dir = Dir::new("part");
    let downloader = downloader(&dir);
    let (url, requests) = serve(vec![part("bytes 4-7/20", b"GRIB")]);
    let answer = block_on(downloader.get(&provider(), &ranged(url))).unwrap();
    assert_eq!(&answer.body[..], b"GRIB");
    assert_eq!(answer.object_bytes, Some(20));
    assert_eq!(spent(&downloader), 4);
    let request = requests.recv().unwrap().to_lowercase();
    assert!(request.starts_with("get /a.grib2?run=00 http/1.1\r\n"));
    assert!(request.contains("range: bytes=4-7\r\n"));
    assert!(request.contains("accept-encoding: identity\r\n"));
}

#[test]
fn changed_object_is_not_used() {
    let dir = Dir::new("changed");
    let downloader = downloader(&dir);
    let tagged = |tag: &str| {
        let headers = format!("Content-Range: bytes 4-7/20\r\nETag: {tag}\r\n");
        answer("206 Partial Content", &headers, b"GRIB")
    };
    let (url, requests) = serve(vec![
        tagged("\"one\""),
        tagged("\"one\""),
        tagged("\"two\""),
        answer("412 Precondition Failed", "", b""),
        answer("416 Range Not Satisfiable", "", b""),
        // The object has become shorter.
        part("bytes 4-5/6", b"GR"),
        tagged("W/\"one\""),
    ]);
    let provider = provider();
    let mut ask = ranged(url);
    let get = |ask: &Ask| block_on(downloader.get(&provider, ask));
    ask.version = get(&ask).unwrap().version;
    assert_eq!(ask.version.as_deref(), Some("\"one\""));
    assert!(get(&ask).is_ok());
    for _ in 0..4 {
        let failed = get(&ask).unwrap_err();
        assert!(matches!(failed.error, DownloadError::Changed));
        assert_eq!((failed.attempts, failed.poll_after), (1, None));
    }
    // A weak tag proves nothing.
    assert_eq!(get(&ask).unwrap().version, None);
    let asked: Vec<_> = requests
        .iter()
        .map(|text| text.contains("\"one\""))
        .collect();
    assert_eq!(asked, [false, true, true, true, true, true, true]);
}

#[test]
fn whole_object_instead_of_a_part_is_not_read() {
    let dir = Dir::new("whole");
    let downloader = downloader(&dir);
    let world = vec![0; 4_000_000];
    let (url, requests) = serve(vec![answer("200 OK", "", &world)]);
    let failed = block_on(downloader.get(&provider(), &ranged(url))).unwrap_err();
    assert!(matches!(failed.error, DownloadError::WholeObject));
    assert_eq!((failed.attempts, failed.poll_after), (1, None));
    assert_eq!(requests.iter().count(), 1);
    // What the buffers may hold is charged, the world is not.
    assert_eq!(spent(&downloader), UNREAD_BYTES);
}

#[test]
fn wrong_parts_are_refused() {
    for (name, bad) in [
        ("shifted", part("bytes 5-8/20", b"GRIB")),
        ("short", part("bytes 4-7/20", b"GRI")),
        ("cut", part("bytes 4-5/20", b"GR")),
        ("size", part("bytes 4-7/7", b"GRIB")),
        ("absent", answer("206 Partial Content", "", b"GRIB")),
        (
            "packed",
            answer(
                "206 Partial Content",
                "Content-Range: bytes 4-7/20\r\nContent-Encoding: gzip\r\n",
                b"GRIB",
            ),
        ),
    ] {
        let dir = Dir::new(name);
        let downloader = downloader(&dir);
        let (url, _requests) = serve(vec![bad]);
        let failed = block_on(downloader.get(&provider(), &ranged(url))).unwrap_err();
        assert!(matches!(failed.error, DownloadError::Header(_)), "{name}");
    }
    assert_eq!(
        object_size("bytes 4-7/*", Part { first: 4, last: 7 }),
        Some(None)
    );
}

#[test]
fn body_stops_at_its_limit() {
    let dir = Dir::new("limit");
    let downloader = downloader(&dir);
    // Without a length only the received bytes tell the size.
    let mut endless = b"HTTP/1.1 200 OK\r\n\r\n".to_vec();
    endless.extend(vec![0; 3_000_000]);
    let (url, _requests) = serve(vec![endless, answer("200 OK", "", &[0; 1001])]);
    for _ in 0..2 {
        let failed = block_on(downloader.get(&provider(), &whole(url.clone()))).unwrap_err();
        assert!(matches!(failed.error, DownloadError::TooLarge(1000)));
        assert_eq!(failed.poll_after, None);
    }
    assert!(spent(&downloader) <= UNREAD_BYTES + 2 * PART_BYTES as u64 + 1001);
}

#[test]
fn broken_answers_are_repeated_and_charged() {
    let dir = Dir::new("repeat");
    let downloader = downloader(&dir);
    let cut = b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nGRI".to_vec();
    let (url, requests) = serve(vec![
        answer("503 Slow Down", "", b"later"),
        cut,
        Vec::new(),
        answer("200 OK", "", b"GRIB"),
    ]);
    let got = block_on(downloader.get(&provider(), &whole(url))).unwrap();
    assert_eq!(&got.body[..], b"GRIB");
    assert_eq!(requests.iter().count(), 4);
    // Two short bodies of 5 and 10 bytes, a silent server and the good answer.
    assert_eq!(spent(&downloader), 5 + 10 + UNREAD_BYTES + 4);
}

#[test]
fn poll_ends_after_four_attempts() {
    let dir = Dir::new("four");
    let downloader = downloader(&dir);
    let broken = answer("502 Bad Gateway", "", b"");
    let (url, requests) = serve(vec![broken; 5]);
    let failed = block_on(downloader.get(&provider(), &whole(url))).unwrap_err();
    assert!(matches!(
        failed.error,
        DownloadError::Server { status: 502, .. }
    ));
    assert_eq!(failed.attempts, 4);
    assert!(failed.poll_after.unwrap() >= Duration::from_secs(810));
    assert_eq!(requests.try_iter().count(), 4);
}

#[test]
fn missing_object_waits_for_the_next_poll() {
    let dir = Dir::new("missing");
    let downloader = downloader(&dir);
    let (url, _requests) = serve(vec![answer("404 Not Found", "", b"")]);
    let failed = block_on(downloader.get(&provider(), &whole(url))).unwrap_err();
    assert!(matches!(failed.error, DownloadError::Missing));
    assert_eq!(failed.attempts, 1);
    let poll = failed.poll_after.unwrap().as_secs();
    assert!((810..=990).contains(&poll));
}

#[test]
fn limit_of_requests_stops_the_whole_provider() {
    let dir = Dir::new("limited");
    let mut downloader = downloader(&dir);
    downloader.pauses[2] = Duration::from_secs(2);
    let busy = answer("429 Too Many Requests", "Retry-After: 1\r\n", b"");
    let (url, _requests) = serve(vec![busy, answer("200 OK", "", b"one")]);
    let (other, _others) = serve(vec![answer("200 OK", "", b"two")]);
    let provider = provider();
    let start = Instant::now();
    let (one, two) = block_on(async {
        let (first, second) = (whole(url), whole(other));
        tokio::join!(downloader.get(&provider, &first), async {
            time::sleep(Duration::from_millis(200)).await;
            let two = downloader.get(&provider, &second).await;
            assert!(start.elapsed() >= Duration::from_secs(1));
            two
        })
    });
    assert_eq!(&one.unwrap().body[..], b"one");
    assert_eq!(&two.unwrap().body[..], b"two");
}

#[test]
fn nobody_waits_through_a_long_pause() {
    let dir = Dir::new("long");
    let downloader = downloader(&dir);
    let busy = answer("429 Too Many Requests", "Retry-After: 4000\r\n", b"");
    let (url, requests) = serve(vec![busy, answer("200 OK", "", b"one")]);
    let provider = provider();
    let get = || block_on(downloader.get(&provider, &whole(url.clone()))).unwrap_err();
    assert!(matches!(get().error, DownloadError::Limited(Some(_))));
    // Asking during the pause does not make it longer.
    let end = *lock(&provider.next_start);
    for _ in 0..3 {
        let failed = get();
        assert!(matches!(failed.error, DownloadError::Paused(_)));
        assert!(failed.poll_after.unwrap() > Duration::from_secs(3990));
    }
    assert_eq!(*lock(&provider.next_start), end);
    assert_eq!(requests.try_iter().count(), 1);
}

#[test]
fn refused_host_is_not_asked_again() {
    let dir = Dir::new("refused");
    let downloader = downloader(&dir);
    let (url, requests) = serve(vec![
        answer("403 Forbidden", "", b""),
        answer("200 OK", "", b"GRIB"),
    ]);
    let provider = provider();
    for _ in 0..2 {
        let failed = block_on(downloader.get(&provider, &whole(url.clone()))).unwrap_err();
        assert!(matches!(failed.error, DownloadError::Refused(403)));
        assert_eq!((failed.attempts, failed.poll_after), (1, None));
    }
    assert_eq!(requests.try_iter().count(), 1);
    // A mirror of the same provider works.
    let mirror = Url::parse(&url.as_str().replace("127.0.0.1", "localhost")).unwrap();
    assert!(block_on(downloader.get(&provider, &whole(mirror))).is_ok());
}

#[test]
fn nothing_is_asked_without_budget_or_time() {
    let dir = Dir::new("budget");
    let mut downloader = downloader(&dir);
    let (url, requests) = serve(vec![answer("200 OK", "", b"GRIB")]);
    let mut ask = whole(url);
    ask.limit = LIMITS.nwp - LIMITS.service;
    let failed = block_on(downloader.get(&provider(), &ask)).unwrap_err();
    let error = failed.error;
    assert!(matches!(
        error,
        DownloadError::Traffic(TrafficError::Exhausted { .. })
    ));
    ask.limit = 1000;
    downloader.now = Box::new(|| None);
    let failed = block_on(downloader.get(&provider(), &ask)).unwrap_err();
    assert!(matches!(failed.error, DownloadError::Clock));
    assert_eq!(requests.try_iter().count(), 0);
}

#[test]
fn dropped_download_is_charged() {
    let dir = Dir::new("dropped");
    let mut downloader = downloader(&dir);
    downloader.timeout = Duration::from_secs(30);
    let (url, _requests) = serve(vec![Vec::new()]);
    block_on(async {
        let (provider, ask) = (provider(), whole(url));
        let get = downloader.get(&provider, &ask);
        assert!(
            time::timeout(Duration::from_millis(200), get)
                .await
                .is_err()
        );
    });
    assert_eq!(spent(&downloader), UNREAD_BYTES);
}

#[test]
fn requests_start_and_flow_slowly() {
    let dir = Dir::new("slow");
    let mut downloader = downloader(&dir);
    downloader.pauses[2] = Duration::from_secs(1);
    let body = [0; 1000];
    let (url, _requests) = serve(vec![answer("200 OK", "", &body); 3]);
    let provider = Provider::new("dwd", Channel::Nwp, 1, 5);
    let start = Instant::now();
    block_on(async {
        for _ in 0..3 {
            downloader
                .get(&provider, &whole(url.clone()))
                .await
                .unwrap();
        }
    });
    // Three starts have two periods of 200 ms between them.
    assert!(start.elapsed() >= Duration::from_millis(400));

    let (url, _requests) = serve(vec![answer("200 OK", "", &vec![0; 200_000])]);
    let ask = Ask {
        limit: 200_000,
        ..whole(url)
    };
    downloader.nwp = Pace::new(1_600_000);
    let start = Instant::now();
    block_on(downloader.get(&provider, &ask)).unwrap();
    // A second for the whole body, but for its last part.
    assert!(start.elapsed() >= Duration::from_millis(600));
}

#[test]
fn only_https_is_allowed_outside_of_tests() {
    let dir = Dir::new("https");
    let traffic = Traffic::open(&dir.0, LIMITS, now().unwrap()).unwrap();
    let downloader = Downloader::new(traffic, FAST, FAST, now).unwrap();
    let url = Url::parse("http://127.0.0.1:9/a").unwrap();
    let failed = block_on(downloader.get(&provider(), &whole(url))).unwrap_err();
    assert!(matches!(failed.error, DownloadError::Request("not https")));
}

#[test]
fn pauses_follow_the_plan() {
    let seconds = Duration::from_secs;
    let broken = |attempt, random| next(Trouble::Broken(None), attempt, PAUSES, random);
    assert_eq!(broken(1, 0.5), Next::Again(seconds(15)));
    assert_eq!(broken(2, 0.0), Next::Again(seconds(54)));
    assert_eq!(broken(3, 1.0), Next::Again(seconds(198)));
    assert_eq!(broken(4, 0.5), Next::Poll(seconds(900)));
    let limited = |wait| next(Trouble::Limited(Some(seconds(wait))), 1, PAUSES, 0.5);
    assert_eq!(limited(5), Next::Again(seconds(15)));
    assert_eq!(limited(100), Next::Again(seconds(100)));
    assert_eq!(limited(400), Next::Poll(seconds(900)));
    assert_eq!(limited(4000), Next::Poll(seconds(4000)));
    assert_eq!(next(Trouble::Final, 1, PAUSES, 0.5), Next::Stop);
}

#[test]
fn real_messages_come_as_parts() {
    let fixtures = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../doc/ala-archa-rust-spec-v1.0/nwp/fixtures"
    );
    let expected = fs::read(format!("{fixtures}/expected.json")).unwrap();
    let expected: Vec<serde_json::Value> = serde_json::from_slice(&expected).unwrap();
    assert_eq!(expected.len(), 7);
    let dir = Dir::new("real");
    let downloader = downloader(&dir);
    let mut received = 0;
    for one in &expected {
        let message = fs::read(format!("{fixtures}/{}", one["file"].as_str().unwrap())).unwrap();
        let bytes = message.len() as u64;
        let first = one["offset"].as_u64().unwrap();
        let last = first + bytes - 1;
        let range = format!("bytes {first}-{last}/2000000000");
        let (url, _requests) = serve(vec![part(&range, &message)]);
        let ask = Ask {
            part: Some(Part { first, last }),
            limit: bytes,
            ..whole(url)
        };
        let answer = block_on(downloader.get(&provider(), &ask)).unwrap();
        assert_eq!(crate::nwp::read_message(&answer.body).unwrap().len(), 1);
        received += bytes;
    }
    assert_eq!(spent(&downloader), received);
}

#[test]
fn repeated_request_may_use_the_service_part() {
    let dir = Dir::new("service");
    let downloader = downloader(&dir);
    let (url, _requests) = serve(vec![
        // Its bytes are taken from the data.
        answer("502 Bad Gateway", "", &[0; 1000]),
        answer("200 OK", "", b"GRIB"),
    ]);
    let limit = LIMITS.nwp - LIMITS.service - UNREAD_BYTES - PART_BYTES as u64;
    let ask = Ask {
        limit,
        ..whole(url)
    };
    assert!(block_on(downloader.get(&provider(), &ask)).is_ok());
}

#[test]
fn first_failure_is_told_when_the_budget_ends() {
    let dir = Dir::new("ends");
    let downloader = downloader(&dir);
    let (url, _requests) = serve(vec![answer("502 Bad Gateway", "", &[0; 1000])]);
    let limit = LIMITS.nwp - LIMITS.service - UNREAD_BYTES - PART_BYTES as u64;
    let taken = downloader.traffic().reserve(
        now().unwrap(),
        "gfs",
        Channel::Nwp,
        Purpose::Service,
        LIMITS.service,
    );
    let ask = Ask {
        limit,
        ..whole(url)
    };
    let failed = block_on(downloader.get(&provider(), &ask)).unwrap_err();
    assert!(taken.is_ok());
    assert!(matches!(
        failed.error,
        DownloadError::Server { status: 502, .. }
    ));
    assert_eq!(failed.attempts, 1);
    assert!(failed.poll_after.is_some());
}

#[test]
fn tags_are_taken_as_they_are() {
    let tag = |text: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(ETAG, text.parse().unwrap());
        strong_etag(&headers)
    };
    assert_eq!(tag("\"a-1\"").as_deref(), Some("\"a-1\""));
    // As ECMWF sends them.
    assert_eq!(tag("00000000-0a36").as_deref(), Some("00000000-0a36"));
    assert_eq!(tag("W/\"a\""), None);
}

#[test]
fn pause_has_an_upper_limit() {
    let mut headers = HeaderMap::new();
    headers.insert(RETRY_AFTER, u64::MAX.to_string().parse().unwrap());
    assert_eq!(retry_after(&headers), Some(LONGEST_PAUSE));
}

#[test]
fn all_providers_share_the_places() {
    let dir = Dir::new("places");
    let downloader = downloader(&dir);
    let _all = downloader
        .in_flight
        .try_acquire_many(PARALLEL as u32)
        .unwrap();
    let (url, requests) = serve(vec![answer("200 OK", "", b"GRIB")]);
    block_on(async {
        let (provider, ask) = (provider(), whole(url));
        let get = downloader.get(&provider, &ask);
        assert!(
            time::timeout(Duration::from_millis(200), get)
                .await
                .is_err()
        );
    });
    assert_eq!(requests.try_iter().count(), 0);
}
