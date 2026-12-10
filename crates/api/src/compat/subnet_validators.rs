//! `GET /subnets/{netuid}/validators`: every hotkey with stake on one subnet, from
//! `validator_subnet`, with its 30-day APY.

use super::yields::{StakesOf, Yields};
use crate::amount::AmountString;
use crate::error::Problem;
use crate::extract::ApiPath;
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::{Hotkey, NetUid};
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
    /// The 30-day yield after the validator's take, as a fraction, so 0.59 means 59%. At netuid
    /// 0 it is the APR of the validator's root basket. `null` when there is not enough data.
    #[schema(required = true)]
    pub thirty_day_apy: Option<f64>,
    /// The 30-day yield before the take. `null` when there is not enough data, at a take of
    /// 100%, and always at netuid 0.
    #[schema(required = true)]
    pub thirty_day_apy_gross: Option<f64>,
}

/// Every hotkey with stake on one subnet, with its 30-day APY.
#[utoipa::path(
    get,
    path = "/subnets/{netuid}/validators",
    tag = "compat",
    operation_id = "subnet_validators",
    params(("netuid" = u16, Path, description = "The subnet")),
    responses(
        (status = 200, description = "One row per hotkey with stake on the subnet. Empty for a \
            subnet with none", body = Vec<SubnetValidatorDto>),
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
) -> Result<Json<Vec<SubnetValidatorDto>>, ApiError> {
    let stakes = s.db.subnet_stakes(netuid).await?;
    let yields = Yields::read(&s.db, StakesOf::Subnet(netuid), &stakes).await?;

    let rows = stakes.iter().map(|stake| {
        let apy = yields.apy(stake);
        SubnetValidatorDto {
            hotkey: stake.hotkey,
            stake: stake.alpha_stake.into(),
            thirty_day_apy: apy.net,
            thirty_day_apy_gross: apy.gross,
        }
    });

    Ok(Json(rows.collect()))
}
