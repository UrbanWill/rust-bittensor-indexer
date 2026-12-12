//! The `checkpoint` rows.

use crate::column::{block_from_column, block_to_column};
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, Checkpoint, Mode, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;
use std::cmp::Ordering;

const START_BLOCK: &str = "checkpoint.start_block";
const LAST_BLOCK: &str = "checkpoint.last_block";
const TARGET_BLOCK: &str = "checkpoint.target_block";

/// What one commit writes to a job's checkpoint row.
#[derive(Clone, Copy, Debug)]
pub struct CheckpointUpdate {
    /// The job's name.
    pub worker: &'static str,
    /// The job's mode once the commit is made.
    pub mode: Mode,
    /// The last block of the commit.
    pub last_block: BlockNumber,
    /// The chain time of `last_block`.
    pub last_block_ts: Timestamp,
    /// The chain time of the first block of the commit.
    pub first_block_ts: Timestamp,
    /// The finalized head when the commit happens.
    pub target_block: BlockNumber,
    /// Blocks of chain covered per second.
    pub blocks_per_sec: f32,
}

/// A job's checkpoint row that `lock_checkpoint` locked for a batch the row does not hold yet.
#[derive(Debug)]
#[must_use = "a locked checkpoint moves only when `advance` is called"]
pub struct LockedCheckpoint(CheckpointUpdate);

/// Locks the job's row until the caller's transaction ends, and compares it with the batch that
/// ends at `cp.last_block`. It must be the first statement of the transaction, so that no row of
/// the batch is written before the comparison.
///
/// - `Some` when the row is below `cp.last_block`. The caller writes the batch's rows and then
///   calls `LockedCheckpoint::advance`.
/// - `None` when the row is at `cp.last_block`. An earlier attempt committed this batch and its
///   reply was lost, so the caller writes nothing.
/// - `StoreError::StaleCommit` when the row is above `cp.last_block`. Another process has
///   committed newer blocks of the job, and this batch would put older rows over them.
/// - `StoreError::NotFound` when the job has no row.
///
/// The lock makes a second commit of the same job wait for this one, so the second compares
/// with the row this one leaves.
pub async fn lock_checkpoint(
    tx: &mut PgTransaction<'_>,
    cp: CheckpointUpdate,
) -> Result<Option<LockedCheckpoint>, StoreError> {
    let stored = sqlx::query_scalar!(
        "SELECT last_block FROM checkpoint WHERE worker = $1 FOR UPDATE",
        cp.worker,
    )
    .fetch_one(&mut **tx)
    .await?;
    let stored = block_from_column(LAST_BLOCK, stored)?;

    match stored.cmp(&cp.last_block) {
        Ordering::Less => Ok(Some(LockedCheckpoint(cp))),
        Ordering::Equal => Ok(None),
        Ordering::Greater => Err(StoreError::StaleCommit {
            worker: cp.worker,
            stored,
            batch: cp.last_block,
        }),
    }
}

impl LockedCheckpoint {
    /// Moves the row to the batch's last block, in the transaction that locked it. The statement
    /// itself never moves a row back.
    ///
    /// The job's first commit also sets `start_block_ts`, to the batch's `first_block_ts`. No
    /// later commit changes it.
    pub async fn advance(self, tx: &mut PgTransaction<'_>) -> Result<(), StoreError> {
        let cp = self.0;
        sqlx::query!(
            "UPDATE checkpoint SET \
                 last_block = $2, last_block_ts = $3, target_block = $4, blocks_per_sec = $5, \
                 mode = $6, updated_at = now(), \
                 start_block_ts = CASE WHEN last_block < start_block THEN $7 ELSE start_block_ts END \
             WHERE worker = $1 AND last_block < $2",
            cp.worker,
            block_to_column(LAST_BLOCK, cp.last_block)?,
            cp.last_block_ts.0,
            block_to_column(TARGET_BLOCK, cp.target_block)?,
            cp.blocks_per_sec,
            cp.mode.as_str(),
            cp.first_block_ts.0,
        )
        .execute(&mut **tx)
        .await?;

        Ok(())
    }
}

impl Store {
    /// Creates the job's row on its first run, with nothing committed before `start_block` and
    /// no `start_block_ts`. A row that exists is kept, so a restart never moves `start_block`.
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
            "SELECT worker, mode, start_block, start_block_ts, last_block, last_block_ts, \
                 target_block, blocks_per_sec, updated_at \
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
            "SELECT worker, mode, start_block, start_block_ts, last_block, last_block_ts, \
                 target_block, blocks_per_sec, updated_at \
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
    start_block_ts: Option<DateTime<Utc>>,
    last_block: i32,
    last_block_ts: DateTime<Utc>,
    target_block: i32,
    blocks_per_sec: f32,
    updated_at: DateTime<Utc>,
}

impl TryFrom<CheckpointRow> for Checkpoint {
    type Error = StoreError;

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
            start_block_ts: row.start_block_ts.map(Timestamp),
            last_block: block_from_column(LAST_BLOCK, row.last_block)?,
            last_block_ts: Timestamp(row.last_block_ts),
            target_block: block_from_column(TARGET_BLOCK, row.target_block)?,
            blocks_per_sec: row.blocks_per_sec,
            updated_at: Timestamp(row.updated_at),
        })
    }
}
