//! The routes tao-data-api calls. Their paths and bodies are a contract with it, so a change to
//! one needs a matching change in tao-data-api first.

mod pools;
mod subnet_identities;
mod subnet_validators;
mod validator_subnets;
mod validators;
mod yields;

use crate::AppState;
use axum::Router;
use axum::http::HeaderValue;
use axum::http::header::CACHE_CONTROL;
use axum::response::Response;
use axum::routing::get;

/// The compat routes, each answering a success with `Cache-Control: public, max-age=12`.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/pools", get(pools::list))
        .route("/subnets/{netuid}/validators", get(subnet_validators::list))
        .route("/validators", get(validators::list))
        .route("/validators/{hotkey}/subnets", get(validator_subnets::list))
        .route("/v1/subnet-identities", get(subnet_identities::list))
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
