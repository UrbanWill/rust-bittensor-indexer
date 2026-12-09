//! What every handler can read.

use bt_domain::BlockNumber;
use bt_store::Store;
use serde::Deserialize;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;

/// The `api.*` settings. A key that is missing takes its default.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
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

/// The state every handler shares. Cloning shares the pool and the settings.
#[derive(Clone)]
pub struct AppState {
    pub(crate) db: Store,
    pub(crate) config: Arc<ApiConfig>,
    pub(crate) basket_floor: Option<BlockNumber>,
}

impl AppState {
    /// The state over the API's own pool and the `api.*` settings. `basket_floor` is the first
    /// block the `baskets` job can read, which readiness accepts in place of its full window.
    pub fn new(db: Store, config: ApiConfig, basket_floor: Option<BlockNumber>) -> AppState {
        AppState {
            db,
            config: Arc::new(config),
            basket_floor,
        }
    }
}
