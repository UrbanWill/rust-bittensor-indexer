//! The operational routes, which are not part of any compat contract.

mod health;
mod ready;
mod status;

pub use ready::refresh_ready_gauge;

use crate::AppState;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// `/status`, `/healthz`, and `/readyz`.
pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(status::status))
        .routes(routes!(health::healthz))
        .routes(routes!(ready::readyz))
}
