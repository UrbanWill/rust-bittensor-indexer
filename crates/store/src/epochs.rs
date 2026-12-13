//! The `subnet_epoch` and `epoch_dividend` rows.

use crate::StoreError;
use crate::column::{amount_to_column, block_to_column};
use crate::wrote;
use bt_domain::Epochs;
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;

const EPOCH_BLOCK_NUMBER: &str = "subnet_epoch.block_number";
const BLOCK_NUMBER: &str = "epoch_dividend.block_number";
const DIVIDEND: &str = "epoch_dividend.dividend";
const STAKE_AT_EPOCH: &str = "epoch_dividend.stake_at_epoch";

/// Writes one row per dividend of the batch in the caller's transaction. A row that already
/// exists is kept. The caller commits.
///
/// A dividend with no `stake_at_epoch` is `StoreError::Missing`, which names its block, and the
/// batch writes nothing.
pub async fn insert_epoch_dividends(
    tx: &mut PgTransaction<'_>,
    batch: &[Epochs],
) -> Result<(), StoreError> {
    let cols = columns(batch)?;
    sqlx::query!(
        "INSERT INTO epoch_dividend \
             (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         SELECT * FROM UNNEST( \
             $1::timestamptz[], $2::integer[], $3::integer[], $4::bytea[], \
             $5::bigint[], $6::bigint[]) \
         ON CONFLICT (netuid, hotkey, ts) DO NOTHING",
        &cols.ts,
        &cols.block_number,
        &cols.netuid,
        &cols.hotkey,
        &cols.dividend,
        &cols.stake_at_epoch,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("epoch_dividend"))?;

    Ok(())
}

/// Writes one row per epoch that a subnet ran in the batch, in the caller's transaction. A row
/// that already exists is kept. A block whose spec does not declare the epochs writes none. The
/// caller commits.
pub async fn insert_subnet_epochs(
    tx: &mut PgTransaction<'_>,
    batch: &[Epochs],
) -> Result<(), StoreError> {
    let mut ts: Vec<DateTime<Utc>> = Vec::new();
    let mut block_number = Vec::new();
    let mut netuid = Vec::new();
    for block in batch {
        let number = block_to_column(EPOCH_BLOCK_NUMBER, block.state.at.number)?;
        for ran in block.ran_epoch.present().into_iter().flatten() {
            ts.push(block.state.ts.0);
            block_number.push(number);
            netuid.push(i32::from(ran.get()));
        }
    }
    sqlx::query!(
        "INSERT INTO subnet_epoch (ts, block_number, netuid) \
         SELECT * FROM UNNEST($1::timestamptz[], $2::integer[], $3::integer[]) \
         ON CONFLICT (netuid, ts) DO NOTHING",
        &ts,
        &block_number,
        &netuid,
    )
    .execute(&mut **tx)
    .await
    .map(wrote("subnet_epoch"))?;

    Ok(())
}

#[derive(Default)]
struct DividendCols {
    ts: Vec<DateTime<Utc>>,
    block_number: Vec<i32>,
    netuid: Vec<i32>,
    hotkey: Vec<Vec<u8>>,
    dividend: Vec<i64>,
    stake_at_epoch: Vec<i64>,
}

/// `UNNEST` pads a short array with NULL instead of failing.
fn columns(batch: &[Epochs]) -> Result<DividendCols, StoreError> {
    let mut cols = DividendCols::default();
    for block in batch {
        let number = block.state.at.number;
        let block_number = block_to_column(BLOCK_NUMBER, number)?;
        for d in &block.dividends {
            let stake = d.stake_at_epoch.ok_or(StoreError::Missing {
                column: STAKE_AT_EPOCH,
                block: number,
            })?;
            cols.ts.push(block.state.ts.0);
            cols.block_number.push(block_number);
            cols.netuid.push(i32::from(d.netuid.get()));
            cols.hotkey.push(d.hotkey.bytes().to_vec());
            cols.dividend.push(amount_to_column(DIVIDEND, d.dividend)?);
            cols.stake_at_epoch
                .push(amount_to_column(STAKE_AT_EPOCH, stake)?);
        }
    }

    let rows = cols.ts.len();
    assert!(
        [
            cols.block_number.len(),
            cols.netuid.len(),
            cols.hotkey.len(),
            cols.dividend.len(),
            cols.stake_at_epoch.len(),
        ]
        .iter()
        .all(|&len| len == rows),
        "epoch_dividend column arrays differ in length"
    );

    Ok(cols)
}
