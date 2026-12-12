//! `GET /pools`: every subnet's pool at the newest block in `subnet_price`, with its change over
//! the day before.

use crate::error::Problem;
use crate::resource::Resource;
use crate::respond::{Asked, answer};
use crate::{ApiError, AppState};
use axum::extract::State;
use axum::response::Response;
use bt_domain::{BlockNumber, NetUid, market_cap, price_change_1d, rao_to_tao, volume_1d};
use bt_store::PoolRow;
use serde::Serialize;
use utoipa::ToSchema;

/// One subnet's pool. Every amount is a string. Every key is always present.
#[derive(Debug, Serialize, ToSchema)]
pub struct PoolDto {
    /// The subnet.
    #[schema(value_type = u16)]
    pub netuid: NetUid,
    /// The TAO reserve, in rao.
    pub total_tao: String,
    /// The alpha reserve plus the alpha outside the pool, in the smallest alpha unit.
    pub total_alpha: String,
    /// TAO per alpha, with at most 9 fraction digits.
    pub price: String,
    /// The change of the price since the day-ago row, as the ratio `(price − old) / old`, so a
    /// rise of 5% is 0.05. `null` with no day-ago row, and when the day-ago price is 0. 0 means
    /// the price is the same.
    #[schema(required = true)]
    pub price_change_1d: Option<f64>,
    /// `price × total_alpha`, in rao, with at most 9 fraction digits.
    pub market_cap: String,
    /// The rao traded since the day-ago row. `null` with no day-ago row, and when the chain's
    /// lifetime counter went down. `"0"` means nothing traded.
    #[schema(required = true)]
    pub volume_1d_rao: Option<String>,
    /// The block of the day-ago row, which is the subnet's newest row from 26 to 24 hours before
    /// the newest block. `null` when the subnet has no row there.
    #[schema(value_type = Option<u32>, required = true)]
    pub day_ago_block: Option<BlockNumber>,
}

/// The body row of `cur`, the subnet's row at the tip block, and `day_ago`, its newest row 24 to
/// 26 hours before the tip.
fn pool_dto(cur: &PoolRow, day_ago: Option<&PoolRow>) -> PoolDto {
    let total_alpha = cur.alpha_reserve.strict_add(cur.alpha_out);
    let day_ago_volume = day_ago.map(|row| row.lifetime_volume);
    let volume = volume_1d(cur.lifetime_volume, day_ago_volume).unwrap_or_else(|went_down| {
        tracing::warn!(
            netuid = cur.netuid.get(),
            lifetime_volume = %went_down.cur,
            day_ago_lifetime_volume = %went_down.old,
            "a subnet's lifetime volume went down, so its volume over the day is null"
        );
        None
    });

    PoolDto {
        netuid: cur.netuid,
        total_tao: cur.tao_reserve.to_string(),
        total_alpha: total_alpha.to_string(),
        price: rao_to_tao(cur.price),
        price_change_1d: price_change_1d(cur.price, day_ago.map(|row| row.price)),
        market_cap: market_cap(cur.price, total_alpha),
        volume_1d_rao: volume.map(|rao| rao.to_string()),
        day_ago_block: day_ago.map(|row| row.block),
    }
}

/// Every subnet's pool at the newest block, with its change over the day before.
#[utoipa::path(
    get,
    path = "/pools",
    tag = "compat",
    operation_id = "pools",
    responses(
        (status = 200, description = "One pool per subnet. Empty before the first block", body = Vec<PoolDto>,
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
pub(super) async fn list(State(s): State<AppState>, asked: Asked) -> Result<Response, ApiError> {
    answer(&s, Resource::Pools, &asked, |_| async {
        let pools = s.db.pools_at_tip().await?;

        Ok(pools.map_or_else(Vec::new, |pools| pool_dtos(&pools.rows)))
    })
    .await
}

/// The body of `GET /pools` for `rows`, each subnet's row at the tip block with its day-ago row.
/// Public for the benchmark that times it.
#[doc(hidden)]
pub fn pool_dtos(rows: &[(PoolRow, Option<PoolRow>)]) -> Vec<PoolDto> {
    rows.iter()
        .map(|(cur, day_ago)| pool_dto(cur, day_ago.as_ref()))
        .collect()
}
