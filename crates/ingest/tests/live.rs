//! The sequential live loop against a real database and a fake chain.

#[path = "../../store/tests/support/mod.rs"]
mod support;

use bt_chain::{BlockSource, Chain, ChainError, RuntimeCall, StoragePage, StorageQuery};
use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Head, History, Mode, Schedule, SpecAt,
    SpecVersion, Timestamp,
};
use bt_ingest::{Job, RunnerError, run_live};
use bt_store::{Store, StoreError};
use chrono::{TimeZone, Utc};
use sqlx::PgTransaction;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::error::Elapsed;
use tokio::time::timeout;

const WORKER: &str = "test";

/// Serves a block for any number, and nothing else.
struct AnyBlock;

impl BlockSource for AnyBlock {
    async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        Err(ChainError::BlockNotFound(BlockNumber::new(0)))
    }

    async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        Ok(BlockRef {
            number: n,
            hash: BlockHash([7; 32]),
            spec: SpecAt {
                executed_by: SpecVersion::new(300),
                state: SpecVersion::new(300),
            },
        })
    }

    async fn storage(&self, at: BlockRef, _: StorageQuery) -> Result<StoragePage, ChainError> {
        Err(ChainError::BlockNotFound(at.number))
    }

    async fn runtime_api(&self, at: BlockRef, _: RuntimeCall) -> Result<Vec<u8>, ChainError> {
        Err(ChainError::BlockNotFound(at.number))
    }
}

/// Block `n` is 12 s after block `n - 1`.
fn block_ts(n: BlockNumber) -> Timestamp {
    Timestamp(
        Utc.timestamp_opt(1_700_000_000 + 12 * i64::from(n.get()), 0)
            .unwrap(),
    )
}

/// Records each block it reads and writes no rows. Its write fails at `fail_at`.
struct Recorder {
    schedule: Schedule,
    fail_at: Option<BlockNumber>,
    reads: Arc<Mutex<Vec<u32>>>,
}

impl Recorder {
    fn new(schedule: Schedule) -> Self {
        Self {
            schedule,
            fail_at: None,
            reads: Arc::default(),
        }
    }
}

impl Job for Recorder {
    const NAME: &'static str = WORKER;
    type Rows = BlockState;

    fn schedule(&self) -> Schedule {
        self.schedule
    }

    fn history(&self) -> History {
        History::Latest
    }

    async fn read<S: BlockSource>(
        &self,
        _: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockState, ChainError> {
        self.reads
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(at.number.get());
        Ok(BlockState {
            at,
            ts: block_ts(at.number),
        })
    }

    fn block_ts(rows: &BlockState) -> Timestamp {
        rows.ts
    }

    async fn write(
        &self,
        _: &mut PgTransaction<'_>,
        batch: &[BlockState],
    ) -> Result<(), StoreError> {
        match batch
            .iter()
            .find(|rows| Some(rows.at.number) == self.fail_at)
        {
            Some(rows) => Err(StoreError::Overflow {
                column: "test",
                value: i128::from(rows.at.number.get()),
            }),
            None => Ok(()),
        }
    }
}

fn head(n: u32) -> Option<Head> {
    let number = BlockNumber::new(n);
    Some(Head {
        number,
        ts: block_ts(number),
    })
}

/// Runs the loop while the head moves through `heads`, sending each head once the one before it
/// is committed. After the last head the sender is dropped, so the loop returns once it has caught
/// up. `Err(Elapsed)` when that takes more than 10 s.
async fn run(
    job: Recorder,
    store: &Store,
    heads: &[u32],
) -> Result<Result<(), RunnerError>, Elapsed> {
    let (tx, rx) = watch::channel(None);
    let chain = Arc::new(Chain::new(AnyBlock));
    let send = async move {
        let mut previous = None;
        for &n in heads {
            if let Some(previous) = previous {
                committed(store, previous).await;
            }
            tx.send_replace(head(n));
            previous = Some(n);
        }
    };
    let (ran, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(run_live(job, chain, store.clone(), rx), send)
    })
    .await?;

