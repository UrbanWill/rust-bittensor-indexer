//! The `checkpoint` rows.

use crate::column::{block_from_column, block_to_column};
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, Checkpoint, Mode, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;

const START_BLOCK: &str = "checkpoint.start_block";
const LAST_BLOCK: &str = "checkpoint.last_block";
const TARGET_BLOCK: &str = "checkpoint.target_block";

/// What one commit writes to a job's checkpoint row.
#[derive(Clone, Copy, Debug)]
pub struct CheckpointUpdate {
    /// The job's name.
    pub worker: &'static str,
    /// The last block of the commit.
    pub last_block: BlockNumber,
    /// The chain time of `last_block`.
    pub last_block_ts: Timestamp,
    /// The finalized head when the commit happens.
    pub target_block: BlockNumber,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
}

/// Moves the job's row to `cp.last_block` in the caller's transaction. A block at or below the
/// row's `last_block` changes nothing, so a replayed commit cannot move the row back.
pub async fn commit_checkpoint(
    tx: &mut PgTransaction<'_>,
    cp: CheckpointUpdate,
) -> Result<(), StoreError> {
    sqlx::query!(
        "UPDATE checkpoint SET \
             last_block = $2, last_block_ts = $3, target_block = $4, blocks_per_sec = $5, \
             updated_at = now() \
         WHERE worker = $1 AND last_block < $2",
        cp.worker,
        block_to_column(LAST_BLOCK, cp.last_block)?,
        cp.last_block_ts.0,
        block_to_column(TARGET_BLOCK, cp.target_block)?,
        cp.blocks_per_sec,
    )
    .execute(&mut **tx)
    .await?;

    Ok(())
}

impl Store {
    /// Creates the job's row on its first run, with nothing committed before `start_block`.
    /// A row that exists is kept, so a restart never moves `start_block`.
    pub async fn create_checkpoint(
        &self,
        worker: &str,
        mode: Mode,
        start_block: BlockNumber,
    ) -> Result<(), StoreError> {
        sqlx::query!(
            "INSERT INTO checkpoint \
                 (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
             VALUES ($1, $2, $3, $3 - 1, to_timestamp(0), $3 - 1, 0) \
             ON CONFLICT (worker) DO NOTHING",
            worker,
            mode.as_str(),
            block_to_column(START_BLOCK, start_block)?,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Reads the job's row. `StoreError::NotFound` when the job has never run.
    pub async fn checkpoint(&self, worker: &str) -> Result<Checkpoint, StoreError> {
        let row = sqlx::query_as!(
            CheckpointRow,
            "SELECT worker, mode, start_block, last_block, last_block_ts, target_block, \
                 blocks_per_sec, updated_at \
             FROM checkpoint WHERE worker = $1",
            worker,
        )
        .fetch_one(&self.pool)
        .await?;

        row.try_into()
    }

    /// Reads every job's row, ordered by worker.
    pub async fn checkpoints(&self) -> Result<Vec<Checkpoint>, StoreError> {
        let rows = sqlx::query_as!(
            CheckpointRow,
            "SELECT worker, mode, start_block, last_block, last_block_ts, target_block, \
                 blocks_per_sec, updated_at \
             FROM checkpoint ORDER BY worker",
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter().map(Checkpoint::try_from).collect()
    }
}

struct CheckpointRow {
    worker: String,
    mode: String,
    start_block: i32,
    last_block: i32,
    last_block_ts: DateTime<Utc>,
    target_block: i32,
    blocks_per_sec: f32,
    updated_at: DateTime<Utc>,
}

impl TryFrom<CheckpointRow> for Checkpoint {
    type Error = StoreError;

    /// The column's `CHECK` admits only the two modes, so an unknown one is a decode failure,
    /// as sqlx reports for any column it cannot read.
    fn try_from(row: CheckpointRow) -> Result<Self, StoreError> {
        let mode = row
            .mode
            .parse::<Mode>()
            .map_err(|err| sqlx::Error::ColumnDecode {
                index: "mode".to_owned(),
                source: Box::new(err),
            })?;

        Ok(Checkpoint {
            worker: row.worker,
            mode,
            start_block: block_from_column(START_BLOCK, row.start_block)?,
            last_block: block_from_column(LAST_BLOCK, row.last_block)?,
            last_block_ts: Timestamp(row.last_block_ts),
            target_block: block_from_column(TARGET_BLOCK, row.target_block)?,
            blocks_per_sec: row.blocks_per_sec,
            updated_at: Timestamp(row.updated_at),
        })
    }
}
