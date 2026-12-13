#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The server loop on a real listener: what it does with a slow client, an idle connection, and
//! more connections than it keeps open.
//!
//! The timeouts run on the real clock, at half a second, and each bound below leaves seconds of
//! margin, so a loaded machine does not fail them.

use bt_test_support::api as support;

use axum::Router;
use axum::routing::get;
use bt_api::{ApiConfig, Drained, router, router_with, serve};
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use support::{Events, no_database};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

const HEADER_READ_TIMEOUT: Duration = Duration::from_millis(500);

/// Longer than any wait for a close that the server owes, on a loaded machine.
const PATIENCE: Duration = Duration::from_secs(10);

const HEALTHZ: &[u8] = b"GET /healthz HTTP/1.1\r\nHost: test\r\n\r\n";

/// A server of `config` on a free port of the loopback interface. It stops when the token is
/// cancelled, and waits 30 s for the requests in flight.
async fn started(config: ApiConfig) -> (SocketAddr, CancellationToken) {
    let app = router(support::state(no_database(), config.clone()));
    let (addr, token, _) = serving(app, config, Duration::from_secs(30)).await;

    (addr, token)
}

/// `app` served with `config` and the shutdown deadline `deadline`, and the task that ends when
/// the server has stopped.
async fn serving(
    app: Router,
    config: ApiConfig,
    deadline: Duration,
) -> (
    SocketAddr,
    CancellationToken,
    tokio::task::JoinHandle<Drained>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = CancellationToken::new();
    let stopped = tokio::spawn(serve(listener, app, &config, token.clone(), deadline));

    (addr, token, stopped)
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

/// A server whose data route `/test/hang` never answers, under a request timeout of an hour,
/// and a flag that the route sets once a request reached it.
fn hanging() -> (Router, ApiConfig, Arc<AtomicBool>) {
    let config = ApiConfig {
        request_timeout: Duration::from_secs(3_600),
        ..ApiConfig::default()
    };
    let reached = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&reached);
    let data = Router::new().route(
        "/test/hang",
        get(move || async move {
            flag.store(true, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(3_600)).await;
        }),
    );

    (
        router_with(data, support::state(no_database(), config.clone())),
        config,
        reached,
    )
}

/// A shutdown closes an idle connection, and stops at its deadline while a request still runs.
/// Its log line names the one request it dropped.
#[tokio::test]
async fn a_shutdown_with_a_hanging_request_ends_at_the_deadline_and_logs_what_it_dropped() {
    let (events, _guard) = Events::record();
    let deadline = Duration::from_millis(500);
    let (app, config, reached) = hanging();
    let (addr, token, stopped) = serving(app, config, deadline).await;
    let mut idle = TcpStream::connect(addr).await.unwrap();
    idle.write_all(HEALTHZ).await.unwrap();
    let mut answer = [0; 17];
    idle.read_exact(&mut answer).await.unwrap();
    let mut hung = TcpStream::connect(addr).await.unwrap();
    hung.write_all(b"GET /test/hang HTTP/1.1\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    while !reached.load(Ordering::Relaxed) {
        tokio::task::yield_now().await;
    }

    let cancelled = Instant::now();
    token.cancel();
    let drained = tokio::time::timeout(PATIENCE, stopped)
        .await
        .expect("the server did not stop at its deadline")
        .unwrap();
    let took = cancelled.elapsed();

    assert!(took >= deadline, "{took:?}");
    assert_eq!(drained, Drained::Dropped(1));
    assert_eq!(
        events.with("the shutdown deadline passed"),
        [
            "WARN message=the shutdown deadline passed, and 1 requests in flight were dropped \
          dropped=1 deadline=500ms "
        ]
    );
    let (rest_of_the_answer, _) = until_closed(&mut idle).await;
    assert!(rest_of_the_answer.ends_with(b"\r\n\r\n"));
}

/// A request that ends before the deadline gets its answer, and the server stops after it.
///
/// The route answers only once the server has stopped accepting, so the request is in flight
/// while the shutdown waits.
#[tokio::test]
async fn a_shutdown_waits_for_a_request_that_ends_before_the_deadline() {
    let (events, _guard) = Events::record();
    let config = ApiConfig::default();
    let (reached, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let (on_reach, on_release) = (Arc::clone(&reached), Arc::clone(&release));
    let data = Router::new().route(
        "/test/held",
        get(move || async move {
            on_reach.notify_one();
            on_release.notified().await;
        }),
    );
    let app = router_with(data, support::state(no_database(), config.clone()));
    let (addr, token, stopped) = serving(app, config, PATIENCE).await;
    let mut client = TcpStream::connect(addr).await.unwrap();
    client
        .write_all(b"GET /test/held HTTP/1.1\r\nHost: test\r\n\r\n")
        .await
        .unwrap();
    tokio::time::timeout(PATIENCE, reached.notified())
        .await
        .expect("the request did not reach its route");

    token.cancel();
    let refused = async {
        while TcpStream::connect(addr).await.is_ok() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(PATIENCE, refused)
        .await
        .expect("the server still accepts after the cancel");
    release.notify_one();
    let (sent, _) = until_closed(&mut client).await;
    let drained = tokio::time::timeout(PATIENCE, stopped)
        .await
        .unwrap()
        .unwrap();

    let sent = String::from_utf8_lossy(&sent);
    assert!(sent.starts_with("HTTP/1.1 200 OK\r\n"), "{sent}");
    assert_eq!(drained, Drained::All);
    assert_eq!(events.with("every request in flight ended").len(), 1);
    assert!(events.with("the shutdown deadline passed").is_empty());
}
