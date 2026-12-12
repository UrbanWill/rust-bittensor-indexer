//! `GET /v1/validators/{hotkey}/stakes`: every subnet one hotkey has stake on, from
//! `validator_subnet`, with its yield.

use super::yields::{YieldDto, Yields, stake_value};
use crate::amount::AmountString;
use crate::envelope::List;
use crate::error::Problem;
use crate::extract::{ApiQuery, HotkeyPath, NoQuery};
use crate::resource::Resource;
use crate::respond::{Asked, Reading, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{Hotkey, NetUid};
use bt_store::Store;
use serde::Serialize;
use utoipa::ToSchema;

/// The hotkey's stake on one subnet. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct ValidatorStakeDto {
    /// The subnet.
    #[schema(value_type = u16)]
    pub netuid: NetUid,
    /// The stake in raw alpha, of which 10^9 make one alpha. At netuid 0 the stake is TAO, and
    /// this is its rao.
    pub stake_alpha_raw: AmountString,
    /// The TAO value of the stake in rao: `stake_alpha_raw` at the subnet's price, floored. At
    /// netuid 0 it equals `stake_alpha_raw`. `null` when the subnet has no price at the newest
    /// block.
    #[schema(required = true)]
    pub stake_value_rao: Option<AmountString>,
    /// The stake's yield. At netuid 0 it is the APR of the validator's root basket, and on
    /// every other subnet the APY of the stake's dividends.
    #[serde(rename = "yield")]
    pub stake_yield: YieldDto,
}

/// Every subnet one hotkey has stake on, with its yield.
#[utoipa::path(
    get,
    path = "/v1/validators/{hotkey}/stakes",
    tag = "v1",
    operation_id = "validator_stakes",
    params(("hotkey" = String, Path, description = "The hotkey, as an SS58 address with prefix 42")),
    responses(
        (status = 200, description = "One row per subnet the hotkey has stake on, the \
            largest `stake_value_rao` first. Empty for a validator with none", body = List<ValidatorStakeDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 400, description = "The hotkey is not an SS58 address with prefix 42, or the \
            query holds a parameter", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "The hotkey has no stake, and the newest snapshot has no \
            validator with it", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    HotkeyPath(hotkey): HotkeyPath,
    _: ApiQuery<NoQuery>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    let resource = Resource::HotkeyStakes(hotkey);

    answer(&s, resource, &asked, |reading| rows(&s.db, reading, hotkey)).await
}

/// The body: the stakes of `hotkey`, each with its yield as of the checkpoints of `reading`. No
/// stake of a hotkey that `GET /v1/validators/{hotkey}` does not serve is `NotFound`.
async fn rows(
    db: &Store,
    reading: Reading,
    hotkey: Hotkey,
) -> Result<List<ValidatorStakeDto>, ApiError> {
    let stakes = db.hotkey_stakes(hotkey).await?;
    if stakes.is_empty() && db.validator(hotkey).await?.is_none() {
        return Err(ApiError::NotFound {
            resource: "validator",
        });
    }
    let yields = Yields::read(db, &reading.checkpoints, &stakes).await?;

    let rows = stakes.iter().map(|stake| ValidatorStakeDto {
        netuid: stake.netuid,
        stake_alpha_raw: stake.alpha_stake.into(),
        stake_value_rao: stake_value(stake),
        stake_yield: yields.of(stake).into(),
    });

    let mut rows: Vec<ValidatorStakeDto> = rows.collect();
    // `None` sorts below every value, so a stake with no value comes last.
    rows.sort_by(|a, b| {
        b.stake_value_rao
            .cmp(&a.stake_value_rao)
            .then_with(|| a.netuid.cmp(&b.netuid))
    });

    Ok(List::whole(rows, reading.as_of))
}
