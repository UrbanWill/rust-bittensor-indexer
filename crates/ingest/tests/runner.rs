//! Both stages of a job against a real database and synthetic blocks.

use bt_test_support::ingest as support;

use bt_chain::{Chain, ChainError, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, BlockState, Schedule, Start};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, ReadPlan, RunnerDeps, RunnerError, Supervisor, Task,
    TaskFailed, ToWriter, run_range, write_stage,
};
use bt_store::{Store, StoreError};
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Recorder, WORKER, block_ts, blocks, within};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const CONCURRENCY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const CAPACITY: NonZeroUsize = NonZeroUsize::new(4).unwrap();

fn chain(numbers: RangeInclusive<u32>) -> Chain<FixtureSource> {
    support::chain(FixtureSource::synthetic(blocks(numbers)))
}

fn no_head() -> watch::Receiver<Option<BlockState>> {
    watch::channel(None).1
}

fn supervise(
    job: Recorder,
    chain: Chain<FixtureSource>,
    store: &Store,
    head: watch::Receiver<Option<BlockState>>,
    plan: ReadPlan,
) -> Supervisor {
    let mut supervisor = Supervisor::new(CancellationToken::new());
    let deps = RunnerDeps {
        chain: Arc::new(chain),
        store: store.clone(),
        head,
    };
    supervisor.spawn_job(
        job,
        deps,
        plan,
        support::in_every_mode(CONCURRENCY, BatchSettings::LIVE),
        CAPACITY,
        RetryPolicy::default(),
    );
    supervisor
}

#[tokio::test]
async fn the_first_run_starts_at_the_head_and_follows_it() {
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let mut reads = job.reads.subscribe();
    let (heads, head) = watch::channel(support::head(100));
    let start = BlockNumber::new(100);
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, start).await,
        until: Some(BlockNumber::new(103)),
    };
    let supervisor = supervise(job, chain(100..=103), &store, head, plan);

    let at_the_first_head = reads
        .wait_for(|reads| !reads.is_empty())
        .await
        .unwrap()
        .clone();
    heads.send_replace(support::head(103));
    supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT).await.unwrap();

    assert_eq!(at_the_first_head, [100]);
    assert_eq!(*reads.borrow(), [100, 101, 102, 103]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.start_block, BlockNumber::new(100));
    assert_eq!(cp.last_block, BlockNumber::new(103));
    assert_eq!(cp.last_block_ts, Some(block_ts(BlockNumber::new(103))));
}

#[tokio::test]
async fn a_restart_reads_only_the_blocks_after_its_checkpoint() {
    let store = support::test_db().await;
    let first = Recorder::new(Schedule::EveryBlock);
    run_range(first, chain(100..=103), &store, blocks(100..=103))
        .await
        .unwrap();
    let job = Recorder::new(Schedule::EveryBlock);
    let reads = job.reads.subscribe();

    run_range(job, chain(100..=105), &store, blocks(100..=105))
        .await
        .unwrap();

    assert_eq!(*reads.borrow(), [104, 105]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.start_block, BlockNumber::new(100));
    assert_eq!(cp.last_block, BlockNumber::new(105));
}

#[tokio::test]
async fn a_job_every_two_blocks_reads_only_even_blocks() {
    let store = support::test_db().await;
    store
        .create_checkpoint(
            WORKER,
            BlockNumber::new(101),
            Start::Block(BlockNumber::new(101)),
        )
        .await
        .unwrap();
    let job = Recorder::new(Schedule::Every(NonZeroU32::new(2).unwrap()));
    let reads = job.reads.subscribe();

    run_range(job, chain(100..=105), &store, blocks(100..=105))
        .await
        .unwrap();

    assert_eq!(*reads.borrow(), [102, 104]);
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(104)
    );
}

/// Four blocks below the head are not behind, so each commits alone, and the run stops at the
/// write that fails, with the checkpoint on the block before it.
#[tokio::test]
async fn a_failed_write_stops_the_run_and_leaves_the_checkpoint() {
    let store = support::test_db().await;
    let job = Recorder {
        fail_at: Some(BlockNumber::new(102)),
        ..Recorder::new(Schedule::EveryBlock)
    };

    let err = run_range(job, chain(100..=103), &store, blocks(100..=103))
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Store(StoreError::Overflow { value: 102, .. })
        ),
        "{err:?}"
    );
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(101)
    );
}

#[tokio::test]
async fn a_failed_read_stops_the_run_with_its_error() {
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let lost_at_6 = FixtureSource::synthetic(blocks(1..=8)).fail_at(BlockNumber::new(6));

    let err = run_range(job, support::chain(lost_at_6), &store, blocks(1..=8))
        .await
        .unwrap_err();

    assert!(
        matches!(err, RunnerError::Chain(ChainError::Disconnected { .. })),
        "{err:?}"
    );
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(5)
    );
}

#[tokio::test]
async fn a_head_the_receiver_has_already_seen_still_starts_the_job() {
    let store = support::test_db().await;
    let (heads, _) = watch::channel(None);
    heads.send_replace(support::head(100));
    let head = heads.subscribe();
    drop(heads);
    let start = BlockNumber::new(100);
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, start).await,
        until: Some(start),
    };
    let job = Recorder::new(Schedule::EveryBlock);

    supervise(job, chain(100..=100), &store, head, plan)
        .run(DEFAULT_SHUTDOWN_TIMEOUT)
        .await
        .unwrap();

    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(100)
    );
}

