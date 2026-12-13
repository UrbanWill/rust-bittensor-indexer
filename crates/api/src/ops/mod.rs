//! The operational routes. They have no version prefix.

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

/// Connections in the pool of the ops routes. `/readyz`, `/status` and the gauges that
/// `refresh_gauges` sets are its only readers.
pub const OPS_DB_CONNECTIONS: u32 = 2;

/// `/status` requests that run at once. Each holds one connection of the ops pool at a time,
/// so the pool keeps a connection that `/status` cannot take, for `/readyz` and the gauges.
const STATUS_REQUESTS: u32 = OPS_DB_CONNECTIONS - 1;

/// The ops routes. Each answer says what holds now, so none may be stored: `no-store`.
///
/// `/status` sheds load beyond `STATUS_REQUESTS` and times out at `api.request_timeout`, apart
/// from the data routes. `/healthz` and `/readyz` are never shed.
pub(crate) fn routes(config: &ApiConfig) -> OpenApiRouter<AppState> {
    let status_limit = usize::try_from(STATUS_REQUESTS).unwrap_or(1);
    let status = OpenApiRouter::new()
        .routes(routes!(status::status))
        .layer(middleware::shed(status_limit, config.request_timeout));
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
