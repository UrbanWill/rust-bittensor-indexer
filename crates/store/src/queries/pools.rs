//! The `subnet_price` rows of `GET /pools`: each subnet at the tip block, and a day before it.

use crate::column::{amount_from_column, block_from_column, fit, u128_from_column};
use crate::{Store, StoreError};
use bigdecimal::BigDecimal;
use bt_domain::{BlockNumber, NetUid, Timestamp};
use chrono::{DateTime, Utc};

const BLOCK_NUMBER: &str = "subnet_price.block_number";
const NETUID: &str = "subnet_price.netuid";
const PRICE: &str = "subnet_price.price";
const TAO_RESERVE: &str = "subnet_price.tao_reserve";
const ALPHA_RESERVE: &str = "subnet_price.alpha_reserve";
const ALPHA_OUT: &str = "subnet_price.alpha_out";
const LIFETIME_VOLUME: &str = "subnet_price.lifetime_volume";

/// One subnet's pool at one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolRow {
    /// The subnet.
    pub netuid: NetUid,
    /// The block of the row.
    pub block: BlockNumber,
    /// Rao per whole alpha.
    pub price: u64,
    /// The TAO reserve, in rao.
    pub tao_reserve: u64,
    /// The alpha reserve, in the smallest alpha unit.
    pub alpha_reserve: u64,
    /// The alpha held outside the pool.
    pub alpha_out: u64,
    /// The TAO that has traded through the subnet over its life, in rao.
    pub lifetime_volume: u128,
}

/// Every subnet's pool at the newest block in `subnet_price`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolsAtTip {
    /// The block of the newest row.
    pub tip_block: BlockNumber,
    /// The time of the newest row.
    pub tip_ts: Timestamp,
    /// Each subnet with a row at the tip block, sorted by netuid, with its newest row from 26 to
    /// 24 hours before the tip that is not older than its registration.
    pub rows: Vec<(PoolRow, Option<PoolRow>)>,
}

impl Store {
    /// Reads every subnet's pool at the tip block and a day before it. `None` when the table has
    /// no row.
    ///
    /// One statement reads the tip and both sets of rows, so a commit of the `prices` job cannot
    /// fall between them. The day-ago window ends at the tip's time, not at the clock.
    ///
    /// A day-ago row counts only at or after the netuid's `subnet.registered_block`, so a subnet
    /// is never compared with the subnet that held its netuid before. A netuid with no `subnet`
    /// row has no day-ago row.
    pub async fn pools_at_tip(&self) -> Result<Option<PoolsAtTip>, StoreError> {
        // `DISTINCT ON (netuid)` over the window reads and sorts every row of those two hours.
        // The `d` subquery reads one row per subnet through the primary key.
        //
        // `c` is a lateral subquery too, and its `ORDER BY` keeps the planner from flattening it
        // into a join. A compressed chunk has no index on `ts`, so a join cannot probe it with
        // the tip's time, and reads every row of every chunk instead. As a subquery, `c` skips
        // the chunks that end before that time.
        let rows = sqlx::query_as!(
            PoolPairRecord,
            r#"WITH tip AS (
                   SELECT ts, block_number FROM subnet_price ORDER BY ts DESC LIMIT 1
               )
               SELECT tip.ts AS "tip_ts!", tip.block_number AS "tip_block!",
                   c.netuid, c.price, c.tao_reserve, c.alpha_reserve, c.alpha_out,
                   c.lifetime_volume,
                   d.block_number AS "old_block?",
                   d.price AS "old_price?", d.tao_reserve AS "old_tao_reserve?",
                   d.alpha_reserve AS "old_alpha_reserve?", d.alpha_out AS "old_alpha_out?",
                   d.lifetime_volume AS "old_lifetime_volume?"
               FROM tip
               CROSS JOIN LATERAL (
                   SELECT s.netuid, s.price, s.tao_reserve, s.alpha_reserve, s.alpha_out,
                       s.lifetime_volume
                   FROM subnet_price s
                   WHERE s.ts >= tip.ts - INTERVAL '1 minute'
                       AND s.block_number = tip.block_number
                   ORDER BY s.netuid
               ) c
               LEFT JOIN subnet r ON r.netuid = c.netuid
               LEFT JOIN LATERAL (
                   SELECT p.block_number, p.price, p.tao_reserve, p.alpha_reserve, p.alpha_out,
                       p.lifetime_volume
                   FROM subnet_price p
                   WHERE p.netuid = c.netuid
                       AND p.ts > tip.ts - INTERVAL '26 hours'
                       AND p.ts <= tip.ts - INTERVAL '24 hours'
                       AND p.block_number >= r.registered_block
                   ORDER BY p.ts DESC LIMIT 1
               ) d ON true
               ORDER BY c.netuid"#,
        )
        .fetch_all(&mut *self.conn().await?)
        .await?;

        pools_from(rows)
    }
}

struct PoolPairRecord {
    tip_ts: DateTime<Utc>,
    tip_block: i32,
    netuid: i32,
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: BigDecimal,
    old_block: Option<i32>,
    old_price: Option<i64>,
    old_tao_reserve: Option<i64>,
    old_alpha_reserve: Option<i64>,
    old_alpha_out: Option<i64>,
    old_lifetime_volume: Option<BigDecimal>,
}

fn pools_from(rows: Vec<PoolPairRecord>) -> Result<Option<PoolsAtTip>, StoreError> {
    let Some(first) = rows.first() else {
        return Ok(None);
    };
    let tip_block = block_from_column(BLOCK_NUMBER, first.tip_block)?;
    let tip_ts = Timestamp(first.tip_ts);

    let rows = rows
        .into_iter()
        .map(|r| {
            let netuid = NetUid::new(fit(NETUID, r.netuid)?);
            let cur = pool_row(
                netuid,
                tip_block,
                r.price,
                r.tao_reserve,
                r.alpha_reserve,
                r.alpha_out,
                &r.lifetime_volume,
            )?;
            let day_ago = match (
                r.old_block,
                r.old_price,
                r.old_tao_reserve,
                r.old_alpha_reserve,
                r.old_alpha_out,
                r.old_lifetime_volume,
            ) {
                (Some(block), Some(price), Some(tao), Some(alpha), Some(out), Some(volume)) => {
                    let block = block_from_column(BLOCK_NUMBER, block)?;
                    Some(pool_row(netuid, block, price, tao, alpha, out, &volume)?)
                }
                _ => None,
            };
            Ok((cur, day_ago))
        })
        .collect::<Result<_, StoreError>>()?;

    Ok(Some(PoolsAtTip {
        tip_block,
        tip_ts,
        rows,
    }))
}

fn pool_row(
    netuid: NetUid,
    block: BlockNumber,
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: &BigDecimal,
) -> Result<PoolRow, StoreError> {
    Ok(PoolRow {
        netuid,
        block,
        price: amount_from_column(PRICE, price)?,
        tao_reserve: amount_from_column(TAO_RESERVE, tao_reserve)?,
        alpha_reserve: amount_from_column(ALPHA_RESERVE, alpha_reserve)?,
        alpha_out: amount_from_column(ALPHA_OUT, alpha_out)?,
        lifetime_volume: u128_from_column(LIFETIME_VOLUME, lifetime_volume)?,
    })
}
