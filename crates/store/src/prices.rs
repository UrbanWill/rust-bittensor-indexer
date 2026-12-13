//! The `subnet_price` rows.

use crate::column::{
    alpha_to_column, block_from_column, block_to_column, fit, rao_sum_to_column, rao_to_column,
};
use crate::{Store, StoreError, wrote};
use bigdecimal::BigDecimal;
use bt_domain::{BlockNumber, Prices, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;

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

/// The blocks of `prices` that a gap check has looked at: up to `block`, whose chain time is `ts`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scanned {
    /// The last block looked at, the `prices` checkpoint's `last_block` at the time.
    pub block: BlockNumber,
    /// The chain time of `block`. `None` when the checkpoint held none, as after
    /// `checkpoint set` until the next commit.
    pub ts: Option<Timestamp>,
}

/// What one gap check found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PriceGaps {
    /// The blocks in the range looked at that have no row.
    pub missing: u64,
    /// The lowest of them.
    pub first_missing: Option<BlockNumber>,
    /// Where the next check goes on from. The `after` of the call when there was nothing new
    /// to look at.
    pub scanned: Option<Scanned>,
}

impl Store {
    /// Counts the blocks of `prices` that have no row in `subnet_price`, up to the job's
    /// `last_block`.
    ///
    /// With `after`, it looks only at the blocks after `after.block`, and at the rows no older
    /// than `after.ts`, so its cost follows the blocks committed since then and not the size of
    /// the table. An `after` below the block before `start_block` is ignored. Without it, it looks from the oldest stored block at or after the job's
    /// `start_block`, because retention has dropped the rows below that. A row below
    /// `start_block` is left from before a `checkpoint reset` and is not part of the history.
    ///
    /// No row to look at, or no checkpoint, finds nothing and leaves `after` as it is.
    pub async fn price_gaps(&self, after: Option<Scanned>) -> Result<PriceGaps, StoreError> {
        let cp = match self.checkpoint("prices").await {
            Ok(cp) => cp,
            Err(StoreError::NotFound) => {
                return Ok(PriceGaps {
                    missing: 0,
                    first_missing: None,
                    scanned: after,
                });
            }
            Err(err) => return Err(err),
        };
        // A skip past retention moves `start_block` past the last check, and the blocks between
        // are not part of the history, so the check looks again from the new start.
        let after =
            after.filter(|seen| seen.block.next().is_none_or(|next| next >= cp.start_block));
        let nothing = PriceGaps {
            missing: 0,
            first_missing: None,
            scanned: after,
        };
        let from = match after {
            Some(seen) => match seen.block.next() {
                Some(next) => next,
                None => return Ok(nothing),
            },
            None => cp.start_block,
        };
        if cp.last_block < from {
            return Ok(nothing);
        }
        // A `SELECT DISTINCT` subquery hashes. `count(DISTINCT block_number)` sorts on disk.
        let row = sqlx::query!(
            r#"WITH d AS MATERIALIZED (
                   SELECT DISTINCT block_number AS b FROM subnet_price
                   WHERE ts >= COALESCE($3::timestamptz, '-infinity') AND block_number BETWEEN $1 AND $2)
               SELECT count(s.b) AS "missing!", min(s.b) AS first_missing
               FROM (SELECT CASE WHEN $4::boolean THEN $1::integer ELSE min(b) END AS lo FROM d) r,
                    generate_series(r.lo, $2::integer) s(b)
               WHERE NOT EXISTS (SELECT 1 FROM d WHERE d.b = s.b)"#,
            block_to_column(BLOCK_NUMBER, from)?,
            block_to_column(BLOCK_NUMBER, cp.last_block)?,
            after.and_then(|seen| seen.ts).map(|ts| ts.0),
            after.is_some(),
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(PriceGaps {
            missing: fit("missing price blocks", row.missing)?,
            first_missing: row
                .first_missing
                .map(|b| block_from_column(BLOCK_NUMBER, b))
                .transpose()?,
            scanned: Some(Scanned {
                block: cp.last_block,
                ts: cp.last_block_ts,
            }),
        })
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
            cols.price.push(rao_to_column(PRICE, point.price)?);
            cols.tao_reserve
                .push(rao_to_column(TAO_RESERVE, point.tao_reserve)?);
            cols.alpha_reserve
                .push(alpha_to_column(ALPHA_RESERVE, point.alpha_reserve)?);
            cols.alpha_out
                .push(alpha_to_column(ALPHA_OUT, point.alpha_out)?);
            cols.lifetime_volume
                .push(rao_sum_to_column(point.lifetime_volume));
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
