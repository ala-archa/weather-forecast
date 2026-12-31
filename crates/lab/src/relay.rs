//! Bad link between the nodes: slow, distant and breaking.
//!
//! It only moves bytes, both nodes see each other's certificates through it.

use std::convert::Infallible;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread;
use std::time::{Duration, Instant};

use ala::config::{EDGE_ADDRESS, LabLink, SYNC_PORT, VALLEY_ADDRESS, load_lab};
use ala::node::{READY, log};
use ala::wire::BLOCK_BYTES;
use lab::Outcome;

const PART_BYTES: usize = 16 * 1024;
/// Parts that are on their way, enough for a fast link with a large delay.
const PARTS_IN_FLIGHT: usize = 256;
const POLL: Duration = Duration::from_millis(50);

/// Takes connections of the valley server and leads them to the other node.
pub fn relay(lab: &Path, project: &Path) -> Outcome<Infallible> {
    let settings = load_lab(project, lab)?.node;
    let down = settings.link_down_file();
    let listener = TcpListener::bind((VALLEY_ADDRESS, SYNC_PORT))?;
    writeln!(io::stdout(), "{READY}")?;
    let mut number = 0;
    loop {
        let valley = match listener.accept() {
            Ok((valley, _)) => valley,
            Err(error) => {
                log("relay", format_args!("no connection: {error}"));
                thread::sleep(POLL);
                continue;
            }
        };
        if down.exists() {
            continue;
        }
        number += 1;
        let (link, down) = (settings.link.clone(), down.clone());
        thread::spawn(move || match carry(valley, EDGE_ADDRESS, &link, &down) {
            Ok(end) => log("relay", format_args!("connection {number}: {end}")),
            Err(error) => log("relay", format_args!("connection {number} failed: {error}")),
        });
    }
}

/// Sockets of one connection and what is known about both directions.
struct Carried {
    valley: TcpStream,
    edge: TcpStream,
    /// Set by the first side that ends.
    is_over: AtomicBool,
}

impl Carried {
    fn end(&self) {
        self.is_over.store(true, Ordering::Relaxed);
        for socket in [&self.valley, &self.edge] {
            // It may be closed already.
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

fn carry(valley: TcpStream, edge: Ipv4Addr, link: &LabLink, down: &Path) -> Outcome<String> {
    let edge = TcpStream::connect((edge, SYNC_PORT))?;
    for socket in [&valley, &edge] {
        socket.set_nodelay(true)?;
    }
    let carried = Arc::new(Carried {
        valley,
        edge,
        is_over: AtomicBool::new(false),
    });
    let budget = match link.fail_after_blocks {
        0 => u64::MAX,
        blocks => u64::from(blocks) * u64::from(BLOCK_BYTES),
    };
    let sent = Arc::new(AtomicU64::new(0));
    let up = move_bytes(&carried, true, link, budget, &sent)?;
    let answers = move_bytes(&carried, false, link, u64::MAX, &Arc::default())?;
    let mut reason = "closed";
    while !carried.is_over.load(Ordering::Relaxed) {
        if down.exists() {
            reason = "the link is down";
            carried.end();
        }
        thread::sleep(POLL);
    }
    for thread in [up, answers].into_iter().flatten() {
        thread.join().map_err(|_| "a thread of the relay failed")?;
    }
    let sent = sent.load(Ordering::Relaxed);
    if sent >= budget {
        reason = "broken on purpose";
    }
    Ok(format!("{sent} bytes to the edge, {reason}"))
}

/// Starts both ends of one direction.
fn move_bytes(
    carried: &Arc<Carried>,
    is_up: bool,
    link: &LabLink,
    budget: u64,
    sent: &Arc<AtomicU64>,
) -> io::Result<[thread::JoinHandle<()>; 2]> {
    let (from, to) = if is_up {
        (&carried.valley, &carried.edge)
    } else {
        (&carried.edge, &carried.valley)
    };
    let (from, to) = (from.try_clone()?, to.try_clone()?);
    let (sender, receiver) = sync_channel(PARTS_IN_FLIGHT);
    let delay = Duration::from_millis(u64::from(link.rtt_ms) / 2);
    let rate = f64::from(link.rate_bps);
    let sent = Arc::clone(sent);
    let (first, second) = (Arc::clone(carried), Arc::clone(carried));
    Ok([
        thread::spawn(move || {
            // The other thread ends the connection after the last part.
            if read_parts(from, delay, &sender).is_err() {
                first.end();
            }
        }),
        thread::spawn(move || {
            // Either end of the bytes or an error, the connection is over.
            let _ = write_parts(to, &receiver, rate, budget, &sent);
            second.end();
        }),
    ])
}

type Part = (Instant, Vec<u8>);

fn read_parts(mut from: TcpStream, delay: Duration, parts: &SyncSender<Part>) -> io::Result<()> {
    let mut buffer = vec![0; PART_BYTES];
    loop {
        let size = from.read(&mut buffer)?;
        if size == 0
            || parts
                .send((Instant::now() + delay, buffer[..size].to_vec()))
                .is_err()
        {
            return Ok(());
        }
    }
}

fn write_parts(
    mut to: TcpStream,
    parts: &Receiver<Part>,
    rate: f64,
    budget: u64,
    sent: &AtomicU64,
) -> io::Result<()> {
    let mut free_at = Instant::now();
    for (due, mut part) in parts {
        let left = budget - sent.load(Ordering::Relaxed);
        part.truncate(usize::try_from(left).unwrap_or(usize::MAX));
        let start = due.max(free_at);
        free_at = start + Duration::from_secs_f64(part.len() as f64 * 8.0 / rate);
        thread::sleep(start.saturating_duration_since(Instant::now()));
        to.write_all(&part)?;
        if sent.fetch_add(part.len() as u64, Ordering::Relaxed) + part.len() as u64 >= budget {
            return Ok(());
        }
    }
    Ok(())
}
