//! The HTTP API that `bt-indexer serve` runs. It reads the database and never the node.

mod error;
mod ops;
mod state;

pub use error::ApiError;
pub use state::{ApiConfig, AppState};

use axum::Router;

/// Every route, with `state` attached.
pub fn router(state: AppState) -> Router {
    ops::routes().with_state(state)
}