#[tokio::test]
async fn a_run_with_no_end_fails_once_the_head_sender_is_gone() {
    let store = support::test_db().await;
    let (heads, head) = watch::channel(support::head(102));
    drop(heads);
    let start = BlockNumber::new(100);
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, start).await,
        until: None,
    };
    let job = Recorder::new(Schedule::EveryBlock);

    let err = supervise(job, chain(100..=102), &store, head, plan)
        .run(DEFAULT_SHUTDOWN_TIMEOUT)
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            TaskFailed {
                task: Task::Write { .. },
                error: RunnerError::UpstreamClosed
            }
        ),
        "{err:?}"
    );
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(102)
    );
}

/// The message holds the rows alone, and the writer asks the job for their block and its time.
#[tokio::test]
async fn the_writer_takes_the_block_and_its_time_from_the_rows() {
    let store = support::test_db().await;
    support::checkpoint_at(&store, BlockNumber::new(5)).await;
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    let rows = BlockNumber::new(5);
    tx.send(ToWriter::Rows(rows)).await.unwrap();
    tx.send(ToWriter::End).await.unwrap();

    write_stage(
        job,
        store.clone(),
        rx,
        no_head(),
        support::in_every_mode(CONCURRENCY, BatchSettings::LIVE),
        support::commit_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(5));
    assert_eq!(cp.last_block_ts, Some(block_ts(rows)));
    assert_eq!(cp.target_block, Some(BlockNumber::new(5)));
}

#[tokio::test]
async fn the_checkpoint_target_is_the_head_at_the_commit() {
    let store = support::test_db().await;
    support::checkpoint_at(&store, BlockNumber::new(5)).await;
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    let n = BlockNumber::new(5);
    tx.send(ToWriter::Rows(n)).await.unwrap();
    tx.send(ToWriter::End).await.unwrap();
    let (_heads, head) = watch::channel(support::head(9));

    write_stage(
        job,
        store.clone(),
        rx,
        head,
        support::in_every_mode(CONCURRENCY, BatchSettings::LIVE),
        support::commit_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap();

    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.last_block, n);
    assert_eq!(cp.target_block, Some(BlockNumber::new(9)));
}

#[tokio::test]
async fn a_channel_that_closes_before_end_is_an_error_after_its_rows_are_committed() {
    let store = support::test_db().await;
    support::checkpoint_at(&store, BlockNumber::new(1)).await;
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    for n in [1, 2, 3].map(BlockNumber::new) {
        tx.send(ToWriter::Rows(n)).await.unwrap();
    }
    drop(tx);

    let err = write_stage(
        job,
        store.clone(),
        rx,
        no_head(),
        support::in_every_mode(CONCURRENCY, BatchSettings::BACKFILL),
        support::commit_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(matches!(err, RunnerError::UpstreamClosed), "{err:?}");
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(3)
    );
}

/// The writer of a job that keeps a history commits the blocks up to one it never got, and
/// stops there, so the checkpoint does not pass a block without rows.
#[tokio::test]
async fn a_block_that_passes_a_scheduled_block_stops_the_writer_before_the_gap() {
    let store = support::test_db().await;
    support::checkpoint_at(&store, BlockNumber::new(1)).await;
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    for n in [1, 2, 4].map(BlockNumber::new) {
        tx.send(ToWriter::Rows(n)).await.unwrap();
    }
    tx.send(ToWriter::End).await.unwrap();

    let err = write_stage(
        job,
        store.clone(),
        rx,
        no_head(),
        support::in_every_mode(CONCURRENCY, BatchSettings::BACKFILL),
        support::commit_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert_eq!(
        err.to_string(),
        "block 4 reached the writer before block 3, which the job never read"
    );
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(2)
    );
}

#[tokio::test]
async fn a_stalled_writer_stops_the_reads_at_the_batch_the_channel_and_the_concurrency() {
    let store = support::test_db().await;
    let batch = BatchSettings {
        blocks: NonZeroUsize::new(3).unwrap(),
        max_wait: Duration::from_secs(3600),
    };
    let bound = batch.blocks.get() + CAPACITY.get() + CONCURRENCY.get();
    let first = BlockNumber::new(1);
    let job = Recorder {
        stall_at: Some(first),
        ..Recorder::new(Schedule::EveryBlock)
    };
    let mut reads = job.reads.subscribe();
    let mut writes = job.writes.subscribe();
    let chain = Arc::new(chain(1..=100));
    let (_heads, head) = watch::channel(support::head(100));
    let plan = ReadPlan {
        from: support::checkpoint_at(&store, first).await,
        until: None,
    };
    let mut supervisor = Supervisor::new(CancellationToken::new());
    let deps = RunnerDeps {
        chain: Arc::clone(&chain),
        store: store.clone(),
        head,
    };
    let modes = support::in_every_mode(CONCURRENCY, batch);
    supervisor.spawn_job(job, deps, plan, modes, CAPACITY, RetryPolicy::default());

    let stalled = within(writes.wait_for(|writes| !writes.is_empty()));
    let stalled = stalled.await.unwrap().clone();
    let read = within(reads.wait_for(|reads| reads.len() >= bound));
    let read = read.await.unwrap().len();

    assert_eq!(stalled, [1, 2, 3]);
    assert_eq!(read, bound);
}
