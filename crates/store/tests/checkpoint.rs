//! The `checkpoint` rows against a real database.

use bt_test_support::db as support;

use bt_domain::{
    Alpha, BlockHash, BlockNumber, BlockRef, BlockState, Checkpoint, Disposition, HasDisposition,
    JobName, JobStart, NetUid, PricePoint, PriceSource, Prices, Rao, RaoSum, SpecAt, SpecVersion,
    Start, Timestamp,
};
use bt_store::{CheckpointUpdate, Store, StoreError, insert_prices, lock_checkpoint};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{Connection, PgConnection};
use std::time::Duration;

fn ts(secs: i64) -> Timestamp {
    Timestamp(Utc.timestamp_opt(secs, 0).unwrap())
}

fn update(last_block: u32, secs: i64, target_block: u32) -> CheckpointUpdate {
    CheckpointUpdate {
        worker: "prices",
        last_block: BlockNumber::new(last_block),
        last_block_ts: ts(secs),
        first_block_ts: ts(secs),
        target_block: BlockNumber::new(target_block),
        blocks_per_sec: 1.5,
    }
}

fn prices(number: u32, secs: i64) -> Prices {
    Prices {
        state: BlockState {
            at: BlockRef {
                number: BlockNumber::new(number),
                hash: BlockHash([7; 32]),
                spec: SpecAt {
                    executed_by: SpecVersion::new(300),
                    state: SpecVersion::new(300),
                },
            },
            ts: ts(secs),
        },
        source: PriceSource::AllSubnetsApi,
        points: vec![PricePoint {
            netuid: NetUid::new(1),
            price: Rao::new(1),
            tao_reserve: Rao::new(2),
            alpha_reserve: Alpha::new(3),
            alpha_out: Alpha::new(4),
            lifetime_volume: RaoSum::new(5),
        }],
    }
}

fn committed(cp: &Checkpoint) -> (u32, u32, Option<Timestamp>, Option<u32>, f32) {
    (
        cp.start_block.get(),
        cp.last_block.get(),
        cp.last_block_ts,
        cp.target_block.map(BlockNumber::get),
        cp.blocks_per_sec,
    )
}

async fn price_rows(url: &str) -> Result<i64, sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query_scalar("SELECT count(*) FROM subnet_price")
        .fetch_one(&mut conn)
        .await
}

/// Commits `cp` with no rows, as the writer commits a batch. `false` when the row was already
/// at the batch's last block, so there was nothing to commit.
async fn commit(store: &Store, cp: CheckpointUpdate) -> Result<bool, StoreError> {
    let mut tx = store.begin().await?;
    let Some(locked) = lock_checkpoint(&mut tx, cp).await? else {
        return Ok(false);
    };
    locked.advance(&mut tx).await?;
    tx.commit().await?;

    Ok(true)
}

#[tokio::test]
async fn a_new_row_has_committed_nothing_before_its_start_block() {
    let (store, _) = support::migrated().await;

    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(9_640_000),
            Start::Block(BlockNumber::new(9_640_000)),
        )
        .await
        .unwrap();

    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.worker, "prices");
    assert_eq!(committed(&cp), (9_640_000, 9_639_999, None, None, 0.0));
    assert_eq!(cp.start_block_ts, None);
    assert_eq!(cp.start(), None);
}

#[tokio::test]
async fn the_first_commit_sets_the_start_time_and_no_later_commit_moves_it() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    let first_batch = CheckpointUpdate {
        first_block_ts: ts(1_739_482_836),
        ..update(103, 1_739_482_872, 200)
    };
    let second_batch = CheckpointUpdate {
        first_block_ts: ts(1_739_482_884),
        ..update(106, 1_739_482_908, 200)
    };

    commit(&store, first_batch).await.unwrap();
    let after_the_first = store.checkpoint("prices").await.unwrap();
    commit(&store, second_batch).await.unwrap();
    let after_the_rest = store.checkpoint("prices").await.unwrap();

    assert_eq!(after_the_first.start_block_ts, Some(ts(1_739_482_836)));
    assert_eq!(
        after_the_first.start(),
        Some(JobStart {
            block: BlockNumber::new(100),
            ts: ts(1_739_482_836),
        })
    );
    assert_eq!(after_the_rest.start_block_ts, Some(ts(1_739_482_836)));
    assert_eq!(after_the_rest.last_block, BlockNumber::new(106));
}

