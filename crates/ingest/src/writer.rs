//! The write stage: the one task that commits a job's rows and its checkpoint.

use crate::{Job, RunnerError, ToWriter};
use bt_domain::BlockNumber;
use bt_store::{CheckpointUpdate, Store, StoreError, commit_checkpoint};
use std::slice;
use std::sync::Arc;
use tokio::sync::mpsc;

/// Commits each block that arrives on `rx`, in the order it arrives, until `ToWriter::End`.
///
/// A channel that closes before `End` is `RunnerError::UpstreamClosed`, after every block that
/// arrived is committed, so a run never ends as a success with part of its range missing.
pub async fn write_stage<J: Job>(
    job: Arc<J>,
    store: Store,
    mut rx: mpsc::Receiver<ToWriter<J::Rows>>,
) -> Result<(), RunnerError> {
    loop {
        match rx.recv().await {
            Some(ToWriter::Rows(n, rows)) => {
                commit_batch(&*job, &store, n, slice::from_ref(&rows)).await?;
            }
            Some(ToWriter::End) => return Ok(()),
            None => return Err(RunnerError::UpstreamClosed),
        }
    }
}

/// Writes `batch` and moves the checkpoint to `last`, the batch's last block, in one
/// transaction. An empty batch begins no transaction.
async fn commit_batch<J: Job>(
    job: &J,
    store: &Store,
    last: BlockNumber,
    batch: &[J::Rows],
) -> Result<(), RunnerError> {
    let Some(newest) = batch.last() else {
        return Ok(());
    };

    let mut tx = store.begin().await?;
    job.write(&mut tx, batch).await?;
    let cp = CheckpointUpdate {
        worker: J::NAME,
        last_block: last,
        last_block_ts: J::block_ts(newest),
        // Step 29 gives the writer the head. Until then the newest block it knows is finalized
        // is the one it commits.
        target_block: last,
        blocks_per_sec: 0.0,
    };
    commit_checkpoint(&mut tx, cp).await?;
    tx.commit().await.map_err(StoreError::from)?;

    Ok(())
}
