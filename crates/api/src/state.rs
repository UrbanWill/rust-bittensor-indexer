//! What every handler can read.

use bt_store::Store;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

/// The `api.*` settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApiConfig {
    /// Where `serve` binds, `api.listen_addr`.
    pub listen_addr: SocketAddr,
    /// Connections in the API pool, `api.db_max_connections`.
    pub db_max_connections: u32,
    /// Compat requests running at once before the next one is shed, `api.max_concurrent_requests`.
    pub max_concurrent_requests: usize,
    /// Lag in blocks, against the schedule, above which a job counts as behind,
    /// `api.max_lag_blocks`.
    pub max_lag_blocks: u32,
}

impl Default for ApiConfig {
    /// Binds `0.0.0.0:8080`, with 20 connections, 64 requests at once, and a lag limit of 50.
    fn default() -> Self {
        ApiConfig {
            listen_addr: SocketAddr::from((Ipv4Addr::UNSPECIFIED, 8080)),
            db_max_connections: 20,
            max_concurrent_requests: 64,
            max_lag_blocks: 50,
        }
    }
}

/// The state every handler shares. Cloning shares the pool and the config.
#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Store,
    #[expect(dead_code, reason = "the load-shedding layers and readiness read it")]
    pub(crate) config: Arc<ApiConfig>,
}

impl AppState {
    /// The state over the API's own pool.
    pub fn new(db: Store, config: Arc<ApiConfig>) -> AppState {
        AppState { db, config }
    }
}
