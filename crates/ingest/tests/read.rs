//! The read stage over synthetic blocks: block order, the limit on reads at once, a read that
//! panics, and the hash the head block is read at.

use bt_test_support::ingest as support;

use bt_chain::{BlockSource, Chain, ChainError, FixtureSource};
use bt_domain::{BlockHash, BlockNumber, BlockRef, Keeps, Schedule, Timestamp};
use bt_ingest::{BatchSettings, Job, ReadPlan, RunnerError, ToWriter, read_stage, run_range};
use bt_store::StoreError;
use sqlx::PgTransaction;
use std::num::NonZeroUsize;
use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;
use support::{Recorder, WORKER, blocks};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

const LATENCY: RangeInclusive<Duration> = Duration::from_millis(20)..=Duration::from_millis(117);

#[tokio::test(start_paused = true)]
async fn read_keeps_block_order() {
    let source = FixtureSource::synthetic(blocks(1..=200)).with_latency(LATENCY);
    let chain = Arc::new(support::chain(source));
    let job = Recorder::new(Schedule::EveryBlock);
    let ended = job.reads.subscribe();
    let (_heads, head) = watch::channel(support::head(200));
    let plan = ReadPlan {
        from: support::checkpoint_before(BlockNumber::new(1)),
        until: Some(BlockNumber::new(200)),
    };
    let eight_at_once = NonZeroUsize::new(8).unwrap();
    let (tx, mut rx) = mpsc::channel(4);
    let stage = tokio::spawn(read_stage(
        Arc::new(job),
        Arc::clone(&chain),
        head,
        plan,
        support::in_every_mode(eight_at_once, BatchSettings::LIVE),
        tx,
        CancellationToken::new(),
    ));

    let mut received = Vec::new();
    while let Some(message) = rx.recv().await {
        received.push(match message {
            ToWriter::Rows(stored) => Some(stored.get()),
            ToWriter::End => None,
        });
    }
    stage.await.unwrap().unwrap();

    let each_block_in_order_then_end: Vec<_> = (1..=200).map(Some).chain([None]).collect();
    assert_eq!(received, each_block_in_order_then_end);
    assert!(
        !ended.borrow().is_sorted(),
        "the reads ended in block order, so nothing put the rows back in order"
    );
    assert_eq!(chain.source().max_in_flight(), 8);
    assert_eq!(
        chain.source().calls(),
        399,
        "a lookup and a read for each block, and no lookup for the head, whose hash the head carries"
    );
}

/// With no one taking blocks off the channel, the stage reads until the channel is full, one
/// block waits to be sent, and the reads that `buffered` holds have ended. Time is paused, so the
/// hour passes only once no task can run, and the count after it is final.
#[tokio::test(start_paused = true)]
async fn read_stops_at_the_channel_and_the_concurrency_when_nothing_takes_blocks() {
    let source = FixtureSource::synthetic(blocks(1..=100)).with_latency(LATENCY);
    let chain = Arc::new(support::chain(source));
    let job = Recorder::new(Schedule::EveryBlock);
    let reads = job.reads.subscribe();
    let (_heads, head) = watch::channel(support::head(100));
    let plan = ReadPlan {
        from: support::checkpoint_before(BlockNumber::new(1)),
        until: None,
    };
    let (capacity, concurrency) = (4, NonZeroUsize::new(3).unwrap());
    let (tx, _rx) = mpsc::channel(capacity);
    let _stage = tokio::spawn(read_stage(
        Arc::new(job),
        Arc::clone(&chain),
        head,
        plan,
        support::in_every_mode(concurrency, BatchSettings::LIVE),
        tx,
        CancellationToken::new(),
    ));

    tokio::time::sleep(Duration::from_secs(3600)).await;

    assert_eq!(reads.borrow().len(), capacity + concurrency.get());
    assert_eq!(chain.source().in_flight(), 0);
}

