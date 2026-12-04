//! Stopping a run: a cancel wakes every task that waits, a failed job stops the rest, and a task
//! that does not stop is aborted.

mod support;

use bt_chain::{Chain, FixtureError, FixtureSource, RetryPolicy, RpcLimits, VersionTable};
use bt_domain::{BlockNumber, Mode, Schedule};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, PricesJob, ReadPlan, RunnerDeps, RunnerError,
    Supervisor, next_block, read_stage,
};
use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};
use support::{LIMIT, Recorder, WORKER, blocks, within};
use tokio::sync::{mpsc, watch};
use tokio::time;
use tokio_util::sync::CancellationToken;

const CONCURRENCY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const CAPACITY: NonZeroUsize = NonZeroUsize::new(4).unwrap();
const SECOND: Duration = Duration::from_secs(1);
const HOUR: Duration = Duration::from_secs(3600);

const HELD: BatchSettings = BatchSettings {
    blocks: NonZeroUsize::new(500).unwrap(),
    max_wait: HOUR,
};

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];
const HEAD: BlockNumber = BlockNumber::new(9_490_003);

fn recorded() -> Result<FixtureSource, FixtureError> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    FixtureSource::load(&fixtures, &CASES)
}

fn follow_from(next: BlockNumber) -> ReadPlan {
    ReadPlan {
        next,
        until: None,
        concurrency: CONCURRENCY,
    }
}

async fn until(ready: impl Fn() -> bool) {
    while !ready() {
        tokio::task::yield_now().await;
    }
}

/// A chain whose every call about `block` fails, and then waits an hour before its next attempt
/// unless `token` is cancelled.
fn waiting_to_retry(block: BlockNumber, token: &CancellationToken) -> Arc<Chain<FixtureSource>> {
    let limits = RpcLimits {
        retry: RetryPolicy {
            first: HOUR,
            max: HOUR,
            ..RetryPolicy::default()
        },
        ..RpcLimits::default()
    };
    let source = FixtureSource::synthetic(block..=block).fail_at(block);

    Arc::new(Chain::new(source, limits, token.clone()))
}

async fn failed_once(chain: &Chain<FixtureSource>) {
    let source = chain.source();
    within(until(|| source.calls() > 0 && source.in_flight() == 0)).await;
}

#[tokio::test]
async fn shutdown_while_waiting() {
    let store = support::test_db().await;
    let chain = Arc::new(support::chain(FixtureSource::synthetic(blocks(1..=4))));
    let job = Recorder::new(Schedule::EveryBlock);
    let mut reads = job.reads.subscribe();
    let (_heads, head) = watch::channel(support::head(4));
    let next = next_block::<Recorder>(&store, Mode::Live, BlockNumber::new(1))
        .await
        .unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    let deps = RunnerDeps {
        chain: Arc::clone(&chain),
        store: store.clone(),
        head,
    };
    supervisor.spawn_job(
        job,
        deps,
        follow_from(next),
        HELD,
        CAPACITY,
        RetryPolicy::default(),
    );
    within(reads.wait_for(|reads| reads.len() == 4))
        .await
        .unwrap();
    let before = store.checkpoint(WORKER).await.unwrap().last_block;

    token.cancel();
    let stopped = time::timeout(SECOND, supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert_eq!(before, BlockNumber::new(0));
    assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(4)
    );
    assert_eq!(chain.source().in_flight(), 0);
}

