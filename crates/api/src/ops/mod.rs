//! The operational routes, which are not part of any compat contract.

mod health;
mod ready;
mod status;

pub use ready::refresh_ready_gauge;

use crate::AppState;
use axum::Router;
use axum::routing::get;

/// `/status`, `/healthz`, and `/readyz`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/status", get(status::status))
        .route("/healthz", get(health::healthz))
        .route("/readyz", get(ready::readyz))
}
