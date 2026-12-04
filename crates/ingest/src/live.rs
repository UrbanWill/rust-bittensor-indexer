//! The sequential live loop.

use crate::runner::index_through;
use crate::{Job, RunnerError};
use bt_chain::{BlockSource, Chain};
use bt_domain::{BlockNumber, Head, Mode};
use bt_store::Store;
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
        last = index_through(&job, &chain, &store, last, head).await?;
        let Some(newer) = head_above(&mut heads, Some(head)).await else {
            return Ok(());
        };
        head = newer;
    }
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
