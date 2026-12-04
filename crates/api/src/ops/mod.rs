//! The operational routes, which are not part of any compat contract.

mod health;
mod status;

use crate::AppState;
use axum::Router;
use axum::routing::get;

/// `/status` and `/healthz`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/status", get(status::status))
        .route("/healthz", get(health::healthz))
}
