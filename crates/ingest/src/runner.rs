//! Running one job: where its reads start, and a run over a range with an end.

use crate::writer::report_start;
use crate::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Supervisor,
};
use bt_chain::{BlockSource, Chain, RetryPolicy};
use bt_domain::{BlockNumber, Head, Mode, Timestamp};
use bt_store::{Store, StoreError};
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

/// The default number of blocks a job reads at once, `ingest.backfill.concurrency`. Step 33 adds
/// the live setting, and until then a job reads at this one in both modes.
pub const DEFAULT_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(8).unwrap();

/// The default number of blocks in the channel from a job's reads to its writer,
/// `ingest.channel_capacity`.
pub const DEFAULT_CHANNEL_CAPACITY: NonZeroUsize = NonZeroUsize::new(256).unwrap();

/// Returns the block `J` reads next, the one after its checkpoint. On the job's first run it
/// creates the checkpoint, so that `start` is that block. A later run keeps the stored row and
/// ignores `mode` and `start`. Sets the job's progress metrics from the row, so the age of its
/// last commit carries over a restart.
pub async fn next_block<J: Job>(
    store: &Store,
    mode: Mode,
    start: BlockNumber,
) -> Result<BlockNumber, StoreError> {
    store.create_checkpoint(J::NAME, mode, start).await?;
    let cp = store.checkpoint(J::NAME).await?;
    report_start(J::NAME, &cp);
    let last = cp.last_block;

    // The highest block number has no next block. Reading it again writes nothing new.
    Ok(last.next().unwrap_or(last))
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
    let deps = RunnerDeps {
        chain: Arc::new(chain.for_worker(J::NAME)),
        store: store.clone(),
        head,
    };

    // Nothing cancels this token from outside, so the run ends when the job does.
    let mut supervisor = Supervisor::new(CancellationToken::new());
    supervisor.spawn_job(
        job,
        deps,
        plan,
        BatchSettings::BACKFILL,
        DEFAULT_CHANNEL_CAPACITY,
        RetryPolicy::default(),
    );
    supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await
}
