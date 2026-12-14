mod health;
mod ready;
mod status;

pub use ready::refresh_gauges;

use crate::{ApiConfig, AppState, middleware};
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// Connections in the pool of the ops routes.
pub const OPS_DB_CONNECTIONS: u32 = 2;

const RESERVED_FOR_PROBES: u32 = 1;

#[expect(
    clippy::as_conversions,
    reason = "a u32 widens to usize on every target that runs the server"
)]
const STATUS_REQUESTS: usize = (OPS_DB_CONNECTIONS - RESERVED_FOR_PROBES) as usize;

pub(crate) fn routes(config: &ApiConfig) -> OpenApiRouter<AppState> {
    let status = OpenApiRouter::new()
        .routes(routes!(status::status))
        .layer(middleware::shed(STATUS_REQUESTS, config.request_timeout));
    OpenApiRouter::new()
        .merge(status)
        .routes(routes!(health::healthz))
        .routes(routes!(ready::readyz))
        .layer(axum::middleware::map_response(no_store))
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}