/// Migration 0008 leaves `start_block_ts` empty for a job that committed blocks but kept no row
/// at or after its start block. Its next commit gives it the time of that commit's first block,
/// which is later than the true start, so a span from it is never too long.
#[tokio::test]
async fn a_commit_sets_the_start_time_that_a_row_with_committed_blocks_lacks() {
    let (store, url) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    commit(&store, update(103, 1_739_482_872, 200))
        .await
        .unwrap();
    support::execute_at(
        &url,
        "UPDATE checkpoint SET start_block_ts = NULL WHERE worker = 'prices'",
    )
    .await
    .unwrap();
    let next_batch = CheckpointUpdate {
        first_block_ts: ts(1_739_482_884),
        ..update(106, 1_739_482_908, 200)
    };

    commit(&store, next_batch).await.unwrap();

    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.start_block_ts, Some(ts(1_739_482_884)));
    assert_eq!(cp.last_block, BlockNumber::new(106));
}

#[tokio::test]
async fn creating_a_row_again_keeps_the_first_one() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(9_640_000),
            Start::Block(BlockNumber::new(9_640_000)),
        )
        .await
        .unwrap();
    let first = store.checkpoint("prices").await.unwrap();

    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(9_640_100),
            Start::Block(BlockNumber::new(9_640_100)),
        )
        .await
        .unwrap();

    assert_eq!(store.checkpoint("prices").await.unwrap(), first);
}

#[tokio::test]
async fn a_commit_advances_the_row_and_a_retry_of_it_changes_nothing() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();

    let first = commit(&store, update(103, 1_739_482_872, 105)).await;
    let advanced = store.checkpoint("prices").await.unwrap();
    let retried = commit(&store, update(103, 1_739_482_999, 106)).await;

    assert!(matches!(first, Ok(true)), "{first:?}");
    assert!(matches!(retried, Ok(false)), "{retried:?}");
    assert_eq!(
        committed(&advanced),
        (100, 103, Some(ts(1_739_482_872)), Some(105), 1.5)
    );
    assert_eq!(store.checkpoint("prices").await.unwrap(), advanced);
}

#[tokio::test]
async fn a_commit_that_ends_below_the_row_fails_and_stops_the_process() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    commit(&store, update(103, 1_739_482_872, 105))
        .await
        .unwrap();
    let advanced = store.checkpoint("prices").await.unwrap();

    let err = commit(&store, update(101, 1_739_482_848, 106))
        .await
        .unwrap_err();

    assert_eq!(
        err.to_string(),
        "the checkpoint of prices is at block 103, above block 101, the last block of this \
         commit. Another ingest process writes this database"
    );
    assert!(
        matches!(
            err,
            StoreError::StaleCommit { worker: "prices", stored, batch }
                if stored == BlockNumber::new(103) && batch == BlockNumber::new(101)
        ),
        "{err:?}"
    );
    assert_eq!(err.disposition(), Disposition::StopProcess);
    assert_eq!(store.checkpoint("prices").await.unwrap(), advanced);
}

#[tokio::test]
async fn a_commit_of_a_job_that_never_ran_is_not_found() {
    let (store, _) = support::migrated().await;

    let err = commit(&store, update(100, 1_739_482_836, 100))
        .await
        .unwrap_err();

    assert!(matches!(err, StoreError::NotFound), "{err:?}");
    assert_eq!(err.disposition(), Disposition::StopProcess);
}

/// PostgreSQL reports a wait that outlasts `lock_timeout` as SQLSTATE 55P03.
#[tokio::test]
async fn a_second_commit_waits_for_the_first_and_then_compares_with_its_row() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    let behind = update(103, 1_739_482_872, 105);
    let mut first = store.begin().await.unwrap();
    let locked = lock_checkpoint(&mut first, update(105, 1_739_482_896, 105))
        .await
        .unwrap()
        .unwrap();

    let mut second = store.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout = '100ms'")
        .execute(&mut *second)
        .await
        .unwrap();
    let while_the_first_is_open = lock_checkpoint(&mut second, behind).await;
    drop(second);
    locked.advance(&mut first).await.unwrap();
    first.commit().await.unwrap();
    let after_the_first = commit(&store, behind).await;

    assert!(
        matches!(
            &while_the_first_is_open,
            Err(StoreError::Db(sqlx::Error::Database(db))) if db.code().as_deref() == Some("55P03")
        ),
        "{while_the_first_is_open:?}"
    );
    assert!(
        matches!(after_the_first, Err(StoreError::StaleCommit { .. })),
        "{after_the_first:?}"
    );
}

#[tokio::test]
async fn rows_and_checkpoint_commit_together_or_not_at_all() {
    let (store, url) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    let before = store.checkpoint("prices").await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let locked = lock_checkpoint(&mut tx, update(100, 1_739_482_836, 100))
        .await
        .unwrap()
        .unwrap();
    insert_prices(&mut tx, &[prices(100, 1_739_482_836)])
        .await
        .unwrap();
    locked.advance(&mut tx).await.unwrap();
    drop(tx);

    assert_eq!(price_rows(&url).await.unwrap(), 0);
    assert_eq!(store.checkpoint("prices").await.unwrap(), before);

    let mut tx = store.begin().await.unwrap();
    let locked = lock_checkpoint(&mut tx, update(100, 1_739_482_836, 100))
        .await
        .unwrap()
        .unwrap();
    insert_prices(&mut tx, &[prices(100, 1_739_482_836)])
        .await
        .unwrap();
    locked.advance(&mut tx).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(price_rows(&url).await.unwrap(), 1);
    assert_eq!(
        store.checkpoint("prices").await.unwrap().last_block,
        BlockNumber::new(100)
    );
}

