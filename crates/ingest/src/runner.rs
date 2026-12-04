//! Running one job: where its reads start, and its two stages side by side.

use crate::{BatchSettings, Job, ReadPlan, RunnerError, read_stage, write_stage};
use bt_chain::{BlockSource, Chain};
use bt_domain::{BlockNumber, Head, Mode, Timestamp};
use bt_store::{Store, StoreError};
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// The default number of blocks a job reads at once, `ingest.backfill.concurrency`. Step 33 adds
/// the live setting, and until then a job reads at this one in both modes.
pub const DEFAULT_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(8).unwrap();

/// The default number of blocks in the channel from a job's reads to its writer,
/// `ingest.channel_capacity`.
pub const DEFAULT_CHANNEL_CAPACITY: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// Returns the block `J` reads next, the one after its checkpoint. On the job's first run it
/// creates the checkpoint, so that `start` is that block. A later run keeps the stored row and
/// ignores `mode` and `start`.
pub async fn next_block<J: Job>(
    store: &Store,
    mode: Mode,
    start: BlockNumber,
) -> Result<BlockNumber, StoreError> {
    store.create_checkpoint(J::NAME, mode, start).await?;
    let last = store.checkpoint(J::NAME).await?.last_block;

    // The highest block number has no next block. Reading it again writes nothing new.
    Ok(last.next().unwrap_or(last))
}

/// Runs `job`'s read stage and its writer, with `channel_capacity` blocks between them and the
/// writer's commits bounded by `batch`, and returns once the writer has committed the last block
/// of `plan` or a stage has failed. A plan with no `until` runs until the caller drops the future.
pub async fn run_job<J: Job, S: BlockSource>(
    job: J,
    chain: Arc<Chain<S>>,
    store: Store,
    head: watch::Receiver<Option<Head>>,
    plan: ReadPlan,
    batch: BatchSettings,
    channel_capacity: NonZeroUsize,
) -> Result<(), RunnerError> {
    let job = Arc::new(job);
    let (tx, rx) = mpsc::channel(channel_capacity.get());
    let token = CancellationToken::new();
    let reading = read_stage(Arc::clone(&job), chain, head, plan, tx, token);
    let writing = write_stage(job, store, rx, batch);
    tokio::pin!(writing);

    let read = tokio::select! {
        read = reading => read,
        // The writer ends first only when it fails. Returning drops the read stage, which
        // aborts its reads.
        wrote = &mut writing => return wrote,
    };
    // A read stage that failed dropped the channel with no `End`, so the writer commits what it
    // was sent and returns `UpstreamClosed`. The read's error is the cause, and it is returned.
    let wrote = writing.await;
    read.and(wrote)
}

/// Indexes `job` at each block its schedule selects in `range`, in order, and returns once the
/// last block is committed, in batches of the backfill settings. On its first run the job starts
/// at the range's first block. A later run continues from the job's checkpoint.
pub async fn run_range<J: Job, S: BlockSource>(
    job: J,
    chain: Chain<S>,
    store: &Store,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let (first, last) = range.into_inner();
    let plan = ReadPlan {
        next: next_block::<J>(store, Mode::Backfill, first).await?,
        until: Some(last),
        concurrency: DEFAULT_CONCURRENCY,
    };
    // The range is finalized already, so its last block stands in for the head. The stages read
    // only the head's number, and the block's time is not known here.
    let head = Head {
        number: last,
        ts: Timestamp(Default::default()),
    };
    let (_, head) = watch::channel(Some(head));

    run_job(
        job,
        Arc::new(chain),
        store.clone(),
        head,
        plan,
        BatchSettings::BACKFILL,
        DEFAULT_CHANNEL_CAPACITY,
    )
    .await
}
