//! Indexing blocks a second time leaves every table as the first run left it.

mod support;

use bt_chain::{Chain, FixtureError, FixtureSource};
use bt_domain::{BlockNumber, Timestamp};
use bt_ingest::{Job, PricesJob, run_range};
use chrono::{DateTime, Utc};
use std::path::Path;

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];
const FIRST: BlockNumber = BlockNumber::new(9_490_001);
const LAST: BlockNumber = BlockNumber::new(9_490_003);

fn chain() -> Result<Chain<FixtureSource>, FixtureError> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    Ok(support::chain(FixtureSource::load(&fixtures, &CASES)?))
}

#[tokio::test]
async fn same_blocks_twice_give_identical_tables() {
    let store = support::test_db().await;

    run_range(PricesJob::default(), chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();
    let first = support::dump_tables(&store).await;
    support::rewind(&store, PricesJob::NAME, FIRST.prev().unwrap()).await;
    run_range(PricesJob::default(), chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();

    assert_eq!(support::dump_tables(&store).await, first);
    assert_eq!(
        store.checkpoint(PricesJob::NAME).await.unwrap().last_block,
        LAST
    );
    assert!(!first["subnet_price"].is_empty());
}

/// The start time is the time of the first block the job committed, not of the newest one. A
/// later run, which begins at the block after the first, keeps it.
#[tokio::test]
async fn the_first_commit_stores_the_time_of_the_jobs_first_block() {
    let store = support::test_db().await;

    run_range(PricesJob::default(), chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();
    let first_run = store.checkpoint(PricesJob::NAME).await.unwrap();
    support::rewind(&store, PricesJob::NAME, FIRST).await;
    run_range(PricesJob::default(), chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();
    let second_run = store.checkpoint(PricesJob::NAME).await.unwrap();

    let mut tx = store.begin().await.unwrap();
    let (first_block_ts, last_block_ts): (DateTime<Utc>, DateTime<Utc>) =
        sqlx::query_as("SELECT min(ts), max(ts) FROM subnet_price")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(first_run.start_block, FIRST);
    assert_eq!(first_run.start_block_ts, Some(Timestamp(first_block_ts)));
    assert_eq!(first_run.last_block_ts, Timestamp(last_block_ts));
    assert_eq!(
        last_block_ts
            .signed_duration_since(first_block_ts)
            .num_seconds(),
        24
    );
    assert_eq!(second_run.start_block_ts, first_run.start_block_ts);
}
