//! `GET /subnets/{netuid}/validators`: every hotkey with stake on one subnet, from
//! `validator_subnet`, with its yield.

use super::yields::{YieldDto, Yields};
use crate::amount::AmountString;
use crate::error::Problem;
use crate::extract::ApiPath;
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{Checkpoint, Hotkey, NetUid};
use bt_store::Store;
use serde::Serialize;
use utoipa::ToSchema;

/// One hotkey's stake on the subnet. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct SubnetValidatorDto {
    /// The hotkey, as an SS58 address with prefix 42.
    #[schema(value_type = String)]
    pub hotkey: Hotkey,
    /// The stake in raw alpha. At netuid 0 it is rao of TAO.
    pub stake: AmountString,
    /// The stake's yield. At netuid 0 it is the APR of the validator's root basket, and on
    /// every other subnet the APY of the stake's dividends.
    #[serde(rename = "yield")]
    pub stake_yield: YieldDto,
}

/// Every hotkey with stake on one subnet, with its yield.
#[utoipa::path(
    get,
    path = "/subnets/{netuid}/validators",
    tag = "compat",
    operation_id = "subnet_validators",
    params(("netuid" = u16, Path, description = "The subnet")),
    responses(
        (status = 200, description = "One row per hotkey with stake on the subnet. Empty for a \
            subnet with none", body = Vec<SubnetValidatorDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 400, description = "The netuid is not a `u16`", body = Problem,
            content_type = "application/problem+json"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    ApiPath(netuid): ApiPath<NetUid>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    let resource = Resource::SubnetStakes(netuid);

    answer(&s, resource, &asked, |checkpoints| {
        rows(&s.db, checkpoints, netuid)
    })
    .await
}

/// The body: the stakes on `netuid`, each with its yield as of `checkpoints`.
async fn rows(
    db: &Store,
    checkpoints: Vec<Checkpoint>,
    netuid: NetUid,
) -> Result<Vec<SubnetValidatorDto>, ApiError> {
    let stakes = db.subnet_stakes(netuid).await?;
    let yields = Yields::read(db, &checkpoints, &stakes).await?;

    let rows = stakes.iter().map(|stake| SubnetValidatorDto {
        hotkey: stake.hotkey,
        stake: stake.alpha_stake.into(),
        stake_yield: yields.of(stake).into(),
    });

    Ok(rows.collect())
}
