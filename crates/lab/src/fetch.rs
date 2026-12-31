//! One request from the place of a node, where the host has no client.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use lab::Outcome;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_BYTES: u64 = 16 << 20;

/// Prints the answer as it came, with its headers.
pub fn fetch(address: SocketAddr, path: &str) -> Outcome<()> {
    if !path.starts_with('/') || path.contains(|symbol: char| !symbol.is_ascii_graphic()) {
        return Err("the path is not valid".into());
    }
    let mut stream = TcpStream::connect_timeout(&address, TIMEOUT)?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut answer = Vec::new();
    stream.take(MAX_BYTES).read_to_end(&mut answer)?;
    io::stdout().write_all(&answer)?;
    Ok(())
}
