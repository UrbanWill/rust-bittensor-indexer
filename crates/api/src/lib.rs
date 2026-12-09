//! The HTTP API that `bt-indexer serve` runs. It reads the database and never the node.

mod amount;
mod compat;
mod error;
mod extract;
mod middleware;
mod ops;
mod state;

pub use error::ApiError;
pub use ops::refresh_ready_gauge;
pub use state::{ApiConfig, AppState};

use axum::Router;

/// Every route, with `state` attached.
pub fn router(state: AppState) -> Router {
    router_with(compat::routes(), state)
}

/// The routes of `router`, with `compat` in the place of the compat routes. `compat` sheds load
/// and times out, and the ops routes do not. A test passes routes that fail on purpose.
pub fn router_with(compat: Router<AppState>, state: AppState) -> Router {
    compat
        .layer(middleware::shed(&state.config))
        .merge(ops::routes())
        .fallback(|| async { ApiError::NotFound { resource: "route" } })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::common())
        .with_state(state)
}
