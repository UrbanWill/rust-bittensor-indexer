//! The `checkpoint` rows against a real database.

mod support;

use bt_domain::{
    BlockHash, BlockNumber, BlockRef, BlockState, Checkpoint, JobStart, Mode, NetUid, PricePoint,
    PriceSource, Prices, Rao, SpecAt, SpecVersion, Timestamp,
};
use bt_store::{CheckpointUpdate, Store, StoreError, commit_checkpoint, insert_prices};
use chrono::{DateTime, TimeZone, Utc};
use sqlx::{Connection, PgConnection};

fn ts(secs: i64) -> Timestamp {
    Timestamp(Utc.timestamp_opt(secs, 0).unwrap())
}

fn update(last_block: u32, secs: i64, target_block: u32) -> CheckpointUpdate {
    CheckpointUpdate {
        worker: "prices",
        mode: Mode::Live,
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
            alpha_reserve: 3,
            alpha_out: 4,
            lifetime_volume: 5,
        }],
    }
}

fn committed(cp: &Checkpoint) -> (Mode, u32, u32, Timestamp, u32, f32) {
    (
        cp.mode,
        cp.start_block.get(),
        cp.last_block.get(),
        cp.last_block_ts,
        cp.target_block.get(),
        cp.blocks_per_sec,
    )
}

async fn price_rows(url: &str) -> Result<i64, sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query_scalar("SELECT count(*) FROM subnet_price")
        .fetch_one(&mut conn)
        .await
}

async fn commit(store: &Store, cp: CheckpointUpdate) -> Result<(), StoreError> {
    let mut tx = store.begin().await?;
    commit_checkpoint(&mut tx, cp).await?;
    tx.commit().await?;

    Ok(())
}

#[tokio::test]
async fn a_new_row_has_committed_nothing_before_its_start_block() {
    let (store, _) = support::migrated().await;

    store
        .create_checkpoint("prices", Mode::Live, BlockNumber::new(9_640_000))
        .await
        .unwrap();

    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.worker, "prices");
    assert_eq!(
        committed(&cp),
        (Mode::Live, 9_640_000, 9_639_999, ts(0), 9_639_999, 0.0)
    );
    assert_eq!(cp.start_block_ts, None);
    assert_eq!(cp.start(), None);
}

#[tokio::test]
async fn the_first_commit_sets_the_start_time_and_no_later_commit_moves_it() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint("prices", Mode::Backfill, BlockNumber::new(100))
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
    commit(&store, first_batch).await.unwrap();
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

#[tokio::test]
async fn creating_a_row_again_keeps_the_first_one() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint("prices", Mode::Live, BlockNumber::new(9_640_000))
        .await
        .unwrap();
    let first = store.checkpoint("prices").await.unwrap();

    store
        .create_checkpoint("prices", Mode::Backfill, BlockNumber::new(9_640_100))
        .await
        .unwrap();

    assert_eq!(store.checkpoint("prices").await.unwrap(), first);
}

#[tokio::test]
async fn a_commit_advances_the_row_and_never_moves_it_back() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint("prices", Mode::Live, BlockNumber::new(100))
        .await
        .unwrap();

    commit(&store, update(103, 1_739_482_872, 105))
        .await
        .unwrap();
    let advanced = store.checkpoint("prices").await.unwrap();
    commit(&store, update(103, 1_739_482_999, 106))
        .await
        .unwrap();
    commit(&store, update(101, 1_739_482_848, 106))
        .await
        .unwrap();

    assert_eq!(
        committed(&advanced),
        (Mode::Live, 100, 103, ts(1_739_482_872), 105, 1.5)
    );
    assert_eq!(store.checkpoint("prices").await.unwrap(), advanced);
}

#[tokio::test]
async fn a_commit_writes_the_mode_of_the_job() {
    let (store, _) = support::migrated().await;
    store
        .create_checkpoint("prices", Mode::Backfill, BlockNumber::new(100))
        .await
        .unwrap();

    let behind = CheckpointUpdate {
        mode: Mode::Backfill,
        ..update(100, 1_739_482_836, 200)
    };
    commit(&store, behind).await.unwrap();
    let after_the_first = store.checkpoint("prices").await.unwrap().mode;
    commit(&store, update(200, 1_739_484_036, 200))
        .await
        .unwrap();

    assert_eq!(after_the_first, Mode::Backfill);
    assert_eq!(store.checkpoint("prices").await.unwrap().mode, Mode::Live);
}

#[tokio::test]
async fn rows_and_checkpoint_commit_together_or_not_at_all() {
    let (store, url) = support::migrated().await;
    store
        .create_checkpoint("prices", Mode::Live, BlockNumber::new(100))
        .await
        .unwrap();
    let before = store.checkpoint("prices").await.unwrap();

    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &[prices(100, 1_739_482_836)])
        .await
        .unwrap();
    commit_checkpoint(&mut tx, update(100, 1_739_482_836, 100))
        .await
        .unwrap();
    drop(tx);

    assert_eq!(price_rows(&url).await.unwrap(), 0);
    assert_eq!(store.checkpoint("prices").await.unwrap(), before);

    let mut tx = store.begin().await.unwrap();
    insert_prices(&mut tx, &[prices(100, 1_739_482_836)])
        .await
        .unwrap();
    commit_checkpoint(&mut tx, update(100, 1_739_482_836, 100))
        .await
        .unwrap();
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
            .create_checkpoint(worker, Mode::Backfill, BlockNumber::new(start))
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
        .create_checkpoint("prices", Mode::Live, BlockNumber::new(100))
        .await
        .unwrap();
    let before: DateTime<Utc> = store.checkpoint("prices").await.unwrap().updated_at.0;

    commit(&store, update(100, 1_739_482_836, 100))
        .await
        .unwrap();

    assert!(store.checkpoint("prices").await.unwrap().updated_at.0 > before);
}
