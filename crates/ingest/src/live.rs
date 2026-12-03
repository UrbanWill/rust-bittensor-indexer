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
    // A head published before this call counts as new.
    heads.mark_changed();
    let Some(mut head) = next_head(&mut heads).await else {
        return Ok(());
    };
    store.create_checkpoint(J::NAME, Mode::Live, head).await?;
    let mut last = store.checkpoint(J::NAME).await?.last_block;
    loop {
        while let Some(n) = last.next().filter(|&n| n <= head) {
            if job.schedule().selects(n) {
                index_block(&job, &chain, &store, &heads, n).await?;
            }
            last = n;
        }
        let Some(newer) = next_head(&mut heads).await else {
            return Ok(());
        };
        head = newer;
    }
}

/// Reads block `n`, then commits its rows and the checkpoint in one transaction. No node call
/// happens while the transaction is open, and an early return rolls it back.
async fn index_block<J: Job, S: BlockSource>(
    job: &J,
    chain: &Chain<S>,
    store: &Store,
    heads: &watch::Receiver<Option<Head>>,
    n: BlockNumber,
) -> Result<(), RunnerError> {
    let at = chain.block_ref(n).await?;
    let rows = job.read(chain, at).await?;
    let target_block = heads.borrow().map_or(n, |head| head.number);

    let mut tx = store.begin().await?;
    job.write(&mut tx, slice::from_ref(&rows)).await?;
    let cp = CheckpointUpdate {
        worker: J::NAME,
        last_block: n,
        last_block_ts: J::block_ts(&rows),
        target_block,
        blocks_per_sec: 0.0,
    };
    commit_checkpoint(&mut tx, cp).await?;
    tx.commit().await.map_err(StoreError::from)?;

    Ok(())
}

/// Waits for a head this receiver has not seen. `None` once the sender is gone.
async fn next_head(heads: &mut watch::Receiver<Option<Head>>) -> Option<BlockNumber> {
    loop {
        heads.changed().await.ok()?;
        if let Some(head) = *heads.borrow_and_update() {
            return Some(head.number);
        }
    }
}
