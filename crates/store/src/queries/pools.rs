//! The `subnet_price` rows of `GET /pools`: each subnet at the tip block, and a day before it.
//! `compat diff` reads the same rows at a recent block.

use crate::column::{
    amount_from_column, block_from_column, block_to_column, fit, u128_from_column,
};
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
const TOTAL_ALPHA: &str = "subnet_price.alpha_reserve + subnet_price.alpha_out";

/// One subnet's pool at one block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolRow {
    /// The subnet.
    pub netuid: NetUid,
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

/// One subnet's reserves at one block, the fields `GET /pools` names `total_tao` and
/// `total_alpha`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PoolTotals {
    /// The block of the row.
    pub block: BlockNumber,
    /// The subnet.
    pub netuid: NetUid,
    /// The TAO reserve, in rao.
    pub total_tao: u64,
    /// The alpha reserve plus the alpha outside the pool.
    pub total_alpha: u128,
}

/// Every subnet's pool at the newest block in `subnet_price`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PoolsAtTip {
    /// The block of the newest row.
    pub tip_block: BlockNumber,
    /// The time of the newest row.
    pub tip_ts: Timestamp,
    /// Each subnet with a row at the tip block, sorted by netuid, with its newest row from 26 to
    /// 24 hours before the tip.
    pub rows: Vec<(PoolRow, Option<PoolRow>)>,
}

impl Store {
    /// Reads every subnet's pool at the tip block and a day before it. `None` when the table has
    /// no row.
    ///
    /// One statement reads the tip and both sets of rows, so a commit of the `prices` job cannot
    /// fall between them. The day-ago window ends at the tip's time, not at the clock.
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
               LEFT JOIN LATERAL (
                   SELECT p.price, p.tao_reserve, p.alpha_reserve, p.alpha_out, p.lifetime_volume
                   FROM subnet_price p
                   WHERE p.netuid = c.netuid
                       AND p.ts > tip.ts - INTERVAL '26 hours'
                       AND p.ts <= tip.ts - INTERVAL '24 hours'
                   ORDER BY p.ts DESC LIMIT 1
               ) d ON true
               ORDER BY c.netuid"#,
        )
        .fetch_all(&self.pool)
        .await?;

        pools_from(rows)
    }

    /// Reads every subnet's pool at `block`, with its newest row 26 to 24 hours before that
    /// block, in the shape of `pools_at_tip`. Empty when `block` has no row, and for a block
    /// more than an hour older than the tip, which this statement does not search.
    pub async fn pools_at(
        &self,
        block: BlockNumber,
    ) -> Result<Vec<(PoolRow, Option<PoolRow>)>, StoreError> {
        let block = block_to_column(BLOCK_NUMBER, block)?;
        // `at` is `pools_at_tip`'s `tip` moved to `block`. Its `ts` bound is the one of
        // `recent_pool_totals`, for the same reason.
        let rows = sqlx::query_as!(
            PoolPairRecord,
            r#"WITH tip AS (
                   SELECT ts FROM subnet_price ORDER BY ts DESC LIMIT 1
               ),
               at AS (
                   SELECT s.ts, s.block_number
                   FROM tip
                   CROSS JOIN LATERAL (
                       SELECT ts, block_number FROM subnet_price
                       WHERE ts >= tip.ts - INTERVAL '1 hour' AND block_number = $1
                       ORDER BY ts DESC LIMIT 1
                   ) s
               )
               SELECT at.ts AS "tip_ts!", at.block_number AS "tip_block!",
                   c.netuid AS "netuid!", c.price AS "price!", c.tao_reserve AS "tao_reserve!",
                   c.alpha_reserve AS "alpha_reserve!", c.alpha_out AS "alpha_out!",
                   c.lifetime_volume AS "lifetime_volume!",
                   d.price AS "old_price?", d.tao_reserve AS "old_tao_reserve?",
                   d.alpha_reserve AS "old_alpha_reserve?", d.alpha_out AS "old_alpha_out?",
                   d.lifetime_volume AS "old_lifetime_volume?"
               FROM at
               CROSS JOIN LATERAL (
                   SELECT s.netuid, s.price, s.tao_reserve, s.alpha_reserve, s.alpha_out,
                       s.lifetime_volume
                   FROM subnet_price s
                   WHERE s.ts >= at.ts - INTERVAL '1 minute'
                       AND s.block_number = at.block_number
                   ORDER BY s.netuid
               ) c
               LEFT JOIN LATERAL (
                   SELECT p.price, p.tao_reserve, p.alpha_reserve, p.alpha_out, p.lifetime_volume
                   FROM subnet_price p
                   WHERE p.netuid = c.netuid
                       AND p.ts > at.ts - INTERVAL '26 hours'
                       AND p.ts <= at.ts - INTERVAL '24 hours'
                   ORDER BY p.ts DESC LIMIT 1
               ) d ON true
               ORDER BY c.netuid"#,
            block,
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(pools_from(rows)?
            .map(|pools| pools.rows)
            .unwrap_or_default())
    }

    /// Reads `(netuid, tao_reserve, alpha_reserve + alpha_out)` of every subnet at each block
    /// above the tip's number minus `depth`, newest block first, then by netuid.
    pub async fn recent_pool_totals(&self, depth: u32) -> Result<Vec<PoolTotals>, StoreError> {
        let depth = fit::<i32, _>(BLOCK_NUMBER, depth)?;
        // The `ts` bound keeps the read to the newest chunk or two, and out of the compressed
        // ones, which hold no index on `ts`. An hour is 300 blocks at 12 seconds, three times
        // the 100 that `compat diff` asks for. After a longer stall the read returns fewer
        // blocks, always the newest. The bound is in a lateral subquery for the reason
        // `pools_at_tip` gives for `c`.
        let rows = sqlx::query!(
            r#"WITH tip AS (
                   SELECT ts, block_number FROM subnet_price ORDER BY ts DESC LIMIT 1
               )
               SELECT r.block_number AS "block_number!", r.netuid AS "netuid!",
                   r.tao_reserve AS "tao_reserve!", r.total_alpha AS "total_alpha!"
               FROM tip
               CROSS JOIN LATERAL (
                   SELECT s.block_number, s.netuid, s.tao_reserve,
                       s.alpha_reserve::numeric + s.alpha_out AS total_alpha
                   FROM subnet_price s
                   WHERE s.ts >= tip.ts - INTERVAL '1 hour'
                       AND s.block_number > tip.block_number - $1
                   ORDER BY s.block_number DESC, s.netuid
               ) r
               ORDER BY r.block_number DESC, r.netuid"#,
            depth,
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|r| {
                Ok(PoolTotals {
                    block: block_from_column(BLOCK_NUMBER, r.block_number)?,
                    netuid: NetUid::new(fit(NETUID, r.netuid)?),
                    total_tao: amount_from_column(TAO_RESERVE, r.tao_reserve)?,
                    total_alpha: u128_from_column(TOTAL_ALPHA, &r.total_alpha)?,
                })
            })
            .collect()
    }
}