#[tokio::test]
async fn reading_a_job_that_never_ran_is_not_found() {
    let (store, _) = support::migrated().await;

    let err = store.checkpoint("prices").await.unwrap_err();

    assert!(matches!(err, StoreError::NotFound), "{err:?}");
}

#[tokio::test]
async fn every_row_reads_back_in_worker_order() {
    let (store, _) = support::migrated().await;
    for (worker, start) in [("validators", 9_639_900), ("prices", 9_640_000)] {
        store
            .create_checkpoint(
                worker,
                BlockNumber::new(start),
                Start::Block(BlockNumber::new(start)),
            )
            .await
            .unwrap();
    }

    let rows = store.checkpoints().await.unwrap();

    let summary: Vec<(&str, u32)> = rows
        .iter()
        .map(|cp| (cp.worker.as_str(), cp.start_block.get()))
        .collect();
    assert_eq!(summary, [("prices", 9_640_000), ("validators", 9_639_900)]);
}

#[tokio::test]
async fn a_commit_sets_updated_at_to_the_commit_time() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint(
            "prices",
            BlockNumber::new(100),
            Start::Block(BlockNumber::new(100)),
        )
        .await
        .unwrap();
    let before: DateTime<Utc> = store.checkpoint("prices").await.unwrap().updated_at.0;

    commit(&store, update(100, 1_739_482_836, 100))
        .await
        .unwrap();

    assert!(store.checkpoint("prices").await.unwrap().updated_at.0 > before);
}

#[tokio::test]
async fn a_new_row_holds_the_start_setting_it_was_created_with() {
    let (store, _) = support::migrated().await;
    let month = Start::Window(Duration::from_secs(31 * 86_400));

    store
        .create_checkpoint("epochs", BlockNumber::new(9_267_662), month)
        .await
        .unwrap();
    store
        .create_checkpoint("prices", BlockNumber::new(9_490_003), Start::Head)
        .await
        .unwrap();

    let settings: Vec<_> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| (cp.worker, cp.start))
        .collect();
    assert_eq!(
        settings,
        [
            ("epochs".to_owned(), Some(month)),
            ("prices".to_owned(), Some(Start::Head)),
        ]
    );
}

#[tokio::test]
async fn a_row_without_a_start_setting_adopts_one_and_a_row_with_one_keeps_it() {
    let (store, url) = support::migrated().await;
    let block = BlockNumber::new(100);
    store
        .create_checkpoint("prices", block, Start::Block(block))
        .await
        .unwrap();
    support::execute_at(&url, "UPDATE checkpoint SET start_setting = NULL")
        .await
        .unwrap();
    let before = store.checkpoint("prices").await.unwrap().start;

    let adopted = store.adopt_start("prices", Start::Full).await.unwrap();
    let again = store.adopt_start("prices", Start::Head).await.unwrap();
    let no_row = store.adopt_start("epochs", Start::Head).await.unwrap();

    assert_eq!(before, None);
    assert_eq!((adopted, again, no_row), (true, false, false));
    let after = store.checkpoint("prices").await.unwrap().start;
    assert_eq!(after, Some(Start::Full));
}

#[tokio::test]
async fn a_stored_start_setting_that_is_no_setting_fails_the_read() {
    let (store, url) = support::migrated().await;
    let block = BlockNumber::new(100);
    store
        .create_checkpoint("prices", block, Start::Block(block))
        .await
        .unwrap();
    support::execute_at(&url, "UPDATE checkpoint SET start_setting = 'latest'")
        .await
        .unwrap();

    let err = store.checkpoint("prices").await.unwrap_err();

    let StoreError::Db(source) = err else {
        panic!("{err:?}");
    };
    assert_eq!(
        source.to_string(),
        "error occurred while decoding column start_setting: `latest` is not `head`, \
         `block:<number>`, `window:<duration>`, or `full`"
    );
}

#[tokio::test]
async fn a_deleted_row_is_gone_and_the_rows_the_job_stored_stay() {
    let (store, url) = support::migrated().await;
    let block = BlockNumber::new(100);
    for worker in ["prices", "epochs"] {
        store
            .create_checkpoint(worker, block, Start::Block(block))
            .await
            .unwrap();
    }
    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &[prices(100, 1_739_482_836)])
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let deleted = store.delete_checkpoint("prices").await.unwrap();
    let again = store.delete_checkpoint("prices").await.unwrap();

    assert_eq!((deleted, again), (true, false));
    let left: Vec<String> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| cp.worker)
        .collect();
    assert_eq!(left, ["epochs"]);
    assert_eq!(price_rows(&url).await.unwrap(), 1);
}

