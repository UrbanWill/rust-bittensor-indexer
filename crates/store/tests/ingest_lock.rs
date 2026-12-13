//! The ingest lock against a real database.

use bt_test_support::db as support;

use bt_domain::{Disposition, HasDisposition};
use bt_store::{IngestLock, StoreError};
use std::time::Duration;
use tokio::time;

/// The longest the server takes to notice a closed connection and free its lock, which takes
/// milliseconds.
const LIMIT: Duration = Duration::from_secs(10);

/// Takes the lock as soon as the session that holds it has ended.
async fn acquire_once_free(url: &str) -> Result<IngestLock, StoreError> {
    loop {
        match IngestLock::acquire(url, "bt-indexer ingest lock").await {
            Err(StoreError::IngestRunning) => time::sleep(Duration::from_millis(10)).await,
            ended => return ended,
        }
    }
}

#[tokio::test]
async fn a_second_lock_fails_while_the_first_is_held_and_succeeds_after_its_connection_closes() {
    let (_store, url) = support::migrated().await;
    let first = IngestLock::acquire(&url, "bt-indexer ingest lock")
        .await
        .unwrap();

    let second = IngestLock::acquire(&url, "bt-indexer ingest lock")
        .await
        .map(drop);
    drop(first);
    let third = time::timeout(LIMIT, acquire_once_free(&url)).await;

    let Err(err) = second else {
        panic!("two sessions hold the ingest lock");
    };
    assert!(matches!(err, StoreError::IngestRunning), "{err:?}");
    assert_eq!(
        err.to_string(),
        "another `bt-indexer ingest` is running against this database. One database takes one \
         ingest process"
    );
    assert_eq!(err.disposition(), Disposition::StopProcess);
    let third = third.expect("the lock outlived its connection").map(drop);
    assert!(third.is_ok(), "{third:?}");
}

/// The pool of the process that holds the lock keeps working, and takes no lock of its own.
#[tokio::test]
async fn the_lock_of_one_database_leaves_its_pool_and_every_other_database_free() {
    let (store, url) = support::migrated().await;
    let (_, other_url) = support::migrated().await;
    let _held = IngestLock::acquire(&url, "bt-indexer ingest lock")
        .await
        .unwrap();

    store.ping().await.unwrap();
    let other = IngestLock::acquire(&other_url, "bt-indexer ingest lock")
        .await
        .map(drop);

    assert!(other.is_ok(), "{other:?}");
}
