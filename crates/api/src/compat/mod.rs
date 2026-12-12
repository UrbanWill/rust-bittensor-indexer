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
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// The compat routes. Each answers through `respond::answer`, which sets the `ETag` and the
/// `Cache-Control` of a success. An error carries neither, so that a client does not serve a
/// 503 after the database is back.
pub fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(pools::list))
        .routes(routes!(subnet_validators::list))
        .routes(routes!(validators::list))
        .routes(routes!(validator_subnets::list))
        .routes(routes!(subnet_identities::list))
}
