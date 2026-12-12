//! What every handler can read.

use crate::cache::ResponseCache;
use bt_store::Store;
use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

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
    /// Connections in the pool of the data routes, `api.db_max_connections`.
    pub db_max_connections: u32,
    /// Data requests running at once before the next one is shed, `api.max_concurrent_requests`.
    /// `validate` holds it to what the pool can serve.
    pub max_concurrent_requests: usize,
    /// Lag in blocks, against the schedule, above which a job counts as behind,
    /// `api.max_lag_blocks`.
    pub max_lag_blocks: u32,
    /// The most bytes of encoded bodies the data routes keep in memory,
    /// `api.response_cache_bytes`. With 0 they keep none.
    pub response_cache_bytes: usize,
    /// How long a connection may take to send a request head in full, counted from its start
    /// and from the end of each response, `api.header_read_timeout`. It is also how long an
    /// idle keep-alive connection stays open.
    #[serde(with = "humantime_serde")]
    pub header_read_timeout: Duration,
    /// Connections open at once, `api.max_connections`. The next one waits in the listen
    /// backlog until one closes.
    pub max_connections: usize,
}

impl Default for ApiConfig {
    /// Binds `0.0.0.0:8080`, with 20 connections, 20 requests at once, a lag limit of 50,
    /// 64 MiB of bodies, a header-read timeout of 10 s, and 512 connections open at once.
    fn default() -> Self {
        ApiConfig {
            listen_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 8080)),
            db_max_connections: 20,
            max_concurrent_requests: 20,
            max_lag_blocks: 50,
            response_cache_bytes: 64 * 1024 * 1024,
            header_read_timeout: Duration::from_secs(10),
            max_connections: 512,
        }
    }
}

impl ApiConfig {
    /// Checks that the pool can serve every request the server admits, so that requests do not
    /// queue on the pool, and that no limit of a connection is 0. The error names the keys.
    pub fn validate(&self) -> Result<(), String> {
        if self.header_read_timeout.is_zero() {
            return Err(
                "api.header_read_timeout is 0, which closes every connection before its \
                        first request. Set a time such as `10s`"
                    .to_owned(),
            );
        }
        if self.max_connections == 0 {
            return Err(
                "api.max_connections is 0, which accepts no connection. Set it to 1 or \
                        more"
                    .to_owned(),
            );
        }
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

/// The state every handler shares. Cloning shares the pools, the settings, and the bodies.
#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Store,
    pub(crate) ops_db: Store,
    pub(crate) config: Arc<ApiConfig>,
    pub(crate) cache: Arc<ResponseCache>,
}

impl AppState {
    /// The state over the pool of the data routes, the pool of the ops routes, and the `api.*`
    /// settings. The ops routes read through `ops_db` alone, so data requests that hold every
    /// connection of `db` cannot fail `/readyz`.
    pub fn new(db: Store, ops_db: Store, config: ApiConfig) -> AppState {
        AppState {
            db,
            ops_db,
            cache: Arc::new(ResponseCache::new(config.response_cache_bytes)),
            config: Arc::new(config),
        }
    }
}
