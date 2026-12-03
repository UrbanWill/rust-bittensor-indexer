//! The sequential live loop.

use crate::{Job, RunnerError};
use bt_chain::{BlockSource, Chain};
use bt_domain::{BlockNumber, Head, Mode};
use bt_store::{CheckpointUpdate, Store, StoreError, commit_checkpoint};
use std::slice;
use std::sync::Arc;
use tokio::sync::watch;

/// Indexes `job` at each block its schedule selects, in order, from its checkpoint up to the
/// head on `heads`, then waits for the next head. On its first run the job starts at the first
/// head it sees. Returns `Ok` once the sender of `heads` is gone.
pub async fn run_live<J: Job, S: BlockSource>(
    job: J,
    chain: Arc<Chain<S>>,
    store: Store,
    mut heads: watch::Receiver<Option<Head>>,
) -> Result<(), RunnerError> {
    let Some(mut head) = head_above(&mut heads, None).await else {
        return Ok(());
    };
    store.create_checkpoint(J::NAME, Mode::Live, head).await?;
    let mut last = store.checkpoint(J::NAME).await?.last_block;
    loop {
        while let Some(n) = last.next().filter(|&n| n <= head) {
            if job.schedule().selects(n) {
                index_block(&job, &chain, &store, n, head).await?;
            }
            last = n;
        }
        let Some(newer) = head_above(&mut heads, Some(head)).await else {
            return Ok(());
        };
        head = newer;
    }
}

/// Reads block `n` from the node, then commits its rows and the checkpoint in one transaction.
/// `head` is the head the loop is working toward.
async fn index_block<J: Job, S: BlockSource>(
    job: &J,
    chain: &Chain<S>,
    store: &Store,
    n: BlockNumber,
    head: BlockNumber,
) -> Result<(), RunnerError> {
    let at = chain.block_ref(n).await?;
    let rows = job.read(chain, at).await?;

    let mut tx = store.begin().await?;
    job.write(&mut tx, slice::from_ref(&rows)).await?;
    let cp = CheckpointUpdate {
        worker: J::NAME,
        last_block: n,
        last_block_ts: J::block_ts(&rows),
        target_block: head,
        blocks_per_sec: 0.0,
    };
    commit_checkpoint(&mut tx, cp).await?;
    tx.commit().await.map_err(StoreError::from)?;

    Ok(())
}

/// Waits until `heads` holds a head above `seen`, or any head when `seen` is `None`. `None` once
/// the sender is gone and the channel holds no such head.
async fn head_above(
    heads: &mut watch::Receiver<Option<Head>>,
    seen: Option<BlockNumber>,
) -> Option<BlockNumber> {
    let head = heads
        .wait_for(|head| head.is_some_and(|head| seen.is_none_or(|seen| head.number > seen)))
        .await
        .ok()?;

    head.map(|head| head.number)
}
