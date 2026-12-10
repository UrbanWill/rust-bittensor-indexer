//! The routes tao-data-api calls. Their paths and bodies are a contract with it, so a change to
//! one needs a matching change in tao-data-api first.

mod pools;
mod subnet_identities;
mod subnet_validators;
mod validator_subnets;
mod validators;
mod yields;

pub use pools::{PoolDto, pool_dtos};
pub use yields::{StakesOf, stake_epoch_windows};

use crate::AppState;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// The `Cache-Control` of a success, which a client may cache for one block time.
const CACHE_FOR_ONE_BLOCK: &str = "public, max-age=12";

/// The compat routes, each answering a success with `CACHE_FOR_ONE_BLOCK`.
pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(pools::list))
        .routes(routes!(subnet_validators::list))
        .routes(routes!(validators::list))
        .routes(routes!(validator_subnets::list))
        .routes(routes!(subnet_identities::list))
        .layer(axum::middleware::map_response(cache_control_on_success))
}

/// An error is never cacheable, so that a client does not serve a 503 after the database is
/// back.
async fn cache_control_on_success(mut response: Response) -> Response {
    if response.status().is_success() {
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static(CACHE_FOR_ONE_BLOCK));
    }
    response
}
