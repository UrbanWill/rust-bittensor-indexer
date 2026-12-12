//! `GET /validators/{hotkey}/subnets`: every subnet one hotkey has stake on, from
//! `validator_subnet`, with its yield.

use super::yields::{YieldDto, Yields};
use crate::amount::AmountString;
use crate::error::Problem;
use crate::extract::{ApiPath, CompatHotkey};
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use bt_domain::{Checkpoint, Hotkey, NetUid};
use bt_store::Store;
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
            hotkey that is not an SS58 address with prefix 42, as the squid answers, and then \
            with neither header", body = Vec<ValidatorSubnetDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    ApiPath(CompatHotkey(hotkey)): ApiPath<CompatHotkey>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    let Some(hotkey) = hotkey else {
        return Ok(Json(Vec::<ValidatorSubnetDto>::new()).into_response());
    };
    let resource = Resource::HotkeyStakes(hotkey);

    answer(&s, resource, &asked, |checkpoints| {
        rows(&s.db, checkpoints, hotkey)
    })
    .await
}

/// The body: the stakes of `hotkey`, each with its yield as of `checkpoints`.
async fn rows(
    db: &Store,
    checkpoints: Vec<Checkpoint>,
    hotkey: Hotkey,
) -> Result<Vec<ValidatorSubnetDto>, ApiError> {
    let stakes = db.hotkey_stakes(hotkey).await?;
    let yields = Yields::read(db, &checkpoints, &stakes).await?;

    let rows = stakes.iter().map(|stake| ValidatorSubnetDto {
        netuid: stake.netuid,
        stake: stake.alpha_stake.into(),
        stake_yield: yields.of(stake).into(),
    });

    Ok(rows.collect())
}
