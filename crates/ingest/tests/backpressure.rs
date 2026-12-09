#![allow(clippy::unwrap_used)]
//! Backpressure between jobs: a job whose writer never returns gives its node permits back, so
//! another job that shares the permits and the rate cap keeps its read rate.

mod support;

use bt_chain::{
    BlockSource, Chain, ChainError, DEFAULT_PER_SECOND, DEFAULT_TIMEOUT, FixtureSource,
    RetryPolicy, RpcLimits,
};
use bt_domain::{BlockNumber, BlockRef, History, Schedule, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_CHANNEL_CAPACITY, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps,
    Supervisor, open_checkpoint,
};
use bt_store::StoreError;
use sqlx::PgTransaction;
use std::num::{NonZeroU32, NonZeroUsize};
use std::sync::Arc;
use std::time::{Duration, Instant};
use support::{blocks, within};
use tokio::sync::{Notify, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;

const PERMITS: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const CALL_TIME: Duration = Duration::from_millis(50);
const PER_SECOND: NonZeroU32 = DEFAULT_PER_SECOND;
const A_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const A_CAPACITY: NonZeroUsize = NonZeroUsize::new(8).unwrap();
const B_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const WINDOW: Duration = Duration::from_secs(2);
const KEPT: f64 = 0.8;

const FIRST: u32 = 4_920_350;
const HEAD: u32 = FIRST + 4_000;

struct JobA {
    gate: Arc<Notify>,
    entered: Arc<Notify>,
}

struct JobB;

impl Job for JobA {
    const NAME: &'static str = "a";
    type Rows = BlockNumber;

    fn schedule(&self) -> Schedule {
        Schedule::EveryBlock
    }

    fn history(&self) -> History {
        History::Full
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        support::synthetic_number(chain, at).await
    }

    fn block_ts(rows: &BlockNumber) -> Timestamp {
        support::block_ts(*rows)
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

    fn history(&self) -> History {
        History::Full
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        support::synthetic_number(chain, at).await
    }

    fn block_ts(rows: &BlockNumber) -> Timestamp {
        support::block_ts(*rows)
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
    let from = open_checkpoint(&deps.store, &job, BlockNumber::new(HEAD), None)
        .await
        .unwrap();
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

async fn stopped_calling(node: &FixtureSource) {
    let mut seen = node.calls();
    let mut quiet = 0;
    while quiet < 25 {
        time::sleep(Duration::from_millis(10)).await;
        let now = node.calls();
        quiet = if now == seen { quiet + 1 } else { 0 };
        seen = now;
    }
}

async fn call_rate(node: &FixtureSource) -> f64 {
    let (before, started) = (node.calls(), Instant::now());
    time::sleep(WINDOW).await;

    (node.calls() - before) as f64 / started.elapsed().as_secs_f64()
}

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
    };

    let stop_b = CancellationToken::new();
    let job_b = follow(
        JobB,
        deps(&b),
        B_CONCURRENCY,
        DEFAULT_CHANNEL_CAPACITY,
        stop_b.clone(),
    )
    .await;
    within(until(|| b.source().calls() > 0)).await;
    let alone = call_rate(b.source()).await;

    let _job_a = follow(
        job_a,
        deps(&a),
        A_CONCURRENCY,
        A_CAPACITY,
        CancellationToken::new(),
    )
    .await;
    within(entered.notified()).await;
    within(stopped_calling(a.source())).await;
    let beside = call_rate(b.source()).await;

    stop_b.cancel();
    let stopped = within(job_b.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;
    within(until(|| no_read_holds(&b))).await;
    let free = limits.permits.available_permits();
    let a_in_flight = a.source().in_flight();

    assert!(stopped.is_ok(), "{stopped:?}");
    assert!(
        alone < f64::from(PER_SECOND.get()),
        "B alone made {alone:.1} calls a second, at the cap of {PER_SECOND}. A cap this low \
         holds B at one rate whether or not A keeps permits."
    );
    let kept = beside / alone;
    let broken: Vec<&str> = [
        (kept >= KEPT, "B lost its call rate"),
        (free == PERMITS.get(), "A holds a permit"),
        (a_in_flight == 0, "A has a call in flight"),
    ]
    .into_iter()
    .filter_map(|(holds, what)| (!holds).then_some(what))
    .collect();
    assert!(
        broken.is_empty(),
        "{broken:?}. B made {alone:.1} calls a second alone and {beside:.1} beside the stalled \
         A, which is {:.0}% and must be {:.0}% or more. With B idle, {free} of {PERMITS} permits \
         are free, and A has {a_in_flight} calls in flight.",
        100.0 * kept,
        100.0 * KEPT,
    );
}