#[tokio::test]
async fn shutdown_failed_job_cancels_the_rest() {
    let store = support::test_db().await;
    let table = VersionTable::seed().unwrap();
    let node = recorded().unwrap().with_specs(table.clone());
    let slow = recorded().unwrap().with_latency(HOUR..=HOUR);
    let slow = Arc::new(support::chain(slow));
    let broken = FixtureSource::synthetic(HEAD..=HEAD).panic_at(HEAD);
    let prices_from = next_block::<PricesJob>(&store, Mode::Live, HEAD)
        .await
        .unwrap();
    let failing_from = next_block::<Recorder>(&store, Mode::Live, HEAD)
        .await
        .unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    let (heads, head) = watch::channel(None);
    supervisor.spawn_head(
        Arc::new(support::chain(node)),
        store.clone(),
        Arc::new(RwLock::new(table)),
        heads,
    );
    let deps = RunnerDeps {
        chain: Arc::clone(&slow),
        store: store.clone(),
        head: head.clone(),
    };
    supervisor.spawn_job(
        PricesJob,
        deps,
        follow_from(prices_from),
        BatchSettings::LIVE,
        CAPACITY,
        RetryPolicy::default(),
    );
    within(until(|| slow.source().in_flight() == 1)).await;

    let deps = RunnerDeps {
        chain: Arc::new(support::chain(broken)),
        store: store.clone(),
        head,
    };
    supervisor.spawn_job(
        Recorder::new(Schedule::EveryBlock),
        deps,
        follow_from(failing_from),
        BatchSettings::LIVE,
        CAPACITY,
        RetryPolicy::default(),
    );
    let stopped = time::timeout(SECOND, supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert!(
        matches!(
            &stopped,
            Ok(Err(RunnerError::ReadPanicked { block, source }))
                if *block == HEAD && source.is_panic()
        ),
        "{stopped:?}"
    );
    assert!(token.is_cancelled());
    // An aborted read ends when the runtime next polls it.
    let aborted = time::timeout(LIMIT, until(|| slow.source().in_flight() == 0)).await;
    assert!(
        aborted.is_ok(),
        "a read of the other job is still in flight"
    );
    assert_eq!(slow.source().calls(), 1);
    let stored = store.chain_head().await.unwrap();
    assert_eq!(stored.map(|head| head.number), Some(HEAD));
}

#[tokio::test]
async fn shutdown_stuck_task_is_aborted_at_timeout() {
    let store = support::test_db().await;
    let first = BlockNumber::new(1);
    let job = Recorder {
        stall_at: Some(first),
        ..Recorder::new(Schedule::EveryBlock)
    };
    let mut writes = job.writes.subscribe();
    let (_heads, head) = watch::channel(support::head(1));
    let next = next_block::<Recorder>(&store, Mode::Live, first)
        .await
        .unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    let deps = RunnerDeps {
        chain: Arc::new(support::chain(FixtureSource::synthetic(first..=first))),
        store: store.clone(),
        head,
    };
    supervisor.spawn_job(
        job,
        deps,
        follow_from(next),
        BatchSettings::LIVE,
        CAPACITY,
        RetryPolicy::default(),
    );
    within(writes.wait_for(|writes| !writes.is_empty()))
        .await
        .unwrap();
    let shutdown_timeout = Duration::from_millis(300);

    token.cancel();
    let cancelled = Instant::now();
    let stopped = within(supervisor.run(shutdown_timeout)).await;
    let took = cancelled.elapsed();

    assert!(stopped.is_ok(), "{stopped:?}");
    assert!(took >= shutdown_timeout, "run returned after {took:?}");
    assert!(
        writes.has_changed().is_err(),
        "the write that never returns still holds the job"
    );
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(0)
    );
}

#[tokio::test]
async fn shutdown_during_the_head_retry_wait_is_ok() {
    let store = support::test_db().await;
    let token = CancellationToken::new();
    let chain = waiting_to_retry(BlockNumber::new(5), &token);
    let table = Arc::new(RwLock::new(VersionTable::seed().unwrap()));
    let (heads, _head) = watch::channel(None);
    let mut supervisor = Supervisor::new(token.clone());
    supervisor.spawn_head(Arc::clone(&chain), store, table, heads);
    let running = tokio::spawn(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT));
    failed_once(&chain).await;

    token.cancel();
    let stopped = within(running).await.unwrap();

    assert!(stopped.is_ok(), "{stopped:?}");
    assert_eq!(chain.source().calls(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_during_a_read_retry_wait_is_ok() {
    let first = BlockNumber::new(1);
    for round in 0..50 {
        let token = CancellationToken::new();
        let chain = waiting_to_retry(first, &token);
        let (_heads, head) = watch::channel(support::head(1));
        let (tx, _rx) = mpsc::channel(CAPACITY.get());
        let reading = tokio::spawn(read_stage(
            Arc::new(Recorder::new(Schedule::EveryBlock)),
            Arc::clone(&chain),
            head,
            follow_from(first),
            tx,
            token.clone(),
        ));
        failed_once(&chain).await;

        token.cancel();
        let stopped = within(reading).await.unwrap();

        assert!(stopped.is_ok(), "round {round}: {stopped:?}");
    }
}
