//! The `subnet_price` rows.

use crate::column::{amount_to_column, block_to_column, fit};
use crate::{Store, StoreError, wrote};
use bigdecimal::BigDecimal;
use bt_domain::Prices;
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;
use std::time::Duration;

const BLOCK_NUMBER: &str = "subnet_price.block_number";
const PRICE: &str = "subnet_price.price";
const TAO_RESERVE: &str = "subnet_price.tao_reserve";
const ALPHA_RESERVE: &str = "subnet_price.alpha_reserve";
const ALPHA_OUT: &str = "subnet_price.alpha_out";

/// Writes one row per price point of the batch in the caller's transaction.
/// A row that already exists is kept. The caller commits.
pub async fn insert_prices(tx: &mut PgTransaction<'_>, batch: &[Prices]) -> Result<(), StoreError> {
    let cols = columns(batch)?;
    sqlx::query!(
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         SELECT * FROM UNNEST( \
             $1::timestamptz[], $2::integer[], $3::integer[], $4::bigint[], \
             $5::bigint[], $6::bigint[], $7::bigint[], $8::numeric[]) \
         ON CONFLICT (netuid, ts) DO NOTHING",
        &cols.ts,
        &cols.block_number,
        &cols.netuid,
        &cols.price,
        &cols.tao_reserve,
        &cols.alpha_reserve,
        &cols.alpha_out,
        &cols.lifetime_volume,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("subnet_price"))?;

    Ok(())
}

impl Store {
    /// The age past which the retention policy of `subnet_price` drops a row. `None` when the
    /// table has no policy.
    pub async fn price_retention(&self) -> Result<Option<Duration>, StoreError> {
        let secs = sqlx::query_scalar!(
            "SELECT EXTRACT(EPOCH FROM (config->>'drop_after')::interval)::bigint \
             FROM timescaledb_information.jobs \
             WHERE proc_name = 'policy_retention' AND hypertable_name = 'subnet_price'",
        )
        .fetch_optional(&self.pool)
        .await?
        .flatten();

        secs.map(|secs| fit("subnet_price retention", secs).map(Duration::from_secs))
            .transpose()
    }

    /// Counts the blocks from the oldest block in `subnet_price` to the `prices` checkpoint's
    /// `last_block` that have no row. 0 when the table holds no row at or below `last_block`, or
    /// the job has no checkpoint, because the range to check is then empty.
    pub async fn missing_price_blocks(&self) -> Result<u64, StoreError> {
        // A `SELECT DISTINCT` subquery hashes. `count(DISTINCT block_number)` sorts on disk.
        let missing = sqlx::query_scalar!(
            "SELECT (max(cp.last_block) - min(d.b) + 1 - count(*))::bigint \
             FROM (SELECT DISTINCT block_number AS b FROM subnet_price) d, checkpoint cp \
             WHERE cp.worker = 'prices' AND d.b <= cp.last_block",
        )
        .fetch_one(&self.pool)
        .await?;

        missing.map_or(Ok(0), |n| fit("missing price blocks", n))
    }
}

#[derive(Default)]
struct PriceCols {
    ts: Vec<DateTime<Utc>>,
    block_number: Vec<i32>,
    netuid: Vec<i32>,
    price: Vec<i64>,
    tao_reserve: Vec<i64>,
    alpha_reserve: Vec<i64>,
    alpha_out: Vec<i64>,
    lifetime_volume: Vec<BigDecimal>,
}

/// `UNNEST` pads a short array with NULL instead of failing.
fn columns(batch: &[Prices]) -> Result<PriceCols, StoreError> {
    let mut cols = PriceCols::default();
    for block in batch {
        let block_number = block_to_column(BLOCK_NUMBER, block.state.at.number)?;
        for point in &block.points {
            cols.ts.push(block.state.ts.0);
            cols.block_number.push(block_number);
            cols.netuid.push(i32::from(point.netuid.get()));
            cols.price.push(amount_to_column(PRICE, point.price.get())?);
            cols.tao_reserve
                .push(amount_to_column(TAO_RESERVE, point.tao_reserve.get())?);
            cols.alpha_reserve
                .push(amount_to_column(ALPHA_RESERVE, point.alpha_reserve)?);
            cols.alpha_out
                .push(amount_to_column(ALPHA_OUT, point.alpha_out)?);
            cols.lifetime_volume
                .push(BigDecimal::from(point.lifetime_volume));
        }
    }

    let rows = cols.ts.len();
    assert!(
        [
            cols.block_number.len(),
            cols.netuid.len(),
            cols.price.len(),
            cols.tao_reserve.len(),
            cols.alpha_reserve.len(),
            cols.alpha_out.len(),
            cols.lifetime_volume.len(),
        ]
        .iter()
        .all(|&len| len == rows),
        "price column arrays differ in length"
    );

    Ok(cols)
}
