#![allow(clippy::unwrap_used)]
//! Backpressure between jobs: a job whose writer never returns gives its node permits back, so
//! another job that shares the permits and the rate cap still reads.

use bt_test_support::ingest as support;

use bt_chain::{
    BlockSource, Chain, ChainError, DEFAULT_PER_SECOND, DEFAULT_TIMEOUT, FixtureSource,
    RetryPolicy, RpcLimits,
};
use bt_domain::{BlockNumber, BlockRef, Keeps, Schedule, Start, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps,
    Supervisor,
};
use bt_store::{Store, StoreError};
use sqlx::PgTransaction;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::Duration;
use support::{blocks, within};
use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

const PERMITS: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const CALL_TIME: Duration = Duration::from_millis(50);
const PER_SECOND: NonZeroU32 = DEFAULT_PER_SECOND;
const A_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const A_CAPACITY: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const B_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const B_BLOCKS: u32 = 20;

const FIRST: u32 = 4_920_350;
const HEAD: u32 = FIRST + 4_000;

struct JobA {
    gate: Arc<Notify>,
    entered: Arc<Notify>,
    reads: watch::Sender<usize>,
}

struct JobB;

impl Job for JobA {
    const NAME: &'static str = "a";
    type Rows = BlockNumber;

    fn schedule(&self) -> Schedule {
        Schedule::EveryBlock
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        let read = support::synthetic_number(chain, at).await;
        self.reads.send_modify(|reads| *reads += 1);
        read
    }

    fn block(rows: &BlockNumber) -> (BlockNumber, Timestamp) {
        (*rows, support::block_ts(*rows))
    }

    async fn write(&self, _: &mut PgTransaction<'_>, _: &[BlockNumber]) -> Result<(), StoreError> {
        self.entered.notify_one();
        self.gate.notified().await;
        Ok(())
    }
}

impl Job for JobB {
    const NAME: &'static str = "b";
    type Rows = BlockNumber;

    fn schedule(&self) -> Schedule {
        Schedule::EveryBlock
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        support::synthetic_number(chain, at).await
    }

    fn block(rows: &BlockNumber) -> (BlockNumber, Timestamp) {
        (*rows, support::block_ts(*rows))
    }

    async fn write(&self, _: &mut PgTransaction<'_>, _: &[BlockNumber]) -> Result<(), StoreError> {
        Ok(())
    }
}

fn node(limits: &RpcLimits) -> Arc<Chain<FixtureSource>> {
    let source = FixtureSource::synthetic(blocks(FIRST..=HEAD)).with_latency(CALL_TIME..=CALL_TIME);

    Arc::new(Chain::new(source, limits.clone(), CancellationToken::new()))
}

async fn follow<J: Job>(
    job: J,
    deps: RunnerDeps<FixtureSource>,
    concurrency: NonZeroUsize,
    capacity: NonZeroUsize,
    token: CancellationToken,
) -> Supervisor {
    let from = support::open(&deps.store, &job, Start::Full, HEAD).await;
    let plan = ReadPlan { from, until: None };
    let modes = support::in_every_mode(concurrency, BatchSettings::LIVE);
    let mut supervisor = Supervisor::new(token);
    supervisor.spawn_job(job, deps, plan, modes, capacity, RetryPolicy::default());

    supervisor
}

/// Each read task holds one clone of its chain. Tokio drops an aborted task's future only when
/// the runtime next polls it, so a read can outlive the stop of its job.
fn no_read_holds(chain: &Arc<Chain<FixtureSource>>) -> bool {
    Arc::strong_count(chain) == 1
}

async fn until(ready: impl Fn() -> bool) {
    while !ready() {
        tokio::task::yield_now().await;
    }
}

async fn committed(store: &Store, worker: &str) -> u32 {
    store.checkpoint(worker).await.unwrap().last_block.get()
}

/// A stalls in its first write, and its reads end once its channel is full. B then starts,
/// and commits `B_BLOCKS` blocks only if A gave every permit back, because A reads 8 blocks at
/// once and the two share 8 permits.
#[tokio::test]
async fn stalled_writer_does_not_starve_other_job() {
    let store = support::test_db().await;
    let limits = RpcLimits::new(PER_SECOND, PERMITS, DEFAULT_TIMEOUT, RetryPolicy::default());
    let (a, b) = (node(&limits), node(&limits));
    let (_heads, head) = watch::channel(support::head(HEAD));
    let deps = |chain: &Arc<Chain<FixtureSource>>| RunnerDeps {
        chain: Arc::clone(chain),
        store: store.clone(),
        head: head.clone(),
    };
    let entered = Arc::new(Notify::new());
    let job_a = JobA {
        gate: Arc::default(),
        entered: Arc::clone(&entered),
        reads: watch::Sender::new(0),
    };
    let mut a_reads = job_a.reads.subscribe();
    let a_bound = 1 + A_CAPACITY.get() + A_CONCURRENCY.get();

    let _job_a = follow(
        job_a,
        deps(&a),
        A_CONCURRENCY,
        A_CAPACITY,
        CancellationToken::new(),
    )
    .await;
    within(entered.notified()).await;
    within(a_reads.wait_for(|&reads| reads == a_bound))
        .await
        .unwrap();
    within(until(|| a.source().in_flight() == 0)).await;

    let stop_b = CancellationToken::new();
    let job_b = follow(
        JobB,
        deps(&b),
        B_CONCURRENCY,
        DEFAULT_CHANNEL_CAPACITY,
        stop_b.clone(),
    )
    .await;
    let b_from = committed(&store, JobB::NAME).await;
    let b_moved = within(async {
        while committed(&store, JobB::NAME).await < b_from + B_BLOCKS {
            tokio::task::yield_now().await;
        }
    });
    b_moved.await;

    stop_b.cancel();
    let stopped = within(job_b.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;
    within(until(|| no_read_holds(&b))).await;

    assert!(stopped.is_ok(), "{stopped:?}");
    assert_eq!(*a_reads.borrow(), a_bound);
    assert_eq!(limits.permits.available_permits(), PERMITS.get());
    assert_eq!(a.source().in_flight(), 0);
}
