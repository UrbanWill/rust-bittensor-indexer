//! `GET /validators/{hotkey}/subnets`: every subnet one hotkey has stake on, from
//! `validator_subnet`, with its yield.

use super::yields::{StakesOf, YieldDto, Yields};
use crate::amount::AmountString;
use crate::error::Problem;
use crate::extract::{ApiPath, CompatHotkey};
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::NetUid;
use serde::Serialize;
use utoipa::ToSchema;

/// The hotkey's stake on one subnet. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct ValidatorSubnetDto {
    /// The subnet.
    #[schema(value_type = u16)]
    pub netuid: NetUid,
    /// The stake in raw alpha. At netuid 0 it is rao of TAO.
    pub stake: AmountString,
    /// The stake's yield. At netuid 0 it is the APR of the validator's root basket, and on
    /// every other subnet the APY of the stake's dividends.
    #[serde(rename = "yield")]
    pub stake_yield: YieldDto,
}

/// Every subnet one hotkey has stake on, with its yield.
#[utoipa::path(
    get,
    path = "/validators/{hotkey}/subnets",
    tag = "compat",
    operation_id = "validator_subnets",
    params(("hotkey" = String, Path, description = "The hotkey, as an SS58 address with prefix 42")),
    responses(
        (status = 200, description = "One row per subnet the hotkey has stake on. Empty for a \
            hotkey that is not an SS58 address with prefix 42, as the squid answers", body = Vec<ValidatorSubnetDto>),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    ApiPath(CompatHotkey(hotkey)): ApiPath<CompatHotkey>,
    State(s): State<AppState>,
) -> Result<Json<Vec<ValidatorSubnetDto>>, ApiError> {
    let Some(hotkey) = hotkey else {
        return Ok(Json(Vec::new()));
    };
    let stakes = s.db.hotkey_stakes(hotkey).await?;
    let yields = Yields::read(&s.db, StakesOf::Hotkey(hotkey), &stakes).await?;

    let rows = stakes.iter().map(|stake| ValidatorSubnetDto {
        netuid: stake.netuid,
        stake: stake.alpha_stake.into(),
        stake_yield: yields.of(stake).into(),
    });

    Ok(Json(rows.collect()))
}
