//! Both stages of a job against a real database and synthetic blocks.

mod support;

use bt_chain::{Chain, ChainError, FixtureSource};
use bt_domain::{BlockNumber, Mode, Schedule};
use bt_ingest::{
    BatchSettings, ReadPlan, RunnerError, ToWriter, next_block, run_job, run_range, write_stage,
};
use bt_store::StoreError;
use std::num::{NonZeroU32, NonZeroUsize};
use std::ops::RangeInclusive;
use std::sync::Arc;
use support::{Recorder, WORKER, block_ts, blocks};
use tokio::sync::{mpsc, watch};

const CONCURRENCY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const CAPACITY: NonZeroUsize = NonZeroUsize::new(4).unwrap();

fn chain(numbers: RangeInclusive<u32>) -> Chain<FixtureSource> {
    Chain::new(FixtureSource::synthetic(blocks(numbers)))
}

#[tokio::test]
async fn the_first_run_starts_at_the_head_and_follows_it() {
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let mut reads = job.reads.subscribe();
    let (heads, head) = watch::channel(support::head(100));
    let start = BlockNumber::new(100);
    let plan = ReadPlan {
        next: next_block::<Recorder>(&store, Mode::Live, start)
            .await
            .unwrap(),
        until: Some(BlockNumber::new(103)),
        concurrency: CONCURRENCY,
    };
    let chain = Arc::new(chain(100..=103));
    let run = tokio::spawn(run_job(
        job,
        chain,
        store.clone(),
        head,
        plan,
        BatchSettings::LIVE,
        CAPACITY,
    ));

    let at_the_first_head = reads
        .wait_for(|reads| !reads.is_empty())
        .await
        .unwrap()
        .clone();
    heads.send_replace(support::head(103));
    run.await.unwrap().unwrap();

    assert_eq!(at_the_first_head, [100]);
    assert_eq!(*reads.borrow(), [100, 101, 102, 103]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.mode, Mode::Live);
    assert_eq!(cp.start_block, BlockNumber::new(100));
    assert_eq!(cp.last_block, BlockNumber::new(103));
    assert_eq!(cp.last_block_ts, block_ts(BlockNumber::new(103)));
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
        .create_checkpoint(WORKER, Mode::Live, BlockNumber::new(101))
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
        BlockNumber::new(99)
    );
}

#[tokio::test]
async fn a_failed_read_stops_the_run_with_its_error() {
    let store = support::test_db().await;
    let job = Recorder::new(Schedule::EveryBlock);

    let err = run_range(job, chain(1..=5), &store, blocks(1..=8))
        .await
        .unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Chain(ChainError::BlockNotFound(n)) if n == BlockNumber::new(6)
        ),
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
        next: next_block::<Recorder>(&store, Mode::Live, start)
            .await
            .unwrap(),
        until: Some(start),
        concurrency: CONCURRENCY,
    };
    let job = Recorder::new(Schedule::EveryBlock);

    run_job(
        job,
        Arc::new(chain(100..=100)),
        store.clone(),
        head,
        plan,
        BatchSettings::LIVE,
        CAPACITY,
    )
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
        next: next_block::<Recorder>(&store, Mode::Live, start)
            .await
            .unwrap(),
        until: None,
        concurrency: CONCURRENCY,
    };
    let job = Recorder::new(Schedule::EveryBlock);

    let err = run_job(
        job,
        Arc::new(chain(100..=102)),
        store.clone(),
        head,
        plan,
        BatchSettings::LIVE,
        CAPACITY,
    )
    .await
    .unwrap_err();

    assert!(matches!(err, RunnerError::UpstreamClosed), "{err:?}");
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(102)
    );
}

#[tokio::test]
async fn the_writer_takes_the_block_from_the_message_and_its_time_from_the_rows() {
    let store = support::test_db().await;
    next_block::<Recorder>(&store, Mode::Live, BlockNumber::new(5))
        .await
        .unwrap();
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    let rows = BlockNumber::new(50);
    tx.send(ToWriter::Rows(BlockNumber::new(5), rows))
        .await
        .unwrap();
    tx.send(ToWriter::End).await.unwrap();

    write_stage(job, store.clone(), rx, BatchSettings::LIVE)
        .await
        .unwrap();

    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(5));
    assert_eq!(cp.last_block_ts, block_ts(rows));
}

#[tokio::test]
async fn a_channel_that_closes_before_end_is_an_error_after_its_rows_are_committed() {
    let store = support::test_db().await;
    next_block::<Recorder>(&store, Mode::Live, BlockNumber::new(1))
        .await
        .unwrap();
    let job = Arc::new(Recorder::new(Schedule::EveryBlock));
    let (tx, rx) = mpsc::channel(CAPACITY.get());
    for n in [1, 2, 3].map(BlockNumber::new) {
        tx.send(ToWriter::Rows(n, n)).await.unwrap();
    }
    drop(tx);

    let err = write_stage(job, store.clone(), rx, BatchSettings::BACKFILL)
        .await
        .unwrap_err();

    assert!(matches!(err, RunnerError::UpstreamClosed), "{err:?}");
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(3)
    );
}
