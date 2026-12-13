#![allow(clippy::unwrap_used, clippy::indexing_slicing)]
//! The `epochs` job over recorded blocks, into a real database.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::BlockNumber;
use bt_ingest::{EpochsJob, Job, RunnerError, run_range};
use bt_store::{Store, StoreError};
use chrono::{DateTime, Utc};

const BEFORE_432: u32 = 8_636_145;
const POST_261: u32 = 9_260_479;
/// The block of `epochs_pre_261`, whose spec does not declare `TotalHotkeyAlphaLastEpoch`.
const PRE_261: u32 = 4_999_997;
const MEASURED_HEAD: u32 = 9_490_862;

type Row = (DateTime<Utc>, i32, i32, Vec<u8>, i64, i64);

async fn stored(store: &Store) -> Vec<Row> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT ts, block_number, netuid, hotkey, dividend, stake_at_epoch \
         FROM epoch_dividend ORDER BY netuid, hotkey, ts",
    )
    .fetch_all(&mut *tx)
    .await
    .unwrap()
}

/// The `subnet_epoch` rows: `(ts, block_number, netuid)`.
async fn stored_epochs(store: &Store) -> Vec<(DateTime<Utc>, i32, i32)> {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as("SELECT ts, block_number, netuid FROM subnet_epoch ORDER BY netuid, ts")
        .fetch_all(&mut *tx)
        .await
        .unwrap()
}

async fn expected(chain: &Chain<FixtureSource>, block: u32) -> Vec<Row> {
    let at = chain.block_ref(BlockNumber::new(block)).await.unwrap();
    let epochs = chain.epochs(at).await.unwrap();
    epochs
        .dividends
        .iter()
        .map(|d| {
            (
                epochs.state.ts.0,
                i32::try_from(block).unwrap(),
                i32::from(d.netuid.get()),
                d.hotkey.bytes().to_vec(),
                i64::try_from(d.dividend.get()).unwrap(),
                i64::try_from(d.stake_at_epoch.unwrap().get()).unwrap(),
            )
        })
        .collect()
}

#[tokio::test]
async fn the_job_stores_each_nonzero_dividend_of_an_epoch_with_its_stake() {
    let want = expected(&support::recorded_chain("epochs_before_432"), BEFORE_432).await;
    let store = support::test_db().await;

    support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_before_432"),
        &store,
        support::blocks(BEFORE_432..=BEFORE_432),
    ))
    .await
    .unwrap();

    let rows = stored(&store).await;
    assert_eq!(rows, want);
    assert_eq!(rows.len(), 58);
    assert!(rows.iter().all(|row| row.4 > 0));
    // Netuid 2 is the one subnet that ran an epoch at the block.
    let (ts, block) = (rows[0].0, i32::try_from(BEFORE_432).unwrap());
    assert_eq!(stored_epochs(&store).await, [(ts, block, 2)]);
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(BEFORE_432));
}

/// The `stake_yield` rows of `netuid`: how many, and the earning epochs of each when all agree.
async fn stored_sums(store: &Store, netuid: i32) -> (i64, Option<i32>) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as(
        "SELECT count(*), CASE WHEN min(epochs) = max(epochs) THEN min(epochs) END \
         FROM stake_yield WHERE netuid = $1",
    )
    .bind(netuid)
    .fetch_one(&mut *tx)
    .await
    .unwrap()
}

/// The `yield_span` row of `netuid`: `(epochs, first_epoch_ts, last_epoch_ts)`.
async fn span(store: &Store, netuid: i32) -> (i32, Option<DateTime<Utc>>, Option<DateTime<Utc>>) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as("SELECT epochs, first_epoch_ts, last_epoch_ts FROM yield_span WHERE netuid = $1")
        .bind(netuid)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

/// Netuid 2 runs an epoch at block 8,636,145 and pays 58 hotkeys. Block 9,260,479 is 87 days
/// later, and there netuid 58 runs one and pays 54. The commit of the first block sums the epoch
/// of netuid 2. The commit of the second sums that of netuid 58, and it drops the sums of
/// netuid 2, whose epoch has left the 30 days, although netuid 2 ran no epoch in the batch.
///
/// The job starts 100 blocks before the first epoch here, because an epoch at the job's first
/// block is not inside the span.
#[tokio::test]
async fn each_commit_sums_the_new_epochs_and_drops_the_epochs_that_left_the_30_days() {
    let store = support::test_db().await;
    let first_ts = block_time("epochs_before_432", BEFORE_432).await;
    let second_ts = block_time("epochs_post_261", POST_261).await;
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checkpoint \
             (worker, start_block, start_block_ts, last_block, last_block_ts, \
              target_block, blocks_per_sec) \
         VALUES ('epochs', $1 - 100, $2 - INTERVAL '20 minutes', $1 - 1, \
             $2 - INTERVAL '12 seconds', $1 - 1, 0)",
    )
    .bind(i32::try_from(BEFORE_432).unwrap())
    .bind(first_ts)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_before_432"),
        &store,
        support::blocks(BEFORE_432..=BEFORE_432),
    ))
    .await
    .unwrap();

    assert_eq!(stored_sums(&store, 2).await, (58, Some(1)));
    assert_eq!(span(&store, 2).await, (1, Some(first_ts), Some(first_ts)));
    assert_eq!(stored_sums(&store, 58).await, (0, None));
    assert_eq!(span(&store, 58).await, (0, None, None));

    support::rewind(&store, EpochsJob::NAME, BlockNumber::new(POST_261 - 1)).await;
    support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_post_261"),
        &store,
        support::blocks(POST_261..=POST_261),
    ))
    .await
    .unwrap();

    assert_eq!(stored_sums(&store, 58).await, (54, Some(1)));
    assert_eq!(
        span(&store, 58).await,
        (1, Some(second_ts), Some(second_ts))
    );
    assert_eq!(stored_sums(&store, 2).await, (0, None));
    assert_eq!(span(&store, 2).await, (0, None, None));
}

