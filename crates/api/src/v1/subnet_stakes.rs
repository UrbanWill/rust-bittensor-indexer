//! `GET /v1/subnets/{netuid}/stakes`: every hotkey with stake on one subnet, from
//! `validator_subnet`, with its yield.

use super::subnets::subnet_at_tip;
use super::yields::{YieldDto, Yields, stake_value};
use crate::amount::AmountString;
use crate::envelope::List;
use crate::error::Problem;
use crate::extract::{ApiQuery, NetuidPath};
use crate::page::{self, Cursor, PageQuery};
use crate::resource::Resource;
use crate::respond::{Asked, Reading, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{Hotkey, NetUid};
use bt_store::{Page, Store};
use serde::Serialize;
use utoipa::ToSchema;

/// One hotkey's stake on the subnet. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct SubnetStakeDto {
    /// The hotkey, as an SS58 address with prefix 42.
    #[schema(value_type = String)]
    pub hotkey: Hotkey,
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

/// Every hotkey with stake on one subnet, with its yield.
#[utoipa::path(
    get,
    path = "/v1/subnets/{netuid}/stakes",
    tag = "v1",
    operation_id = "subnet_stakes",
    params(("netuid" = u16, Path, description = "The subnet"), PageQuery),
    responses(
        (status = 200, description = "One row per hotkey with stake on the subnet, the \
            largest stake first, `limit` rows at most. Empty for a subnet with none", body = List<SubnetStakeDto>,
            headers(
                ("ETag" = String, description = "A weak validator of the answer. Send it back in \
                    `If-None-Match`"),
                ("Cache-Control" = String, description = "`public, max-age=N`. N is the seconds \
                    until the rows are due to change, and at least 12"),
            )),
        (status = 304, description = "The answer that `If-None-Match` names is still the newest. \
            No body. Carries the `ETag` and `Cache-Control` of the 200"),
        (status = 400, description = "The netuid is not a whole number from 0 to 65535, `limit` \
            is not from 1 to 1000, `cursor` is not a `next_cursor` of this route, or the query \
            holds another parameter or one twice", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "The subnet has no stake, and `GET /v1/subnets/{netuid}` \
            answers 404 for it. Root always exists", body = Problem,
            content_type = "application/problem+json"),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(
    NetuidPath(netuid): NetuidPath,
    ApiQuery(query): ApiQuery<PageQuery>,
    State(s): State<AppState>,
    asked: Asked,
) -> Result<Response, ApiError> {
    let limit = page::limit(query.limit.as_deref())?;
    let after = page::after(query.cursor.as_deref(), |cursor| match cursor {
        Cursor::SubnetStake(stake, hotkey) => Some((stake, hotkey)),
        _ => None,
    })?;
    let page = Page { after, limit };
    let resource = Resource::SubnetStakes(netuid, page);

    answer(&s, resource, &asked, |reading| {
        rows(&s.db, reading, netuid, page)
    })
    .await
}

/// The body: the stakes on `netuid` of `page`, each with its yield as of the checkpoints of
/// `reading`. An empty page of a netuid that `GET /v1/subnets/{netuid}` does not serve is
/// `NotFound`, except at root, which has no pool and always exists.
async fn rows(
    db: &Store,
    reading: Reading,
    netuid: NetUid,
    page: Page<(u64, Hotkey)>,
) -> Result<List<SubnetStakeDto>, ApiError> {
    let one_more = Page {
        after: page.after,
        limit: page.limit.saturating_add(1),
    };
    let stakes = db.subnet_stakes(netuid, one_more).await?;
    let (stakes, next_cursor) = page::split(stakes, page.limit, |stake| {
        Cursor::SubnetStake(stake.alpha_stake, stake.hotkey)
    });
    if stakes.is_empty() && netuid != NetUid::ROOT && subnet_at_tip(db, netuid).await?.is_none() {
        return Err(ApiError::NotFound { resource: "subnet" });
    }
    let yields = Yields::read(db, &reading.checkpoints, &stakes).await?;

    let rows = stakes.iter().map(|stake| SubnetStakeDto {
        hotkey: stake.hotkey,
        stake_alpha_raw: stake.alpha_stake.into(),
        stake_value_rao: stake_value(stake),
        stake_yield: yields.of(stake).into(),
    });

    Ok(List::page(rows.collect(), next_cursor, reading.as_of))
}
