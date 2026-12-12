//! The operational routes, which are not part of any compat contract.

mod health;
mod ready;
mod status;

pub use ready::refresh_gauges;

use crate::AppState;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// The ops routes. Each answer says what holds now, so none may be stored: `no-store`.
pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(status::status))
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
