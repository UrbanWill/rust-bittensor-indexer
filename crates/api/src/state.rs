//! What every handler can read.

use bt_store::Store;
use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

/// The most connections of the data pool that one request holds at a time.
///
/// Every data route awaits its reads one after another. Each read takes a connection for one
/// statement and gives it back before the next read asks. The test
/// `every_data_route_answers_through_a_pool_of_one_connection` fails when a route starts to hold
/// two, and this number then has to follow.
pub const CONNECTIONS_PER_REQUEST: u32 = 1;

/// The `api.*` settings. A key that is missing takes its default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ApiConfig {
    /// Where `serve` binds, `api.listen_addr`.
    pub listen_addr: SocketAddr,
    /// Connections in the pool of the compat routes, `api.db_max_connections`.
    pub db_max_connections: u32,
    /// Compat requests running at once before the next one is shed, `api.max_concurrent_requests`.
    /// `validate` holds it to what the pool can serve.
    pub max_concurrent_requests: usize,
    /// Lag in blocks, against the schedule, above which a job counts as behind,
    /// `api.max_lag_blocks`.
    pub max_lag_blocks: u32,
}

impl Default for ApiConfig {
    /// Binds `0.0.0.0:8080`, with 20 connections, 20 requests at once, and a lag limit of 50.
    fn default() -> Self {
        ApiConfig {
            listen_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 8080)),
            db_max_connections: 20,
            max_concurrent_requests: 20,
            max_lag_blocks: 50,
        }
    }
}

impl ApiConfig {
    /// Checks that the pool can serve every request the server admits, so that requests do not
    /// queue on the pool. The error names both keys.
    pub fn validate(&self) -> Result<(), String> {
        let served = self.db_max_connections / CONNECTIONS_PER_REQUEST;
        if u64::try_from(self.max_concurrent_requests).is_ok_and(|n| n <= u64::from(served)) {
            return Ok(());
        }

        Err(format!(
            "api.max_concurrent_requests is {}, and api.db_max_connections is {}. One request \
             holds up to {CONNECTIONS_PER_REQUEST} of those connections at a time, so the pool \
             serves {served} requests at once. Set api.max_concurrent_requests to {served} or \
             less, or raise api.db_max_connections",
            self.max_concurrent_requests, self.db_max_connections,
        ))
    }
}

/// The state every handler shares. Cloning shares the pools and the settings.
#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Store,
    pub(crate) ops_db: Store,
    pub(crate) config: Arc<ApiConfig>,
}

impl AppState {
    /// The state over the pool of the compat routes, the pool of the ops routes, and the `api.*`
    /// settings. The ops routes read through `ops_db` alone, so compat requests that hold every
    /// connection of `db` cannot fail `/readyz`.
    pub fn new(db: Store, ops_db: Store, config: ApiConfig) -> AppState {
        AppState {
            db,
            ops_db,
            config: Arc::new(config),
        }
    }
}