#[tokio::test]
async fn a_rewind_moves_the_row_back_inside_its_history_and_nowhere_else() {
    let (store, _) = support::migrated().await;
    let block = BlockNumber::new(100);
    store
        .create_checkpoint("prices", block, Start::Block(block))
        .await
        .unwrap();
    commit(&store, update(150, 1_739_482_836, 150))
        .await
        .unwrap();
    let rewind = async |to: u32| {
        let moved = store
            .rewind_checkpoint("prices", BlockNumber::new(to))
            .await
            .unwrap();
        let cp = store.checkpoint("prices").await.unwrap();
        (moved, cp.last_block.get(), cp.last_block_ts)
    };
    let committed_at = Some(ts(1_739_482_836));

    assert_eq!(rewind(151).await, (false, 150, committed_at));
    assert_eq!(rewind(150).await, (false, 150, committed_at));
    assert_eq!(rewind(98).await, (false, 150, committed_at));
    assert_eq!(rewind(120).await, (true, 120, None));
    assert_eq!(rewind(99).await, (true, 99, None));
    let no_row = store
        .rewind_checkpoint("epochs", BlockNumber::new(120))
        .await;
    assert!(!no_row.unwrap());
    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.start_block, block);
    assert_eq!(cp.start, Some(Start::Block(block)));
}

/// A rewind to the block before `start_block` empties the row, which then holds no target and
/// no start time, as a row that never committed.
#[tokio::test]
async fn a_rewind_to_before_the_start_block_leaves_the_row_as_a_new_one() {
    let (store, _) = support::migrated().await;
    let block = BlockNumber::new(100);
    store
        .create_checkpoint("prices", block, Start::Block(block))
        .await
        .unwrap();
    let new = store.checkpoint("prices").await.unwrap();
    commit(&store, update(150, 1_739_482_836, 150))
        .await
        .unwrap();

    let moved = store
        .rewind_checkpoint("prices", BlockNumber::new(99))
        .await
        .unwrap();

    assert!(moved);
    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(committed(&cp), (100, 99, None, None, 1.5));
    assert_eq!(cp.start_block_ts, new.start_block_ts);
}

/// The next commit after a rewind sets the time that the rewind took away.
#[tokio::test]
async fn a_commit_after_a_rewind_moves_the_row_forward_again() {
    let (store, _) = support::migrated().await;
    let block = BlockNumber::new(100);
    store
        .create_checkpoint("prices", block, Start::Block(block))
        .await
        .unwrap();
    commit(&store, update(150, 1_739_482_836, 150))
        .await
        .unwrap();
    store
        .rewind_checkpoint("prices", BlockNumber::new(120))
        .await
        .unwrap();

    let moved = commit(&store, update(125, 1_739_482_536, 150))
        .await
        .unwrap();

    assert!(moved);
    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(125));
    assert_eq!(cp.last_block_ts, Some(ts(1_739_482_536)));
    assert_eq!(cp.start_block_ts, Some(ts(1_739_482_836)));
}

#[tokio::test]
async fn the_disabled_jobs_are_the_ones_the_last_start_recorded_as_off() {
    let (store, _) = support::migrated().await;
    let before_any_start = store.disabled_jobs().await.unwrap();

    store
        .set_jobs_enabled(&[
            (JobName::Prices, true),
            (JobName::Epochs, false),
            (JobName::Baskets, false),
        ])
        .await
        .unwrap();
    let first = store.disabled_jobs().await.unwrap();
    store
        .set_jobs_enabled(&[
            (JobName::Prices, false),
            (JobName::Epochs, true),
            (JobName::Baskets, false),
        ])
        .await
        .unwrap();
    let second = store.disabled_jobs().await.unwrap();

    assert_eq!(before_any_start, []);
    assert_eq!(first, [JobName::Baskets, JobName::Epochs]);
    assert_eq!(second, [JobName::Baskets, JobName::Prices]);
}

/// A newer binary may record a job that this one lacks. This binary runs no such job, so it
/// reports none as off.
#[tokio::test]
async fn a_disabled_job_of_a_name_no_job_has_is_not_reported() {
    let (store, _) = support::migrated().await;
    support::execute(
        &store,
        "INSERT INTO job (worker, enabled) VALUES ('newer-job', false), ('epochs', false)",
    )
    .await;

    assert_eq!(store.disabled_jobs().await.unwrap(), [JobName::Epochs]);
}
