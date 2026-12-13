//! The HTTP API that `bt-indexer serve` runs. It reads the database and never the node.

mod amount;
mod cache;
mod envelope;
mod error;
mod extract;
mod middleware;
mod openapi;
mod ops;
mod page;
mod resource;
mod respond;
mod serve;
mod state;
mod v1;

pub use error::ApiError;
pub use openapi::openapi_json;
pub use ops::{OPS_DB_CONNECTIONS, refresh_gauges};
pub use serve::{Drained, serve};
pub use state::{ApiConfig, AppState, CONNECTIONS_PER_REQUEST};
pub use v1::{SubnetDto, subnet_dtos};

use axum::Router;
use utoipa_axum::router::OpenApiRouter;
use utoipa_swagger_ui::SwaggerUi;

/// Every route, with `state` attached.
pub fn router(state: AppState) -> Router {
    around(v1::routes(), state)
}

/// The routes of `router`, with `data` in the place of the data routes and out of the
/// document. A test passes routes that fail on purpose.
#[doc(hidden)]
pub fn router_with(data: Router<AppState>, state: AppState) -> Router {
    around(data.into(), state)
}

/// `data` sheds load and times out, under a limit of its own. Of the other routes only `/status`
/// does, under another.
fn around(data: OpenApiRouter<AppState>, state: AppState) -> Router {
    let (routes, doc) = openapi::split(documented(data, &state.config));

    routes
        .merge(SwaggerUi::new("/docs").url("/openapi.json", doc))
        .fallback(|| async { ApiError::NotFound { resource: "route" } })
        .method_not_allowed_fallback(|| async { ApiError::MethodNotAllowed })
        .layer(middleware::common())
        .with_state(state)
}

/// The data routes under the shed layers, and the ops routes, with the document of both.
fn documented(data: OpenApiRouter<AppState>, config: &ApiConfig) -> OpenApiRouter<AppState> {
    openapi::root()
        .merge(data.layer(middleware::shed(
            config.max_concurrent_requests,
            config.request_timeout,
        )))
        .merge(ops::routes(config))
}
