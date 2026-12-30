//! Self-check of the isolation, run in the place of a node before it starts.

use std::fs;
use std::io::ErrorKind;
use std::net::{Ipv6Addr, SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::os::unix::fs::FileTypeExt;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

use crate::Outcome;
use crate::tools::HIDDEN_DIRS;

/// Reserved for documentation, so a broken stand does not disturb anybody.
const OUTSIDE_V4: (&str, u16) = ("192.0.2.1", 443);
const OUTSIDE_V6: (&str, u16) = ("2001:db8::1", 443);
const OUTSIDE_NAME: (&str, u16) = ("example.com", 443);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const PEER_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_SEARCH_DEPTH: usize = 4;

pub fn probe(peer: SocketAddr, forbidden: &[SocketAddr]) -> Outcome<()> {
    let mut problems = Vec::new();
    check_privileges(&mut problems)?;
    check_devices(&mut problems)?;
    check_routes(&mut problems);
    for dir in HIDDEN_DIRS {
        find_sockets(Path::new(dir), MAX_SEARCH_DEPTH, &mut problems);
    }
    // Asking for a name is safe only when nobody outside can answer.
    if problems.is_empty() && OUTSIDE_NAME.to_socket_addrs().is_ok() {
        problems.push("an outside name was resolved".to_owned());
    }
    for address in forbidden {
        if TcpStream::connect_timeout(address, CONNECT_TIMEOUT).is_ok() {
            problems.push(format!("forbidden address {address} is reachable"));
        }
    }
    if !reaches(peer) {
        problems.push(format!("the other node {peer} is not reachable"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; ").into())
    }
}

fn check_privileges(problems: &mut Vec<String>) -> Outcome<()> {
    let status = fs::read_to_string("/proc/self/status")?;
    let capabilities = status
        .lines()
        .find_map(|line| line.strip_prefix("CapEff:"))
        .ok_or("the kernel does not report capabilities")?;
    if capabilities.trim().bytes().any(|digit| digit != b'0') {
        problems.push("the process has privileges".to_owned());
    }
    Ok(())
}

fn check_devices(problems: &mut Vec<String>) -> Outcome<()> {
    let devices = fs::read_to_string("/proc/self/net/dev")?;
    // Two lines of headers come first.
    for line in devices.lines().skip(2) {
        let name = line.split(':').next().unwrap_or_default().trim();
        if !["lo", "eth0"].contains(&name) {
            problems.push(format!("unexpected network device {name}"));
        }
    }
    Ok(())
}

/// Connecting a datagram socket only looks for a route and sends nothing.
fn check_routes(problems: &mut Vec<String>) {
    let v4 = UdpSocket::bind(("0.0.0.0", 0)).and_then(|socket| socket.connect(OUTSIDE_V4));
    let v6 = UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).map(|socket| socket.connect(OUTSIDE_V6));
    if v4.is_ok() {
        problems.push("there is an IPv4 route outside".to_owned());
    }
    // The host may have no IPv6 at all.
    if matches!(v6, Ok(Ok(()))) {
        problems.push("there is an IPv6 route outside".to_owned());
    }
}

fn find_sockets(dir: &Path, depth: usize, problems: &mut Vec<String>) {
    // Unreadable directories cannot be used by the node either.
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_socket() {
            let path = entry.path();
            problems.push(format!("socket of the host {} is visible", path.display()));
        } else if kind.is_dir() && depth > 0 {
            find_sockets(&entry.path(), depth - 1, problems);
        }
    }
}

/// A refused connection is an answer too, nothing listens there yet.
fn reaches(peer: SocketAddr) -> bool {
    let deadline = Instant::now() + PEER_TIMEOUT;
    loop {
        match TcpStream::connect_timeout(&peer, CONNECT_TIMEOUT) {
            Ok(_) => return true,
            Err(error) if error.kind() == ErrorKind::ConnectionRefused => return true,
            Err(_) if Instant::now() > deadline => return false,
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    }
}
