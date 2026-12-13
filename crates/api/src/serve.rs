//! The server loop: it accepts connections up to a cap, serves each with HTTP/1.1 under a
//! header-read timeout, and stops on a cancel.

use crate::ApiConfig;
use axum::Router;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// How long the loop waits after `accept` fails, such as when the process has no file
/// descriptor left, before it accepts again.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// How a stop of `serve` ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drained {
    /// Every request in flight ended before the deadline.
    All,
    /// The deadline passed, and this many requests in flight were dropped.
    Dropped(usize),
}

/// Serves `app` on `listener` until `shutdown` is cancelled. It then stops accepting, closes
/// the idle connections, and waits up to `deadline` for the requests in flight. Past it, it
/// logs how many it drops and returns `Drained::Dropped`.
///
/// - At most `config.max_connections` connections are open at once. The loop accepts the next
///   one when one closes, and until then the kernel holds it in the listen backlog.
/// - A connection whose request head does not arrive in full within
///   `config.header_read_timeout` is closed. The time counts from the connection's start, and
///   from the end of each response on a keep-alive connection, so it is also how long an idle
///   connection stays open.
pub fn serve(
    listener: TcpListener,
    app: Router,
    config: &ApiConfig,
    shutdown: CancellationToken,
    deadline: Duration,
) -> impl Future<Output = Drained> + Send + 'static {
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(config.header_read_timeout);
    let slots = Arc::new(Semaphore::new(config.max_connections));

    let max_connections = config.max_connections;
    async move {
        let connections = accept(listener, app, http, Arc::clone(&slots), shutdown).await;
        if tokio::time::timeout(deadline, connections.shutdown())
            .await
            .is_ok()
        {
            tracing::info!("every request in flight ended");
            return Drained::All;
        }
        // Each connection that is still open holds a request: the shutdown closed the idle ones.
        let dropped = max_connections.saturating_sub(slots.available_permits());
        tracing::warn!(
            dropped,
            deadline = ?deadline,
            "the shutdown deadline passed, and {dropped} requests in flight were dropped"
        );
        Drained::Dropped(dropped)
    }
}

async fn accept(
    listener: TcpListener,
    app: Router,
    http: http1::Builder,
    slots: Arc<Semaphore>,
    shutdown: CancellationToken,
) -> GracefulShutdown {
    let connections = GracefulShutdown::new();

    loop {
        let accepted = async {
            let slot = Arc::clone(&slots).acquire_owned().await;
            (slot, listener.accept().await)
        };
        let Some((slot, accepted)) = shutdown.run_until_cancelled(accepted).await else {
            break;
        };
        let (stream, peer) = match accepted {
            Ok(accepted) => accepted,
            Err(err) => {
                tracing::warn!(error = %err, "cannot accept a connection");
                tokio::time::sleep(ACCEPT_BACKOFF).await;
                continue;
            }
        };
        if let Err(err) = stream.set_nodelay(true) {
            tracing::debug!(%peer, error = %err, "cannot set TCP_NODELAY");
        }
        let service = TowerToHyperService::new(app.clone());
        let connection = connections.watch(http.serve_connection(TokioIo::new(stream), service));
        tokio::spawn(async move {
            if let Err(err) = connection.await {
                tracing::debug!(%peer, error = %err, "a connection ended on an error");
            }
            drop(slot);
        });
    }

    connections
}
