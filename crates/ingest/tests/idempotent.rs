//! Indexing blocks a second time leaves every table as the first run left it.

mod support;

use bt_chain::{Chain, FixtureError, FixtureSource};
use bt_domain::BlockNumber;
use bt_ingest::{Job, PricesJob, run_range};
use std::path::Path;

/// Three consecutive blocks under spec 490, one recorded case each.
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

    run_range(PricesJob, chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();
    let first = support::dump_tables(&store).await;
    support::rewind(&store, PricesJob::NAME, FIRST.prev().unwrap()).await;
    run_range(PricesJob, chain().unwrap(), &store, FIRST..=LAST)
        .await
        .unwrap();

    assert_eq!(support::dump_tables(&store).await, first);
    assert_eq!(
        store.checkpoint(PricesJob::NAME).await.unwrap().last_block,
        LAST
    );
    assert!(!first["subnet_price"].is_empty());
}
