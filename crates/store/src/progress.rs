//! The `chain_head` row.

use crate::column::{block_from_column, block_to_column};
use crate::{Store, StoreError};
use bt_domain::{Head, Timestamp};

const FINALIZED_BLOCK: &str = "chain_head.finalized_block";

impl Store {
    /// Writes the one `chain_head` row, replacing the previous head unless that one is higher.
    /// Returns `false` when it kept a higher head, which a node that lags behind an earlier one
    /// reports.
    pub async fn upsert_chain_head(&self, head: &Head) -> Result<bool, StoreError> {
        let block = block_to_column(FINALIZED_BLOCK, head.number)?;
        let written = sqlx::query!(
            "INSERT INTO chain_head (id, finalized_block, finalized_ts) VALUES (1, $1, $2) \
             ON CONFLICT (id) DO UPDATE SET \
                 finalized_block = EXCLUDED.finalized_block, \
                 finalized_ts = EXCLUDED.finalized_ts, \
                 updated_at = now() \
             WHERE chain_head.finalized_block <= EXCLUDED.finalized_block",
            block,
            head.ts.0,
        )
        .execute(&self.pool)
        .await?;

        Ok(written.rows_affected() == 1)
    }

    /// Reads the head the tracker last wrote, or `None` before its first write.
    pub async fn chain_head(&self) -> Result<Option<Head>, StoreError> {
        let row = sqlx::query!("SELECT finalized_block, finalized_ts FROM chain_head WHERE id = 1")
            .fetch_optional(&self.pool)
            .await?;

        row.map(|row| {
            Ok(Head {
                number: block_from_column(FINALIZED_BLOCK, row.finalized_block)?,
                ts: Timestamp(row.finalized_ts),
            })
        })
        .transpose()
    }
}
