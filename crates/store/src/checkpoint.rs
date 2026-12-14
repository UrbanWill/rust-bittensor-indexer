//! The `checkpoint` rows.

use crate::column::{block_from_column, block_to_column, checkpoint};
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, Checkpoint, JobName, JobStart, Start, Timestamp};
use chrono::{DateTime, Utc};
use sqlx::PgTransaction;
use std::cmp::Ordering;

macro_rules! select_checkpoints {
    ($tail:tt $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            CheckpointRow,
            "SELECT worker, start_setting, start_block, start_block_ts, last_block, \
                 last_block_ts, target_block, blocks_per_sec, updated_at \
             FROM checkpoint " + $tail
            $(, $arg)*
        )
    };
}

pub(crate) fn job_start(
    start_block: Option<i32>,
    start_block_ts: Option<DateTime<Utc>>,
) -> Result<Option<JobStart>, StoreError> {
    let (Some(block), Some(ts)) = (start_block, start_block_ts) else {
        return Ok(None);
    };

    Ok(Some(JobStart {
        block: block_from_column(checkpoint::START_BLOCK, block)?,
        ts: Timestamp(ts),
    }))
}

/// What one commit writes to a job's checkpoint row.
#[derive(Clone, Copy, Debug)]
pub struct CheckpointUpdate {
    /// The job's name.
    pub worker: &'static str,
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
/// ends at `cp.last_block`. Call it before the batch writes any row.
///
/// - `Some` when the row is below `cp.last_block`: advance it and write the batch.
/// - `None` when the row is at `cp.last_block`: the batch is already committed.
/// - `StoreError::StaleCommit` when the row is above `cp.last_block`.
/// - `StoreError::NotFound` when the job has no row.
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
    let stored = block_from_column(checkpoint::LAST_BLOCK, stored)?;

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
    /// Moves the row to the batch's last block, never back. The job's first commit also sets
    /// `start_block_ts` to the batch's `first_block_ts`.
    pub async fn advance(self, tx: &mut PgTransaction<'_>) -> Result<(), StoreError> {
        let cp = self.0;
        sqlx::query!(
            "UPDATE checkpoint SET \
                 last_block = $2, last_block_ts = $3, target_block = $4, blocks_per_sec = $5, \
                 updated_at = now(), \
                 start_block_ts = CASE WHEN last_block < start_block THEN $6 \
                     ELSE COALESCE(start_block_ts, $6) END \
             WHERE worker = $1 AND last_block < $2",
            cp.worker,
            block_to_column(checkpoint::LAST_BLOCK, cp.last_block)?,
            cp.last_block_ts.0,
            block_to_column(checkpoint::TARGET_BLOCK, cp.target_block)?,
            cp.blocks_per_sec,
            cp.first_block_ts.0,
        )
        .execute(&mut **tx)
        .await?;

        Ok(())
    }
}

