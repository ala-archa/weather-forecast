#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::mpsc;
use std::thread;
use std::time::Instant;

use axum::routing::get;
use tokio::runtime;

use super::*;

const REQUEST: &[u8] = b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n";
const LONG: Duration = Duration::from_secs(60);
/// Enough for an answer that comes at once.
const SOON: Duration = Duration::from_millis(300);

/// Runs a server until the end of the test process.
fn start(limits: Limits) -> SocketAddr {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let runtime = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let socket = TcpListener::bind("127.0.0.1:0").await.unwrap();
            sender.send(socket.local_addr().unwrap()).unwrap();
            let router = Router::new().route("/", get(async || "answer"));
            let listener = Listener {
                name: "test",
                socket,
                limits,
                tls: None,
            };
            listener.serve(router).await
        })
    });
    receiver.recv().unwrap()
}

fn connect(address: SocketAddr) -> TcpStream {
    let stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream
}

fn answer(stream: &mut TcpStream) -> String {
    let mut text = String::new();
    stream.read_to_string(&mut text).unwrap();
    text
}

#[test]
fn extra_connection_waits_for_a_free_place() {
    let address = start(Limits {
        connections: 2,
        headers: LONG,
        connection: LONG,
    });
    let first = connect(address);
    let _second = connect(address);
    // The server has to take the silent ones first.
    thread::sleep(SOON);
    let mut third = connect(address);
    third.write_all(REQUEST).unwrap();
    third.set_read_timeout(Some(SOON)).unwrap();
    assert!(
        third.read(&mut [0]).is_err(),
        "it was served over the limit"
    );
    drop(first);
    third.set_read_timeout(Some(LONG)).unwrap();
    assert!(answer(&mut third).ends_with("answer"));
}

#[test]
fn unfinished_headers_are_not_awaited_forever() {
    let address = start(Limits {
        connections: 2,
        headers: SOON,
        connection: LONG,
    });
    let mut slow = connect(address);
    slow.write_all(&REQUEST[..20]).unwrap();
    let begin = Instant::now();
    assert!(!answer(&mut slow).contains("200 OK"));
    assert!(begin.elapsed() < Duration::from_secs(5));

    let mut good = connect(address);
    good.write_all(REQUEST).unwrap();
    assert!(answer(&mut good).ends_with("answer"));
}

#[test]
fn connection_has_a_time_limit() {
    let address = start(Limits {
        connections: 1,
        headers: LONG,
        connection: SOON,
    });
    let begin = Instant::now();
    assert_eq!(answer(&mut connect(address)), "");
    assert!(begin.elapsed() < Duration::from_secs(5));
}
