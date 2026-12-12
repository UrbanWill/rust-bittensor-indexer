#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The server loop on a real listener: what it does with a slow client, an idle connection, and
//! more connections than it keeps open.
//!
//! The timeouts run on the real clock, at half a second, and each bound below leaves seconds of
//! margin, so a loaded machine does not fail them.

mod support;

use bt_api::{ApiConfig, router, serve};
use std::net::SocketAddr;
use std::time::{Duration, Instant};
use support::no_database;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

const HEADER_READ_TIMEOUT: Duration = Duration::from_millis(500);

/// Longer than any wait for a close that the server owes, on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(10);

const HEALTHZ: &[u8] = b"GET /healthz HTTP/1.1\r\nHost: test\r\n\r\n";

/// A server of `config` on a free port of the loopback interface. It stops when the token is
/// cancelled.
async fn started(config: ApiConfig) -> (SocketAddr, CancellationToken) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = router(support::state(no_database(), config.clone()));
    let token = CancellationToken::new();
    tokio::spawn(serve(listener, app, &config, token.clone()));

    (addr, token)
}

fn with_timeout(header_read_timeout: Duration) -> ApiConfig {
    ApiConfig {
        header_read_timeout,
        ..ApiConfig::default()
    }
}

/// Reads until the server closes the connection, and returns what it sent and when it closed.
async fn until_closed(stream: &mut TcpStream) -> (Vec<u8>, Instant) {
    let mut sent = Vec::new();
    let read = tokio::time::timeout(PATIENCE, stream.read_to_end(&mut sent)).await;
    assert!(
        read.is_ok(),
        "the server kept the connection open for {PATIENCE:?}"
    );

    (sent, Instant::now())
}

#[tokio::test]
async fn a_client_that_sends_half_a_header_is_disconnected() {
    let (addr, _token) = started(with_timeout(HEADER_READ_TIMEOUT)).await;
    let mut client = TcpStream::connect(addr).await.unwrap();
    let connected = Instant::now();

    client
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: test\r\n")
        .await
        .unwrap();
    let (sent, closed) = until_closed(&mut client).await;

    assert_eq!(String::from_utf8_lossy(&sent), "");
    assert!(
        closed - connected >= HEADER_READ_TIMEOUT,
        "{:?}",
        closed - connected
    );
}

#[tokio::test]
async fn an_idle_keep_alive_connection_is_closed() {
    let (addr, _token) = started(with_timeout(HEADER_READ_TIMEOUT)).await;
    let mut client = TcpStream::connect(addr).await.unwrap();

    client.write_all(HEALTHZ).await.unwrap();
    let asked = Instant::now();
    let (sent, closed) = until_closed(&mut client).await;

    let sent = String::from_utf8_lossy(&sent);
    assert!(sent.starts_with("HTTP/1.1 200 OK\r\n"), "{sent}");
    assert!(!sent.contains("connection: close"), "{sent}");
    assert!(
        closed - asked >= HEADER_READ_TIMEOUT,
        "{:?}",
        closed - asked
    );
}

/// With one connection open, a second waits in the listen backlog, and is served once the
/// first closes.
#[tokio::test]
async fn a_connection_over_the_cap_is_served_when_one_closes() {
    let config = ApiConfig {
        max_connections: 1,
        header_read_timeout: Duration::from_secs(60),
        ..ApiConfig::default()
    };
    let (addr, _token) = started(config).await;
    let mut first = TcpStream::connect(addr).await.unwrap();
    first.write_all(HEALTHZ).await.unwrap();
    let mut answer = [0; 17];
    first.read_exact(&mut answer).await.unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK\r\n");

    let mut second = TcpStream::connect(addr).await.unwrap();
    second.write_all(HEALTHZ).await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(300), second.read(&mut answer)).await;
    assert!(
        early.is_err(),
        "the second connection was served while the first was open"
    );

    drop(first);
    tokio::time::timeout(PATIENCE, second.read_exact(&mut answer))
        .await
        .expect("the second connection was not served after the first closed")
        .unwrap();
    assert_eq!(&answer, b"HTTP/1.1 200 OK\r\n");
}
