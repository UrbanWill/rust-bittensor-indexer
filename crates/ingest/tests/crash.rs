//! A run that stops partway through a batch: a read that fails after every retry, a commit that
//! fails and is made again, a commit that is made again after it succeeded, and a cancel while a
//! commit waits for its next attempt.

use bt_test_support::ingest as support;

use bt_chain::{BlockSource, Chain, ChainError, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, BlockRef, Checkpoint, Keeps, Schedule, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Stopped,
    Supervisor, run_range,
};
use bt_store::{Store, StoreError};
use sqlx::PgTransaction;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;
use support::{Events, LIMIT, WORKER, block_ts, blocks, within};
use tokio::sync::watch;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

const HOUR: Duration = Duration::from_secs(3600);
const INSERT_THAT_FAILS_ON_A_DUPLICATE: &str =
    "INSERT INTO crash_rows SELECT * FROM UNNEST($1::int8[])";

struct Numbers {
    failing_writes: u32,
    writes: watch::Sender<u32>,
}

impl Numbers {
    fn new(failing_writes: u32) -> Self {
        Numbers {
            failing_writes,
            writes: watch::Sender::new(0),
        }
    }
}

impl Job for Numbers {
    const NAME: &'static str = WORKER;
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
        (*rows, block_ts(*rows))
    }

    async fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[BlockNumber],
    ) -> Result<(), StoreError> {
        let blocks: Vec<i64> = batch.iter().map(|n| n.get().into()).collect();
        sqlx::query(INSERT_THAT_FAILS_ON_A_DUPLICATE)
            .bind(blocks)
            .execute(&mut **tx)
            .await?;

        let mut call = 0;
        self.writes.send_modify(|writes| {
            *writes += 1;
            call = *writes;
        });
        if call <= self.failing_writes {
            return Err(StoreError::Db(sqlx::Error::PoolTimedOut));
        }
        Ok(())
    }
}

async fn db() -> Result<Store, StoreError> {
    let store = support::test_db().await;
    let mut schema = store.begin().await?;
    sqlx::query("CREATE TABLE crash_rows (block int8 PRIMARY KEY)")
        .execute(&mut *schema)
        .await?;
    schema.commit().await?;

    Ok(store)
}

async fn stored(store: &Store) -> Result<Vec<i64>, StoreError> {
    let blocks = sqlx::query_scalar("SELECT block FROM crash_rows ORDER BY block")
        .fetch_all(&mut *store.begin().await?)
        .await?;

    Ok(blocks)
}

async fn follow(
    job: Numbers,
    store: &Store,
    retry: RetryPolicy,
    token: CancellationToken,
) -> Result<Supervisor, StoreError> {
    let from = support::checkpoint_at(store, BlockNumber::new(1)).await;

    Ok(follow_from(job, store, from, retry, token))
}

/// Starts `job` over block 1 alone, with its reads going on from `from`.
fn follow_from(
    job: Numbers,
    store: &Store,
    from: Checkpoint,
    retry: RetryPolicy,
    token: CancellationToken,
) -> Supervisor {
    let first = BlockNumber::new(1);
    let plan = ReadPlan {
        from,
        until: Some(first),
    };
    let (_, head) = watch::channel(support::head(1));
    let deps = RunnerDeps {
        chain: Arc::new(support::chain(FixtureSource::synthetic(first..=first)).for_worker(WORKER)),
        store: store.clone(),
        head,
    };
    let mut supervisor = Supervisor::new(token);
    supervisor.spawn_job(
        job,
        deps,
        plan,
        support::in_every_mode(NonZeroUsize::MIN, BatchSettings::LIVE),
        NonZeroUsize::MIN,
        retry,
    );

    supervisor
}

#[tokio::test]
async fn crash_mid_batch() {
    let range = blocks(1..=500);
    let node = || FixtureSource::synthetic(range.clone());
    let store = db().await.unwrap();

    let lost_at_300 = support::chain(node().fail_at(BlockNumber::new(300)));
    let crashed = run_range(Numbers::new(0), lost_at_300, &store, range.clone()).await;
    let after_the_crash = stored(&store).await.unwrap();
    let left_at = store.checkpoint(WORKER).await.unwrap().last_block;
    run_range(
        Numbers::new(0),
        support::chain(node()),
        &store,
        range.clone(),
    )
    .await
    .unwrap();

    let clean = db().await.unwrap();
    run_range(Numbers::new(0), support::chain(node()), &clean, range)
        .await
        .unwrap();

    assert!(
        matches!(
            crashed,
            Err(RunnerError::Chain(ChainError::Disconnected { .. }))
        ),
        "{crashed:?}"
    );
    assert_eq!(left_at, BlockNumber::new(299));
    assert_eq!(after_the_crash, (1..=299).collect::<Vec<i64>>());
    assert_eq!(
        stored(&store).await.unwrap(),
        (1..=500).collect::<Vec<i64>>()
    );
    assert_eq!(
        support::dump_tables(&store).await,
        support::dump_tables(&clean).await
    );
}