impl Store {
    /// Creates the job's row with nothing committed, at `start_block` with `start` as its
    /// setting. A row that exists is kept.
    pub async fn create_checkpoint(
        &self,
        worker: &str,
        start_block: BlockNumber,
        start: Start,
    ) -> Result<(), StoreError> {
        sqlx::query!(
            "INSERT INTO checkpoint \
                 (worker, start_block, last_block, last_block_ts, target_block, \
                  blocks_per_sec, start_setting) \
             VALUES ($1, $2, $2 - 1, NULL, NULL, 0, $3) \
             ON CONFLICT (worker) DO NOTHING",
            worker,
            block_to_column(checkpoint::START_BLOCK, start_block)?,
            start.to_string(),
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Gives the job's row the start setting `start` when the row holds none, as a row from
    /// before the setting was stored does. Returns whether it changed the row.
    pub async fn adopt_start(&self, worker: &str, start: Start) -> Result<bool, StoreError> {
        let adopted = sqlx::query!(
            "UPDATE checkpoint SET start_setting = $2 \
             WHERE worker = $1 AND start_setting IS NULL",
            worker,
            start.to_string(),
        )
        .execute(&self.pool)
        .await?;

        Ok(adopted.rows_affected() > 0)
    }

    /// Deletes the job's row, keeping the rows it stored. Returns whether a row existed.
    pub async fn delete_checkpoint(&self, worker: &str) -> Result<bool, StoreError> {
        let deleted = sqlx::query!("DELETE FROM checkpoint WHERE worker = $1", worker)
            .execute(&self.pool)
            .await?;

        Ok(deleted.rows_affected() > 0)
    }

    /// Moves the job's `last_block` back to `to`, which is below it and not below the block
    /// before `start_block`. Returns whether the row moved. The row loses its `last_block_ts`,
    /// and below `start_block` also its `target_block` and `start_block_ts`.
    pub async fn rewind_checkpoint(
        &self,
        worker: &str,
        to: BlockNumber,
    ) -> Result<bool, StoreError> {
        let moved = sqlx::query!(
            "UPDATE checkpoint \
             SET last_block = $2, last_block_ts = NULL, \
                 target_block = CASE WHEN $2 < start_block THEN NULL ELSE target_block END, \
                 start_block_ts = CASE WHEN $2 < start_block THEN NULL ELSE start_block_ts END \
             WHERE worker = $1 AND $2 < last_block AND $2 >= start_block - 1",
            worker,
            block_to_column(checkpoint::LAST_BLOCK, to)?,
        )
        .execute(&self.pool)
        .await?;

        Ok(moved.rows_affected() > 0)
    }

    /// Moves the job's history to start at `start_block`, above its next block, with nothing
    /// committed. The stored rows stay. Returns whether the row moved.
    pub async fn skip_to(
        &self,
        worker: &str,
        start_block: BlockNumber,
    ) -> Result<bool, StoreError> {
        let moved = sqlx::query!(
            "UPDATE checkpoint \
             SET start_block = $2, last_block = $2 - 1, last_block_ts = NULL, \
                 target_block = NULL, start_block_ts = NULL \
             WHERE worker = $1 AND last_block < $2 - 1",
            worker,
            block_to_column(checkpoint::START_BLOCK, start_block)?,
        )
        .execute(&self.pool)
        .await?;

        Ok(moved.rows_affected() > 0)
    }

    /// Records whether `ingest` runs each job, `jobs.<name>.enabled`, for the readers that do
    /// not load its settings.
    pub async fn set_jobs_enabled(&self, jobs: &[(JobName, bool)]) -> Result<(), StoreError> {
        let (workers, enabled): (Vec<String>, Vec<bool>) = jobs
            .iter()
            .map(|(job, enabled)| (job.as_str().to_owned(), *enabled))
            .unzip();
        sqlx::query!(
            "INSERT INTO job (worker, enabled) SELECT * FROM UNNEST($1::text[], $2::boolean[]) \
             ON CONFLICT (worker) DO UPDATE \
             SET enabled = EXCLUDED.enabled, updated_at = now()",
            &workers,
            &enabled,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// The jobs of this binary that the last start of `ingest` did not run, ordered by worker.
    pub async fn disabled_jobs(&self) -> Result<Vec<JobName>, StoreError> {
        let workers =
            sqlx::query_scalar!("SELECT worker FROM job WHERE NOT enabled ORDER BY worker")
                .fetch_all(&self.pool)
                .await?;

        Ok(workers
            .iter()
            .filter_map(|worker| JobName::of(worker))
            .collect())
    }

    /// Reads the job's row. `StoreError::NotFound` when the job has never run.
    pub async fn checkpoint(&self, worker: &str) -> Result<Checkpoint, StoreError> {
        let row = select_checkpoints!("WHERE worker = $1", worker)
            .fetch_one(&mut *self.conn().await?)
            .await?;

        row.try_into()
    }

    /// Reads every job's row, ordered by worker.
    pub async fn checkpoints(&self) -> Result<Vec<Checkpoint>, StoreError> {
        let rows = select_checkpoints!("ORDER BY worker")
            .fetch_all(&mut *self.conn().await?)
            .await?;

        rows.into_iter().map(Checkpoint::try_from).collect()
    }
}

struct CheckpointRow {
    worker: String,
    start_setting: Option<String>,
    start_block: i32,
    start_block_ts: Option<DateTime<Utc>>,
    last_block: i32,
    last_block_ts: Option<DateTime<Utc>>,
    target_block: Option<i32>,
    blocks_per_sec: f32,
    updated_at: DateTime<Utc>,
}

impl TryFrom<CheckpointRow> for Checkpoint {
    type Error = StoreError;

    fn try_from(row: CheckpointRow) -> Result<Self, StoreError> {
        let start = row
            .start_setting
            .map(|text| text.parse::<Start>())
            .transpose()
            .map_err(|err| sqlx::Error::ColumnDecode {
                index: "start_setting".to_owned(),
                source: Box::new(err),
            })?;

        Ok(Checkpoint {
            worker: row.worker,
            start,
            start_block: block_from_column(checkpoint::START_BLOCK, row.start_block)?,
            start_block_ts: row.start_block_ts.map(Timestamp),
            last_block: block_from_column(checkpoint::LAST_BLOCK, row.last_block)?,
            last_block_ts: row.last_block_ts.map(Timestamp),
            target_block: row
                .target_block
                .map(|block| block_from_column(checkpoint::TARGET_BLOCK, block))
                .transpose()?,
            blocks_per_sec: row.blocks_per_sec,
            updated_at: Timestamp(row.updated_at),
        })
    }
}
