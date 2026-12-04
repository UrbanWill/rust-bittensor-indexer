//! A run that stops partway through a batch: a read that fails after every retry, a commit that
//! fails and is made again, and a cancel while a commit waits for its next attempt.

mod support;

use bt_chain::{BlockSource, Chain, ChainError, FixtureSource, RetryPolicy};
use bt_domain::{BlockNumber, BlockRef, History, Mode, Schedule, Timestamp};
use bt_ingest::{
    BatchSettings, DEFAULT_SHUTDOWN_TIMEOUT, Job, ReadPlan, RunnerDeps, RunnerError, Supervisor,
    next_block, run_range,
};
use bt_store::{Store, StoreError};
use sqlx::PgTransaction;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;
use support::{WORKER, block_ts, blocks, within};
use tokio::sync::watch;
use tokio::time;
use tokio_util::sync::CancellationToken;

const SECOND: Duration = Duration::from_secs(1);
const HOUR: Duration = Duration::from_secs(3600);

/// A job over `FixtureSource::synthetic` blocks that writes each block's number to `crash_rows`.
struct Numbers {
    /// How many of the first writes fail, after they wrote their rows, as a database with no
    /// free connection does. The runner retries that error.
    failing_writes: u32,
    /// How many times `write` was called.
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

    fn history(&self) -> History {
        History::Latest
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        support::synthetic_number(chain, at).await
    }

    fn block_ts(rows: &BlockNumber) -> Timestamp {
        block_ts(*rows)
    }

    async fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[BlockNumber],
    ) -> Result<(), StoreError> {
        let blocks: Vec<i64> = batch.iter().map(|n| n.get().into()).collect();
        // A plain insert, so a block that is written twice fails the run on the primary key.
        sqlx::query("INSERT INTO crash_rows SELECT * FROM UNNEST($1::int8[])")
            .bind(blocks)
            .execute(&mut **tx)
            .await?;

        // Counted last, so the write waits for nothing after a test sees the count.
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

/// A migrated database with the table `Numbers` writes.
async fn db() -> Result<Store, StoreError> {
    let store = support::test_db().await;
    let mut schema = store.begin().await?;
    sqlx::query("CREATE TABLE crash_rows (block int8 PRIMARY KEY)")
        .execute(&mut *schema)
        .await?;
    schema.commit().await?;

    Ok(store)
}

/// The blocks in `crash_rows`, in order.
async fn stored(store: &Store) -> Result<Vec<i64>, StoreError> {
    let blocks = sqlx::query_scalar("SELECT block FROM crash_rows ORDER BY block")
        .fetch_all(&mut *store.begin().await?)
        .await?;

    Ok(blocks)
}

/// Starts `job` at block 1 under `token`, following a head at block 1, committing each block as
/// it arrives, with `retry` for its commits.
async fn follow(
    job: Numbers,
    store: &Store,
    retry: RetryPolicy,
    token: CancellationToken,
) -> Result<Supervisor, StoreError> {
    let first = BlockNumber::new(1);
    let plan = ReadPlan {
        next: next_block::<Numbers>(store, Mode::Live, first).await?,
        until: Some(first),
        concurrency: NonZeroUsize::MIN,
    };
    let (_, head) = watch::channel(support::head(1));
    let deps = RunnerDeps {
        chain: Arc::new(support::chain(FixtureSource::synthetic(first..=first))),
        store: store.clone(),
        head,
    };
    let mut supervisor = Supervisor::new(token);
    supervisor.spawn_job(
        job,
        deps,
        plan,
        BatchSettings::LIVE,
        NonZeroUsize::MIN,
        retry,
    );

    Ok(supervisor)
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
            Err(RunnerError::Chain(ChainError::Disconnected(_)))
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

    let supervisor = follow(
        job,
        &store,
        support::quick_retry(),
        CancellationToken::new(),
    )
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
    let stopped = time::timeout(SECOND, supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT)).await;

    assert!(matches!(stopped, Ok(Ok(()))), "{stopped:?}");
    assert_eq!(*writes.borrow(), 1);
    assert!(stored(&store).await.unwrap().is_empty());
    assert_eq!(
        store.checkpoint(WORKER).await.unwrap().last_block,
        BlockNumber::new(0)
    );
}
