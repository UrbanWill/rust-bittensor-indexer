mod subnet_stakes;
mod subnets;
mod validator_stakes;
mod validators;
mod yields;

pub use subnets::{SubnetDto, subnet_dtos};

use crate::AppState;
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

pub(crate) fn routes() -> OpenApiRouter<AppState> {
    OpenApiRouter::new()
        .routes(routes!(subnets::list))
        .routes(routes!(subnets::one))
        .routes(routes!(subnet_stakes::list))
        .routes(routes!(validators::list))
        .routes(routes!(validators::one))
        .routes(routes!(validator_stakes::list))
}
