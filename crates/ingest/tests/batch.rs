//! The writer against a real database: a batch's rows and its checkpoint commit together, or
//! neither does.

mod support;

use bt_chain::{BlockSource, Chain, ChainError, RetryPolicy};
use bt_domain::{BlockNumber, BlockRef, History, Mode, Schedule, Timestamp};
use bt_ingest::{BatchSettings, Job, RunnerError, ToWriter, next_block, write_stage};
use bt_store::StoreError;
use sqlx::PgTransaction;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;
use support::{WORKER, block_ts};
use tokio::sync::{mpsc, watch};
use tokio_util::sync::CancellationToken;

/// A job that writes each block's number to `batch_rows`, and whose write fails after it wrote
/// the batch that holds `fail_at`.
struct TableJob {
    fail_at: BlockNumber,
    /// The blocks of each `write` call, in call order.
    writes: watch::Sender<Vec<Vec<u32>>>,
}

impl Job for TableJob {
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
        _: &Chain<S>,
        _: BlockRef,
    ) -> Result<BlockNumber, ChainError> {
        unreachable!("the test sends the writer its rows")
    }

    fn block_ts(rows: &BlockNumber) -> Timestamp {
        block_ts(*rows)
    }

    async fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[BlockNumber],
    ) -> Result<(), StoreError> {
        self.writes
            .send_modify(|writes| writes.push(batch.iter().map(|n| n.get()).collect()));
        let blocks: Vec<i64> = batch.iter().map(|n| n.get().into()).collect();
        sqlx::query("INSERT INTO batch_rows SELECT * FROM UNNEST($1::int8[])")
            .bind(blocks)
            .execute(&mut **tx)
            .await?;

        if batch.contains(&self.fail_at) {
            return Err(StoreError::Overflow {
                column: "test",
                value: self.fail_at.get().into(),
            });
        }
        Ok(())
    }
}

#[tokio::test]
async fn batch_commits_rows_and_checkpoint_together() {
    let store = support::test_db().await;
    let mut schema = store.begin().await.unwrap();
    sqlx::query("CREATE TABLE batch_rows (block int8 PRIMARY KEY)")
        .execute(&mut *schema)
        .await
        .unwrap();
    schema.commit().await.unwrap();
    next_block::<TableJob>(&store, Mode::Backfill, BlockNumber::new(1))
        .await
        .unwrap();
    let job = Arc::new(TableJob {
        fail_at: BlockNumber::new(5),
        writes: watch::Sender::new(Vec::new()),
    });
    let (tx, rx) = mpsc::channel(8);
    for n in (1..=6).map(BlockNumber::new) {
        tx.send(ToWriter::Rows(n, n)).await.unwrap();
    }
    tx.send(ToWriter::End).await.unwrap();
    let settings = BatchSettings {
        blocks: NonZeroUsize::new(3).unwrap(),
        max_wait: Duration::from_secs(3600),
    };

    let err = write_stage(
        Arc::clone(&job),
        store.clone(),
        rx,
        watch::channel(None).1,
        settings,
        RetryPolicy::default(),
        CancellationToken::new(),
    )
    .await
    .unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Store(StoreError::Overflow { value: 5, .. })
        ),
        "{err:?}"
    );
    assert_eq!(*job.writes.borrow(), [[1, 2, 3], [4, 5, 6]]);
    let stored: Vec<i64> = sqlx::query_scalar("SELECT block FROM batch_rows ORDER BY block")
        .fetch_all(&mut *store.begin().await.unwrap())
        .await
        .unwrap();
    assert_eq!(stored, [1, 2, 3]);
    let cp = store.checkpoint(WORKER).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(3));
    assert_eq!(cp.last_block_ts, block_ts(BlockNumber::new(3)));
}
