//! The routes tao-data-api calls. Their paths and bodies are a contract with it, so a change to
//! one needs a matching change in tao-data-api first.

mod pools;
mod subnet_identities;
mod subnet_validators;
mod validator_subnets;
mod validators;
mod yields;

pub use pools::{PoolDto, pool_dtos};

use crate::AppState;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// The compat routes, each answering a success with `Cache-Control: public, max-age=12`.
pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(pools::list))
        .routes(routes!(subnet_validators::list))
        .routes(routes!(validators::list))
        .routes(routes!(validator_subnets::list))
        .routes(routes!(subnet_identities::list))
        .layer(axum::middleware::map_response(cache_control_on_success))
}

/// Lets a client cache a success for one block time. An error is never cacheable, so that a
/// client does not serve a 503 for 12 seconds after the database is back.
async fn cache_control_on_success(mut response: Response) -> Response {
    if response.status().is_success() {
        response.headers_mut().insert(
            CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=12"),
        );
    }
    response
}
