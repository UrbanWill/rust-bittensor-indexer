//! The HTTP API that `bt-indexer serve` runs. It reads the database and never the node.

mod amount;
mod cache;
mod compat;
mod error;
mod extract;
mod middleware;
mod openapi;
mod ops;
mod resource;
mod respond;
mod state;

pub use compat::{PoolDto, pool_dtos};
pub use error::ApiError;
pub use openapi::openapi_json;
pub use ops::refresh_gauges;
pub use state::{ApiConfig, AppState, CONNECTIONS_PER_REQUEST};

use axum::Router;
use utoipa_axum::router::OpenApiRouter;
use utoipa_swagger_ui::SwaggerUi;

/// Every route, with `state` attached.
pub fn router(state: AppState) -> Router {
    around(compat::routes(), state)
}

/// The routes of `router`, with `compat` in the place of the compat routes and out of the
/// document. A test passes routes that fail on purpose.
#[doc(hidden)]
pub fn router_with(compat: Router<AppState>, state: AppState) -> Router {
    around(compat.into(), state)
}

/// `compat` sheds load and times out, and the ops routes, `/docs` and `/openapi.json` do not.
fn around(compat: OpenApiRouter<AppState>, state: AppState) -> Router {
    let (routes, doc) = documented(compat, &state.config).split_for_parts();

    routes
        .merge(SwaggerUi::new("/docs").url("/openapi.json", doc))
        .fallback(|| async { ApiError::NotFound { resource: "route" } })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::common())
        .with_state(state)
}

/// The compat routes under the shed layers, and the ops routes, with the document of both.
fn documented(compat: OpenApiRouter<AppState>, config: &ApiConfig) -> OpenApiRouter<AppState> {
    openapi::root()
        .merge(compat.layer(middleware::shed(config)))
        .merge(ops::routes())
}
