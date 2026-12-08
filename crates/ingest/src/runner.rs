//! Running one job: the checkpoint its reads go on from, and a run over a range with an end.

use crate::writer::report_start;
use crate::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Supervisor,
};
use bt_chain::{BlockSource, Chain, RetryPolicy};
use bt_domain::{BlockNumber, Checkpoint, Head, Mode, Timestamp, start_block};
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

/// Returns `job`'s checkpoint, which its reads go on from. On the job's first run it creates the
/// row, with the `start_block` that the job's history and schedule give at the finalized head
/// `head`, and never below `spec_floor`. A later run keeps the stored row, so `start_block`
/// never moves. Sets the job's progress metrics from the row, so the age of its last commit
/// carries over a restart.
pub async fn open_checkpoint<J: Job>(
    store: &Store,
    job: &J,
    head: BlockNumber,
    spec_floor: Option<BlockNumber>,
) -> Result<Checkpoint, StoreError> {
    let start = start_block(job.history(), job.schedule(), head, spec_floor);
    open::<J>(store, start).await
}

async fn open<J: Job>(store: &Store, start: BlockNumber) -> Result<Checkpoint, StoreError> {
    store
        .create_checkpoint(J::NAME, Mode::Backfill, start)
        .await?;
    let cp = store.checkpoint(J::NAME).await?;
    report_start(J::NAME, &cp);

    Ok(cp)
}

/// Indexes `job` over `range`, in order, and returns once the last block is committed, in
/// batches of the backfill settings. A job with a history reads each block its schedule selects
/// in the range, and a `Latest` job only the newest one. On its first run the job starts at the
/// range's first block. A later run continues from the job's checkpoint.
pub async fn run_range<J: Job, S: BlockSource>(
    job: J,
    chain: Chain<S>,
    store: &Store,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let (first, last) = range.into_inner();
    let plan = ReadPlan {
        from: open::<J>(store, first).await?,
        until: Some(last),
        concurrency: DEFAULT_CONCURRENCY,
    };
    let head = Head {
        number: last,
        ts: Timestamp(Default::default()),
    };
    let (_heads, head) = watch::channel(Some(head));
    let deps = RunnerDeps {
        chain: Arc::new(chain.for_worker(J::NAME)),
        store: store.clone(),
        head,
    };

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