/// The `subnet` row of `netuid`: `(registered_block, seen_block, seen_ts)`.
async fn subnet(store: &Store, netuid: i32) -> (i32, i32, DateTime<Utc>) {
    let mut tx = store.begin().await.unwrap();
    sqlx::query_as("SELECT registered_block, seen_block, seen_ts FROM subnet WHERE netuid = $1")
        .bind(netuid)
        .fetch_one(&mut *tx)
        .await
        .unwrap()
}

async fn block_time(case: &str, block: u32) -> DateTime<Utc> {
    let chain = support::recorded_chain(case);
    let at = chain.block_ref(BlockNumber::new(block)).await.unwrap();
    chain.epochs(at).await.unwrap().state.ts.0
}

/// Netuid 92 is one subnet at block 8,636,145 and another at block 9,260,479. Netuid 1 is the
/// same subnet at both.
#[tokio::test]
async fn the_job_stores_each_registration_and_moves_it_when_the_netuid_is_registered_again() {
    let store = support::test_db().await;
    let first_ts = block_time("epochs_before_432", BEFORE_432).await;
    let second_ts = block_time("epochs_post_261", POST_261).await;
    let (first, second) = (
        i32::try_from(BEFORE_432).unwrap(),
        i32::try_from(POST_261).unwrap(),
    );

    support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_before_432"),
        &store,
        support::blocks(BEFORE_432..=BEFORE_432),
    ))
    .await
    .unwrap();

    assert_eq!(subnet(&store, 92).await, (8_352_006, first, first_ts));
    assert_eq!(subnet(&store, 1).await, (1_497_824, first, first_ts));

    support::rewind(&store, EpochsJob::NAME, BlockNumber::new(POST_261 - 1)).await;
    support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_post_261"),
        &store,
        support::blocks(POST_261..=POST_261),
    ))
    .await
    .unwrap();

    assert_eq!(subnet(&store, 92).await, (9_247_819, second, second_ts));
    assert_eq!(subnet(&store, 1).await, (1_497_824, first, first_ts));
    let mut tx = store.begin().await.unwrap();
    let subnets: i64 = sqlx::query_scalar("SELECT count(*) FROM subnet")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(subnets, 128);
}

#[tokio::test]
async fn a_block_with_no_epoch_writes_no_rows_and_advances_the_checkpoint() {
    let next = POST_261 + 1;
    let dir = support::EditedFixtures::new(&format!("epochs-epochs_post_261-{next}"));
    dir.edit("epochs_post_261", |state| state["block"] = next.into());
    let at_its_block = expected(&support::recorded_chain("epochs_post_261"), POST_261).await;
    assert!(!at_its_block.is_empty());
    let store = support::test_db().await;

    support::within(run_range(
        EpochsJob,
        dir.chain(&["epochs_post_261"]),
        &store,
        support::blocks(next..=next),
    ))
    .await
    .unwrap();

    assert_eq!(stored(&store).await, []);
    assert_eq!(stored_epochs(&store).await, []);
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(next));
}

/// Netuid 58 ran an epoch at block 9,260,479. Here its `AlphaDividendsPerSubnet` map is empty,
/// as on a subnet whose epoch pays no hotkey.
#[tokio::test]
async fn an_epoch_that_paid_no_hotkey_is_stored_as_an_epoch_with_no_dividend() {
    let dir = support::EditedFixtures::new("epochs-unpaid-epoch");
    dir.edit("epochs_post_261", |state| {
        let dividends = &mut state["prefixes"][1];
        assert!(
            dividends["pages"][0]
                .as_array()
                .is_some_and(|page| !page.is_empty())
        );
        dividends["pages"] = serde_json::json!([[]]);
    });
    let ts = block_time("epochs_post_261", POST_261).await;
    let store = support::test_db().await;

    support::within(run_range(
        EpochsJob,
        dir.chain(&["epochs_post_261"]),
        &store,
        support::blocks(POST_261..=POST_261),
    ))
    .await
    .unwrap();

    assert_eq!(stored(&store).await, []);
    assert_eq!(
        stored_epochs(&store).await,
        [(ts, i32::try_from(POST_261).unwrap(), 58)]
    );
}

#[tokio::test]
async fn a_dividend_with_no_stake_at_epoch_stops_the_job_and_names_the_block() {
    let store = support::test_db().await;

    let err = support::within(run_range(
        EpochsJob,
        support::recorded_chain("epochs_pre_261"),
        &store,
        support::blocks(PRE_261..=PRE_261),
    ))
    .await
    .unwrap_err();

    assert!(
        matches!(
            err,
            RunnerError::Store(StoreError::Missing { block, .. })
                if block == BlockNumber::new(PRE_261)
        ),
        "{err:?}"
    );
    assert!(err.to_string().contains("block 4999997"), "{err}");
    assert_eq!(stored(&store).await, []);
    let cp = store.checkpoint(EpochsJob::NAME).await.unwrap();
    assert_eq!(cp.last_block, BlockNumber::new(PRE_261 - 1));
}

/// The default start on a chain with a block every 12 s, which holds 7,200 blocks a day.
#[tokio::test]
async fn a_fresh_job_starts_at_the_first_block_of_the_last_31_days() {
    let store = support::test_db().await;

    let cp = support::open(&store, &EpochsJob, EpochsJob::DEFAULT_START, MEASURED_HEAD).await;

    assert_eq!(cp.start, Some("window:31d".parse().unwrap()));
    assert_eq!(cp.start_block, BlockNumber::new(9_490_862 - 31 * 7_200));
}
