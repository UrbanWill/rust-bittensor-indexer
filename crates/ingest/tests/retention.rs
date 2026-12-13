#![allow(clippy::unwrap_used)]
//! Retention by the chain time of a job's commits, not by the wall clock.

use bt_test_support::ingest as support;

use bt_chain::{Chain, FixtureSource};
use bt_domain::BlockNumber;
use bt_ingest::{Job, PricesJob, run_range};
use std::path::Path;

const CASES: [&str; 3] = [
    "prices_head_9490001",
    "prices_head_9490002",
    "prices_head_9490003",
];
const FIRST: BlockNumber = BlockNumber::new(9_490_001);
const LAST: BlockNumber = BlockNumber::new(9_490_003);

fn chain() -> Chain<FixtureSource> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    support::chain(FixtureSource::load(&fixtures, &CASES).unwrap())
}

/// The recorded blocks are of 2026-11-12. Past their chain time plus the 4 days that
/// `subnet_price` keeps, a policy run on the wall clock would drop them and every row before
/// them. The job keeps what its own chain time keeps, as after a stop of a month, and drops a
/// chunk that its chain time leaves behind.
#[tokio::test]
async fn a_commit_drops_the_chunks_behind_its_chain_time_and_keeps_its_window() {
    let store = support::test_db().await;
    run_range(PricesJob, chain(), &store, FIRST..=FIRST)
        .await
        .unwrap();
    let first_ts = store
        .checkpoint(PricesJob::NAME)
        .await
        .unwrap()
        .last_block_ts
        .unwrap();
    let mut tx = store.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO subnet_price VALUES \
             ($1 - INTERVAL '10 days', 1, 999, 1, 1, 1, 1, 1), \
             ($1 - INTERVAL '3 days', 2, 999, 1, 1, 1, 1, 1)",
    )
    .bind(first_ts.0)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let wall_clock_age: f64 =
        sqlx::query_scalar("SELECT EXTRACT(EPOCH FROM now() - $1)::float8 / 86400")
            .bind(first_ts.0)
            .fetch_one(&mut *store.begin().await.unwrap())
            .await
            .unwrap();

    run_range(PricesJob, chain(), &store, FIRST..=LAST)
        .await
        .unwrap();

    let blocks: Vec<i32> =
        sqlx::query_scalar("SELECT DISTINCT block_number FROM subnet_price ORDER BY 1")
            .fetch_all(&mut *store.begin().await.unwrap())
            .await
            .unwrap();
    assert!(wall_clock_age > 4.0, "{wall_clock_age} days");
    assert_eq!(blocks, [2, 9_490_001, 9_490_002, 9_490_003]);
}
