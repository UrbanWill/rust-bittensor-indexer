//! What every handler can read.

use crate::cache::ResponseCache;
use crate::ops::OPS_DB_CONNECTIONS;
use crate::respond;
use bt_store::{PoolSettings, Store};
use humantime_serde::re::humantime::format_duration;
use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

/// The most connections of the data pool that one request holds at a time.
pub const CONNECTIONS_PER_REQUEST: u32 = 1;

const OPS_APPLICATION_NAME: &str = "bt-indexer serve ops";

/// The `api.*` settings. A key that is missing takes its default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ApiConfig {
    /// Where `serve` binds, `api.listen_addr`.
    pub listen_addr: SocketAddr,
    /// Connections in the pool of the data routes, `api.db_max_connections`.
    pub db_max_connections: u32,
    /// Data requests running at once before the next one is shed, `api.max_concurrent_requests`.
    pub max_concurrent_requests: usize,
    /// The most bytes of encoded bodies the data routes keep in memory,
    /// `api.response_cache_bytes`. With 0 they keep none.
    pub response_cache_bytes: usize,
    /// How long a connection may take to send a request head, `api.header_read_timeout`.
    #[serde(with = "humantime_serde")]
    pub header_read_timeout: Duration,
    /// Connections open at once, `api.max_connections`.
    pub max_connections: usize,
    /// How long a data request may run before it answers 504, `api.request_timeout`.
    #[serde(with = "humantime_serde")]
    pub request_timeout: Duration,
    /// How long one statement of the API may run before the database cancels it,
    /// `api.statement_timeout`. Shorter than `request_timeout`.
    #[serde(with = "humantime_serde")]
    pub statement_timeout: Duration,
    /// How long a request waits for a connection of the pool, `api.acquire_timeout`. Shorter
    /// than `request_timeout`.
    #[serde(with = "humantime_serde")]
    pub acquire_timeout: Duration,
}

impl Default for ApiConfig {
    fn default() -> Self {
        ApiConfig {
            listen_addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 8080)),
            db_max_connections: 20,
            max_concurrent_requests: 20,
            response_cache_bytes: 64 * 1024 * 1024,
            header_read_timeout: Duration::from_secs(10),
            max_connections: 512,
            request_timeout: Duration::from_secs(10),
            statement_timeout: PoolSettings::API_STATEMENT_TIMEOUT,
            acquire_timeout: PoolSettings::API_ACQUIRE_TIMEOUT,
        }
    }
}

impl ApiConfig {
    /// The pool of the data routes, `db_max_connections` connections with the timeouts of these
    /// settings.
    pub fn data_pool(&self) -> PoolSettings {
        self.pool(self.db_max_connections)
    }

    /// The pool of the ops routes and the gauges, with the timeouts of these settings. Its
    /// connections are named apart from the data pool.
    pub fn ops_pool(&self) -> PoolSettings {
        PoolSettings {
            application_name: OPS_APPLICATION_NAME,
            ..self.pool(OPS_DB_CONNECTIONS)
        }
    }

    fn pool(&self, max_connections: u32) -> PoolSettings {
        PoolSettings {
            acquire_timeout: self.acquire_timeout,
            statement_timeout: self.statement_timeout,
            ..PoolSettings::api(max_connections)
        }
    }

    /// Checks that the pool serves every request the server admits, and that both database
    /// waits are shorter than `request_timeout`.
    pub fn validate(&self) -> Result<(), String> {
        let waits = [
            ("statement_timeout", self.statement_timeout),
            ("acquire_timeout", self.acquire_timeout),
        ];
        for (key, wait) in waits {
            if wait.is_zero() || wait >= self.request_timeout {
                return Err(format!(
                    "api.{key} is {}, and api.request_timeout is {}. It must be above 0 and \
                     below api.request_timeout, so that a database that fails answers 503 \
                     before the request answers 504",
                    format_duration(wait),
                    format_duration(self.request_timeout),
                ));
            }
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

/// The state every handler shares.
#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Store,
    pub(crate) ops_db: Store,
    pub(crate) config: Arc<ApiConfig>,
    pub(crate) cache: Arc<ResponseCache>,
    pub(crate) build: u64,
}

impl AppState {
    /// The ops routes read through `ops_db` alone, so data requests that hold every connection
    /// of `db` cannot fail `/readyz`.
    pub fn new(db: Store, ops_db: Store, config: ApiConfig) -> AppState {
        AppState {
            db,
            ops_db,
            cache: Arc::new(ResponseCache::new(config.response_cache_bytes)),
            config: Arc::new(config),
            build: respond::build(UNKNOWN_COMMIT),
        }
    }

    /// This state, for a binary built from `commit`, which every `ETag` hashes.
    pub fn built_from(self, commit: &str) -> AppState {
        AppState {
            build: respond::build(commit),
            ..self
        }
    }
}

const UNKNOWN_COMMIT: &str = "unknown";
