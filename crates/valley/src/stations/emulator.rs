#![allow(clippy::unwrap_used)]

//! A network of stations on this machine and a valley server that polls it.

use std::fs;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use tokio::runtime;

use ala::domain::{Mode, UtcInstant, UtcSecond};
use ala::store::{KnownSeries, Limits, SnapshotStore, StationWindow, Stations, Traffic};

use super::{Network, Poller, Report};
use crate::download::Downloader;
use crate::nwp::Now;

pub fn second(unix: i64) -> UtcSecond {
    UtcSecond::from_unix(unix).unwrap()
}

/// Answers every request by a function and remembers what it was about.
pub struct Emulator<Q> {
    pub url: String,
    asked: Arc<Mutex<Vec<Q>>>,
}

impl<Q: Send + 'static> Emulator<Q> {
    /// `understand` takes the head and the body of a request.
    pub fn new(
        understand: fn(&str, &[u8]) -> Q,
        mut respond: impl FnMut(&Q) -> (u16, String) + Send + 'static,
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        thread::spawn(move || {
            while let Ok((mut socket, _)) = listener.accept() {
                let mut request = Vec::new();
                let mut byte = [0];
                while !request.ends_with(b"\r\n\r\n") {
                    socket.read_exact(&mut byte).unwrap();
                    request.push(byte[0]);
                }
                let head = String::from_utf8(request).unwrap();
                let lower = head.to_lowercase();
                let length = lower.split("content-length: ").nth(1);
                let length = length.map_or(0, |rest| rest.lines().next().unwrap().parse().unwrap());
                let mut body = vec![0; length];
                socket.read_exact(&mut body).unwrap();
                let one = understand(&head, &body);
                let (status, answer) = respond(&one);
                seen.lock().unwrap().push(one);
                let head = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\n\r\n",
                    answer.len()
                );
                let _ = socket.write_all(&[head.as_bytes(), answer.as_bytes()].concat());
            }
        });
        Self { url, asked }
    }

    /// Since the last call.
    pub fn asked(&self) -> Vec<Q> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }
}

struct Dir(PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub struct Valley<N> {
    dir: Dir,
    pub poller: Poller<N>,
    clock: Arc<AtomicI64>,
}

impl<N: Network> Valley<N> {
    pub fn new(name: &str, network: N) -> Self {
        let source = N::RULES.source;
        let name = format!("valley-{source}-{name}-{}", std::process::id());
        let dir = Dir(std::env::temp_dir().join(name));
        let _ = fs::remove_dir_all(&dir.0);
        fs::create_dir_all(&dir.0).unwrap();
        let clock = Arc::new(AtomicI64::new(0));
        let shared = Arc::clone(&clock);
        let now: Now = Arc::new(move || {
            let seconds = shared.load(Ordering::SeqCst);
            UtcInstant::from_unix(seconds, 0).ok()
        });
        let limits = Limits {
            all: 5_000_000_000,
            nwp: 2_000_000,
            service: 1_000_000,
        };
        let traffic = Traffic::open(&dir.0, limits, second(0).into()).unwrap();
        let for_downloads = Arc::clone(&now);
        let downloader = Downloader::plain(traffic, 80_000_000, move || for_downloads());
        let store = SnapshotStore::open(&dir.0, Mode::Shadow).unwrap();
        let stations = Stations::open(&dir.0, Mode::Shadow).unwrap();
        let mut poller = Poller::new(network, Arc::new(downloader), store, stations, now).unwrap();
        poller.hurry();
        Self { dir, poller, clock }
    }

    pub fn at(&mut self, time: i64) -> &mut Self {
        self.clock.store(time, Ordering::SeqCst);
        self
    }

    pub fn poll(&mut self) -> Report {
        block_on(self.poller.poll())
    }

    pub fn load(&mut self, from: i64, to: i64) -> Report {
        block_on(self.poller.load((second(from), second(to))))
    }

    /// Everything until the time of the clock.
    pub fn known(&self) -> KnownSeries {
        let window: StationWindow = (second(0), second(self.clock.load(Ordering::SeqCst) + 1));
        self.poller.loaded(window).unwrap()
    }

    pub fn objects(&self) -> usize {
        fs::read_dir(self.dir.0.join("objects")).unwrap().count()
    }

    /// The database of the server, opened once more.
    pub fn stations(&self) -> Stations {
        Stations::open(&self.dir.0, Mode::Shadow).unwrap()
    }
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    let runtime = runtime::Builder::new_current_thread().enable_all().build();
    runtime.unwrap().block_on(work)
}