#[tokio::test]
async fn commit_that_fails_once_is_made_again_in_a_new_transaction() {
    let store = db().await.unwrap();
    let job = Numbers::new(1);
    let writes = job.writes.subscribe();
    // The bound counts from the start of the first attempt, which a busy machine can stretch
    // past the 100 ms of `quick_retry`. The second attempt must still happen.
    let retry = RetryPolicy {
        give_up_after: support::LIMIT,
        ..support::quick_retry()
    };

    let supervisor = follow(job, &store, retry, CancellationToken::new())
        .await
        .unwrap();
    within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .unwrap();

    assert_eq!(*writes.borrow(), 2);
    assert_eq!(stored(&store).await.unwrap(), [1]);
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(1)
    );
}

/// A commit whose reply is lost has committed, and the writer makes it again with the same
/// batch. Here a second writer stands for that second attempt: it goes on from the checkpoint
/// as it was before block 1, after block 1 is committed.
#[tokio::test]
async fn commit_of_a_batch_the_checkpoint_already_holds_succeeds_and_writes_nothing() {
    let store = db().await.unwrap();
    let before_block_1 = support::checkpoint_at(&store, BlockNumber::new(1)).await;
    let first = follow(
        Numbers::new(0),
        &store,
        support::quick_retry(),
        CancellationToken::new(),
    )
    .await
    .unwrap();
    within(first.run(DEFAULT_SHUTDOWN_TIMEOUT)).await.unwrap();
    let committed = support::dump_tables(&store).await;
    let again = Numbers::new(0);
    let writes = again.writes.subscribe();

    let second = follow_from(
        again,
        &store,
        before_block_1,
        support::quick_retry(),
        CancellationToken::new(),
    );
    let ended = within(second.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert!(ended.is_ok(), "{ended:?}");
    assert_eq!(*writes.borrow(), 0);
    assert_eq!(support::dump_tables(&store).await, committed);
    assert_eq!(committed["crash_rows"].len(), 1);
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(1)
    );
}

#[tokio::test]
async fn a_commit_that_keeps_failing_gives_up_at_its_own_time_bound() {
    let (events, _recording) = Events::record();
    let store = db().await.unwrap();
    let job = Numbers::new(u32::MAX);
    let writes = job.writes.subscribe();
    let node_retry = support::quick_retry();
    let commit_retry = RetryPolicy {
        max: Duration::from_millis(2),
        give_up_after: 5 * node_retry.give_up_after,
        ..node_retry.clone()
    };
    let supervisor = follow(job, &store, commit_retry.clone(), CancellationToken::new())
        .await
        .unwrap();
    let started = Instant::now();

    let ended = within(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT))
        .await
        .map_err(|failed| failed.error);

    let took = started.elapsed();
    assert!(
        matches!(
            ended,
            Err(RunnerError::Store(StoreError::Db(
                sqlx::Error::PoolTimedOut
            )))
        ),
        "{ended:?}"
    );
    assert!(
        took >= commit_retry.give_up_after,
        "the commit gave up after {took:?}, and a node call gives up after {:?}",
        node_retry.give_up_after
    );
    let attempts = usize::try_from(*writes.borrow()).unwrap();
    // A busy machine fits few attempts into the bound. Three are enough to show that the commit
    // was made again after a warning.
    assert!(attempts >= 3, "{attempts} attempts");
    let warnings = events.warnings_with("the attempt failed");
    assert_eq!(warnings.len(), attempts - 2, "{warnings:?}");
    let second_attempt = &warnings[0];
    for field in [
        "worker=\"test\"",
        "operation=\"commit\"",
        "block=1 ",
        "attempt=2 ",
        "error=database error ",
    ] {
        assert!(second_attempt.contains(field), "{second_attempt}");
    }
    assert!(stored(&store).await.unwrap().is_empty());
}

#[tokio::test]
async fn cancel_during_commit_backoff() {
    let store = db().await.unwrap();
    let job = Numbers::new(u32::MAX);
    let mut writes = job.writes.subscribe();
    let wait_an_hour = RetryPolicy {
        first: HOUR,
        max: HOUR,
        ..RetryPolicy::default()
    };
    let token = CancellationToken::new();
    let supervisor = follow(job, &store, wait_an_hour, token.clone())
        .await
        .unwrap();
    // The writer goes from the failed write to its wait with nothing to wait for in between,
    // and the test's single-threaded runtime returns here only once the writer waits.
    within(writes.wait_for(|&writes| writes == 1))
        .await
        .unwrap();

    token.cancel();
    let stopped = time::timeout(LIMIT, supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert!(matches!(stopped, Ok(Ok(Stopped::InTime))), "{stopped:?}");
    assert_eq!(*writes.borrow(), 1);
    assert!(stored(&store).await.unwrap().is_empty());
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(0)
    );
}
