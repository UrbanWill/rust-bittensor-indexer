//! `GET /pools`: every subnet's pool at the newest block in `subnet_price`, with its change over
//! the day before.

use crate::error::Problem;
use crate::{ApiError, AppState};
use axum::Json;
use axum::extract::State;
use bt_domain::{NetUid, market_cap, price_change_1_day, rao_to_tao, tao_volume_24_hr};
use bt_store::PoolRow;
use serde::Serialize;
use utoipa::ToSchema;

/// One subnet's pool. Every amount is a string, formatted as the squid formats it.
#[derive(Debug, PartialEq, Eq, Serialize, ToSchema)]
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
    /// The percent change of the price since the day-ago row, so 5% is `"5"`. `"0"` with no
    /// day-ago price.
    pub price_change_1_day: String,
    /// `price × total_alpha`, in rao, with at most 9 fraction digits.
    pub market_cap: String,
    /// The rao traded since the day-ago row. `"0"` with no day-ago row, or when the counter
    /// went down.
    pub tao_volume_24_hr: String,
}

/// The body row of `cur`, the subnet's row at the tip block, and `day_ago`, its newest row 24 to
/// 26 hours before the tip.
fn pool_dto(cur: &PoolRow, day_ago: Option<&PoolRow>) -> PoolDto {
    // Each is a `BIGINT` column, so below 2^63, and the sum fits.
    let total_alpha = cur.alpha_reserve.saturating_add(cur.alpha_out);
    let volume = tao_volume_24_hr(cur.lifetime_volume, day_ago.map(|row| row.lifetime_volume));

    PoolDto {
        netuid: cur.netuid,
        total_tao: cur.tao_reserve.to_string(),
        total_alpha: total_alpha.to_string(),
        price: rao_to_tao(cur.price),
        price_change_1_day: price_change_1_day(cur.price, day_ago.map(|row| row.price)),
        market_cap: market_cap(cur.price, total_alpha),
        tao_volume_24_hr: volume.to_string(),
    }
}

/// Every subnet's pool at the newest block, with its change over the day before.
#[utoipa::path(
    get,
    path = "/pools",
    tag = "compat",
    operation_id = "pools",
    responses(
        (status = 200, description = "One pool per subnet. Empty before the first block", body = Vec<PoolDto>),
        (status = 503, description = "The database is unavailable, or the server is overloaded. \
            Carries `Retry-After: 1`", body = Problem, content_type = "application/problem+json"),
        (status = 504, description = "The request ran past 10 seconds", body = Problem,
            content_type = "application/problem+json"),
    ),
)]
pub(super) async fn list(State(s): State<AppState>) -> Result<Json<Vec<PoolDto>>, ApiError> {
    let Some(pools) = s.db.pools_at_tip().await? else {
        return Ok(Json(Vec::new()));
    };

    Ok(Json(pool_dtos(&pools.rows)))
}

/// The body of `GET /pools` for `rows`, each subnet's row at the tip block with its day-ago row.
/// It is public so that a benchmark can time it without a database.
pub fn pool_dtos(rows: &[(PoolRow, Option<PoolRow>)]) -> Vec<PoolDto> {
    rows.iter()
        .map(|(cur, day_ago)| pool_dto(cur, day_ago.as_ref()))
        .collect()
}