    Ok(ran)
}

/// Waits until the job's checkpoint reaches `n`.
async fn committed(store: &Store, n: u32) {
    while !store
        .checkpoint(WORKER)
        .await
        .is_ok_and(|cp| cp.last_block.get() >= n)
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn the_first_run_starts_at_the_head_and_follows_it() {
    let (store, _) = support::migrated().await;
    let job = Recorder::new(Schedule::EveryBlock);
    let reads = Arc::clone(&job.reads);

    run(job, &store, &[100, 103]).await.unwrap().unwrap();

    assert_eq!(*reads.lock().unwrap(), [100, 101, 102, 103]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.mode, Mode::Live);
    assert_eq!(cp.start_block, BlockNumber::new(100));
    assert_eq!(cp.last_block, BlockNumber::new(103));
    assert_eq!(cp.last_block_ts, block_ts(BlockNumber::new(103)));
    assert_eq!(cp.target_block, BlockNumber::new(103));
}

#[tokio::test]
async fn a_restart_reads_only_the_blocks_after_its_checkpoint() {
    let (store, _) = support::migrated().await;
    run(Recorder::new(Schedule::EveryBlock), &store, &[100, 103])
        .await
        .unwrap()
        .unwrap();
    let job = Recorder::new(Schedule::EveryBlock);
    let reads = Arc::clone(&job.reads);

    run(job, &store, &[105]).await.unwrap().unwrap();

    assert_eq!(*reads.lock().unwrap(), [104, 105]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.start_block, BlockNumber::new(100));
    assert_eq!(cp.last_block, BlockNumber::new(105));
}

#[tokio::test]
async fn a_job_every_two_blocks_reads_only_even_blocks() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(WORKER, Mode::Live, BlockNumber::new(101))
        .await
        .unwrap();
    let job = Recorder::new(Schedule::Every(NonZeroU32::new(2).unwrap()));
    let reads = Arc::clone(&job.reads);

    run(job, &store, &[105]).await.unwrap().unwrap();

    assert_eq!(*reads.lock().unwrap(), [102, 104]);
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(104)
    );
}

#[tokio::test]
async fn a_failed_write_stops_the_loop_and_leaves_the_checkpoint() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(WORKER, Mode::Live, BlockNumber::new(100))
        .await
        .unwrap();
    let job = Recorder {
        fail_at: Some(BlockNumber::new(102)),
        ..Recorder::new(Schedule::EveryBlock)
    };

    let err = run(job, &store, &[103]).await.unwrap().unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Store(StoreError::Overflow { value: 102, .. })
        ),
        "{err:?}"
    );
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(101));
    assert_eq!(cp.target_block, BlockNumber::new(103));
}

#[tokio::test]
async fn the_loop_ends_when_the_sender_is_gone_before_any_head() {
    let (store, _) = support::migrated().await;
    let (tx, rx) = watch::channel(None);
    drop(tx);

    run_live(
        Recorder::new(Schedule::EveryBlock),
        Arc::new(Chain::new(AnyBlock)),
        store.clone(),
        rx,
    )
    .await
    .unwrap();

    let err = store.checkpoint(WORKER).await.unwrap_err();
    assert!(matches!(err, StoreError::NotFound), "{err:?}");
}

#[tokio::test]
async fn a_head_the_receiver_has_already_seen_still_starts_the_job() {
    let (store, _) = support::migrated().await;
    let (tx, _) = watch::channel(None);
    tx.send_replace(head(100));
    let rx = tx.subscribe();
    drop(tx);

    run_live(
        Recorder::new(Schedule::EveryBlock),
        Arc::new(Chain::new(AnyBlock)),
        store.clone(),
        rx,
    )
    .await
    .unwrap();

    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(100)
    );
}