/// A row of `pools_at_tip` or `pools_at`: a subnet at the block they read, with the columns of
/// its day-ago row, which are null when it has none.
struct PoolPairRecord {
    tip_ts: DateTime<Utc>,
    tip_block: i32,
    netuid: i32,
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: BigDecimal,
    old_price: Option<i64>,
    old_tao_reserve: Option<i64>,
    old_alpha_reserve: Option<i64>,
    old_alpha_out: Option<i64>,
    old_lifetime_volume: Option<BigDecimal>,
}

/// The pools of `rows`, all of one block. `None` when there is no row.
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
                r.price,
                r.tao_reserve,
                r.alpha_reserve,
                r.alpha_out,
                &r.lifetime_volume,
            )?;
            let day_ago = match (
                r.old_price,
                r.old_tao_reserve,
                r.old_alpha_reserve,
                r.old_alpha_out,
                r.old_lifetime_volume,
            ) {
                (Some(price), Some(tao), Some(alpha), Some(out), Some(volume)) => {
                    Some(pool_row(netuid, price, tao, alpha, out, &volume)?)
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
    price: i64,
    tao_reserve: i64,
    alpha_reserve: i64,
    alpha_out: i64,
    lifetime_volume: &BigDecimal,
) -> Result<PoolRow, StoreError> {
    Ok(PoolRow {
        netuid,
        price: amount_from_column(PRICE, price)?,
        tao_reserve: amount_from_column(TAO_RESERVE, tao_reserve)?,
        alpha_reserve: amount_from_column(ALPHA_RESERVE, alpha_reserve)?,
        alpha_out: amount_from_column(ALPHA_OUT, alpha_out)?,
        lifetime_volume: u128_from_column(LIFETIME_VOLUME, lifetime_volume)?,
    })
}
