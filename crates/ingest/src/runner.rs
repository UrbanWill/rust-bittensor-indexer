//! Indexing a fixed range of blocks, and the per-block work every runner shares.

use crate::{Job, RunnerError};
use bt_chain::{BlockSource, Chain};
use bt_domain::{BlockNumber, Mode};
use bt_store::{CheckpointUpdate, Store, StoreError, commit_checkpoint};
use std::ops::RangeInclusive;
use std::slice;

/// Indexes `job` at each block its schedule selects in `range`, in order, and returns once the
/// last block is committed. On its first run the job starts at the range's first block. A later
/// run continues from the job's checkpoint.
pub async fn run_range<J: Job, S: BlockSource>(
    job: J,
    chain: Chain<S>,
    store: &Store,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let (first, last) = range.into_inner();
    store
        .create_checkpoint(J::NAME, Mode::Backfill, first)
        .await?;
    let from = store.checkpoint(J::NAME).await?.last_block;
    index_through(&job, &chain, store, from, last).await?;

    Ok(())
}

/// Indexes each block that `job` schedules after `from` up to `target`, in order, and returns the
/// later of `from` and `target`, the last block covered.
pub(crate) async fn index_through<J: Job, S: BlockSource>(
    job: &J,
    chain: &Chain<S>,
    store: &Store,
    from: BlockNumber,
    target: BlockNumber,
) -> Result<BlockNumber, RunnerError> {
    let mut last = from;
    while let Some(n) = last.next().filter(|&n| n <= target) {
        if job.schedule().selects(n) {
            index_block(job, chain, store, n, target).await?;
        }
        last = n;
    }

    Ok(last)
}

/// Reads block `n` from the node, then commits its rows and the checkpoint in one transaction.
/// `target` is the block the run is working toward.
async fn index_block<J: Job, S: BlockSource>(
    job: &J,
    chain: &Chain<S>,
    store: &Store,
    n: BlockNumber,
    target: BlockNumber,
) -> Result<(), RunnerError> {
    let at = chain.block_ref(n).await?;
    let rows = job.read(chain, at).await?;

    let mut tx = store.begin().await?;
    job.write(&mut tx, slice::from_ref(&rows)).await?;
    let cp = CheckpointUpdate {
        worker: J::NAME,
        last_block: n,
        last_block_ts: J::block_ts(&rows),
        target_block: target,
        blocks_per_sec: 0.0,
    };
    commit_checkpoint(&mut tx, cp).await?;
    tx.commit().await.map_err(StoreError::from)?;

    Ok(())
}
