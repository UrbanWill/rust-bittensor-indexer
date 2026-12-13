//! The data routes, all under `/v1`.

mod subnet_stakes;
mod subnets;
mod validator_stakes;
mod validators;
mod yields;

pub use subnets::{SubnetDto, subnet_dtos};

use crate::AppState;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

/// The data routes. Each answers through `respond::answer`, which sets the `ETag` and the
/// `Cache-Control` of a success. An error carries neither, so that a client does not serve a
/// 503 after the database is back.
pub(crate) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(subnets::list))
        .routes(routes!(subnets::one))
        .routes(routes!(subnet_stakes::list))
        .routes(routes!(validators::list))
        .routes(routes!(validators::one))
        .routes(routes!(validator_stakes::list))
}