/// `ingest` starts each job before the head tracker has published a head. The job reads
/// nothing until the first head comes, and then reads up to it. Time is paused, so the hour
/// passes only once no task can run.
#[tokio::test(start_paused = true)]
async fn read_waits_for_the_first_head() {
    let chain = Arc::new(support::chain(FixtureSource::synthetic(blocks(1..=3))));
    let job = Recorder::new(Schedule::EveryBlock);
    let reads = job.reads.subscribe();
    let (heads, head) = watch::channel(None);
    let plan = ReadPlan {
        from: support::checkpoint_before(BlockNumber::new(1)),
        until: Some(BlockNumber::new(3)),
    };
    let (tx, mut rx) = mpsc::channel(4);
    let stage = tokio::spawn(read_stage(
        Arc::new(job),
        Arc::clone(&chain),
        head,
        plan,
        support::in_every_mode(NonZeroUsize::MIN, BatchSettings::LIVE),
        tx,
        CancellationToken::new(),
    ));

    tokio::time::sleep(Duration::from_secs(3600)).await;
    let before_a_head = (reads.borrow().clone(), chain.source().calls());
    heads.send_replace(support::head(3));
    stage.await.unwrap().unwrap();

    assert_eq!(before_a_head, (vec![], 0));
    assert_eq!(*reads.borrow(), [1, 2, 3]);
    let mut received = Vec::new();
    while let Some(ToWriter::Rows(n)) = rx.recv().await {
        received.push(n.get());
    }
    assert_eq!(received, [1, 2, 3]);
}

#[tokio::test]
async fn read_panic_is_an_error_at_its_block() {
    let store = support::test_db().await;
    let source = FixtureSource::synthetic(blocks(1..=20)).panic_at(BlockNumber::new(7));

    let err = run_range(
        Recorder::new(Schedule::EveryBlock),
        support::chain(source),
        &store,
        blocks(1..=20),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(
            &err,
            RunnerError::ReadPanicked { block, source }
                if *block == BlockNumber::new(7) && source.is_panic()
        ),
        "{err:?}"
    );
    let committed = store.checkpoint(WORKER).await.unwrap().last_block;
    assert!(committed < BlockNumber::new(7), "{committed:?}");
}

/// A job whose rows are the block it was given to read.
struct GivenBlock;

impl Job for GivenBlock {
    const NAME: &'static str = "given";
    type Rows = BlockRef;

    fn schedule(&self) -> Schedule {
        Schedule::EveryBlock
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        _: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockRef, ChainError> {
        Ok(at)
    }

    fn block(rows: &BlockRef) -> (BlockNumber, Timestamp) {
        (rows.number, support::block_ts(rows.number))
    }

    async fn write(&self, _: &mut PgTransaction<'_>, _: &[BlockRef]) -> Result<(), StoreError> {
        Ok(())
    }
}

#[tokio::test]
async fn the_head_block_is_read_at_the_hash_the_head_carries_with_no_lookup() {
    let finalized = BlockHash([7; 32]);
    let by_number = BlockHash([0; 32]);
    let chain = Arc::new(support::chain(FixtureSource::synthetic(blocks(1..=3))));
    let mut head = support::head(3).unwrap();
    head.at.hash = finalized;
    let (_heads, head) = watch::channel(Some(head));
    let plan = ReadPlan {
        from: support::checkpoint_before(BlockNumber::new(1)),
        until: Some(BlockNumber::new(3)),
    };
    let (tx, mut rx) = mpsc::channel(4);
    let stage = tokio::spawn(read_stage(
        Arc::new(GivenBlock),
        Arc::clone(&chain),
        head,
        plan,
        support::in_every_mode(NonZeroUsize::MIN, BatchSettings::LIVE),
        tx,
        CancellationToken::new(),
    ));

    let mut read_at = Vec::new();
    while let Some(ToWriter::Rows(at)) = rx.recv().await {
        read_at.push((at.number.get(), at.hash));
    }
    stage.await.unwrap().unwrap();

    assert_eq!(read_at, [(1, by_number), (2, by_number), (3, finalized)]);
    assert_eq!(
        chain.source().calls(),
        2,
        "one lookup for each block below the head"
    );
}
