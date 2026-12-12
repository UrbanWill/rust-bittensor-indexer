//! The head tracker against a real database and recorded blocks.

mod support;

use bt_chain::{BlockSource, FixtureError, FixtureSource, VersionTable};
use bt_domain::BlockNumber;
use bt_ingest::{DEFAULT_SHUTDOWN_TIMEOUT, Supervisor};
use std::path::Path;
use std::sync::{Arc, RwLock};
use std::time::Duration;
use support::within;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

const HEAD: BlockNumber = BlockNumber::new(9_490_003);
const HOUR: Duration = Duration::from_secs(3600);

fn recorded() -> Result<FixtureSource, FixtureError> {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
    FixtureSource::load(&fixtures, &["prices_head_9490003"])
}

#[tokio::test]
async fn the_tracker_publishes_the_block_the_node_finalized_and_stores_its_number_and_time() {
    let store = support::test_db().await;
    let table = VersionTable::seed().unwrap();
    let chain = Arc::new(support::chain(
        recorded().unwrap().with_specs(table.clone()),
    ));
    let finalized = chain.source().finalized_head().await.unwrap();
    let token = CancellationToken::new();
    let mut supervisor = Supervisor::new(token.clone());
    let (heads, mut head) = watch::channel(None);
    supervisor.spawn_head(
        Arc::clone(&chain),
        store.clone(),
        Arc::new(RwLock::new(table)),
        heads,
        HOUR,
    );
    let running = tokio::spawn(supervisor.run(DEFAULT_SHUTDOWN_TIMEOUT));

    let published = within(head.wait_for(Option::is_some))
        .await
        .unwrap()
        .unwrap();
    token.cancel();
    within(running).await.unwrap().unwrap();

    assert_eq!(published.at, finalized);
    assert_eq!(finalized.number, HEAD);
    assert_ne!(finalized.hash.0, [0; 32]);
    let stored = store.chain_head().await.unwrap().unwrap();
    assert_eq!((stored.number, stored.ts), (HEAD, published.ts));
}
