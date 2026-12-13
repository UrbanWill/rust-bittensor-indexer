//! The `basket_snapshot` rows.

use crate::StoreError;
use crate::column::{amount_to_column, block_to_column};
use crate::wrote;
use bigdecimal::BigDecimal;
use bt_domain::Baskets;
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;

const BLOCK_NUMBER: &str = "basket_snapshot.block_number";
const NAV_TAO: &str = "basket_snapshot.nav_tao";

/// Writes one row per basket of the batch in the caller's transaction. A row that already exists
/// is kept. The caller commits.
///
/// A basket with no `rate_bits` writes no row, because its block's executing spec does not
/// declare `BasketRate`. A block whose spec does not declare the baskets writes none.
pub async fn insert_basket_snapshots(
    tx: &mut PgTransaction<'_>,
    batch: &[Baskets],
) -> Result<(), StoreError> {
    let cols = columns(batch)?;
    sqlx::query!(
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         SELECT * FROM UNNEST( \
             $1::timestamptz[], $2::integer[], $3::bytea[], $4::numeric[], $5::numeric[], \
             $6::bigint[]) \
         ON CONFLICT (hotkey, ts) DO NOTHING",
        &cols.ts,
        &cols.block_number,
        &cols.hotkey,
        &cols.rate_bits,
        &cols.shares,
        &cols.nav_tao,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("basket_snapshot"))?;

    Ok(())
}

#[derive(Default)]
struct BasketCols {
    ts: Vec<DateTime<Utc>>,
    block_number: Vec<i32>,
    hotkey: Vec<Vec<u8>>,
    rate_bits: Vec<BigDecimal>,
    shares: Vec<BigDecimal>,
    nav_tao: Vec<i64>,
}

/// `UNNEST` pads a short array with NULL instead of failing.
fn columns(batch: &[Baskets]) -> Result<BasketCols, StoreError> {
    let mut cols = BasketCols::default();
    for block in batch {
        let block_number = block_to_column(BLOCK_NUMBER, block.state.at.number)?;
        for basket in block.baskets.present().into_iter().flatten() {
            let Some(rate_bits) = basket.rate_bits else {
                continue;
            };
            cols.ts.push(block.state.ts.0);
            cols.block_number.push(block_number);
            cols.hotkey.push(basket.hotkey.bytes().to_vec());
            cols.rate_bits.push(BigDecimal::from(rate_bits));
            cols.shares.push(BigDecimal::from(basket.shares));
            cols.nav_tao
                .push(amount_to_column(NAV_TAO, basket.nav_tao.get())?);
        }
    }

    let rows = cols.ts.len();
    assert!(
        [
            cols.block_number.len(),
            cols.hotkey.len(),
            cols.rate_bits.len(),
            cols.shares.len(),
            cols.nav_tao.len(),
        ]
        .iter()
        .all(|&len| len == rows),
        "basket_snapshot column arrays differ in length"
    );

    Ok(cols)
}
