//! The `runtime_version` rows against a real database.

mod support;

use bt_domain::{BlockNumber, NewRuntime, SpecVersion};
use bt_store::StoreError;

fn runtime(spec: u32, first_block: u32, metadata: &[u8]) -> NewRuntime {
    NewRuntime {
        spec: SpecVersion::new(spec),
        first_block: BlockNumber::new(first_block),
        metadata: metadata.to_vec(),
    }
}

#[tokio::test]
async fn stored_runtimes_read_back_in_spec_order() {
    let (store, _) = support::migrated().await;
    let r488 = runtime(488, 9_442_681, b"meta 488");
    let r490 = runtime(490, 9_478_217, b"meta 490");

    store.insert_runtime(&r490).await.unwrap();
    store.insert_runtime(&r488).await.unwrap();

    assert_eq!(store.runtimes().await.unwrap(), [r488, r490]);
}

#[tokio::test]
async fn a_stored_spec_keeps_its_row() {
    let (store, _) = support::migrated().await;
    let first = runtime(490, 9_478_217, b"first");

    store.insert_runtime(&first).await.unwrap();
    store
        .insert_runtime(&runtime(490, 9_478_217, b"second"))
        .await
        .unwrap();

    assert_eq!(store.runtimes().await.unwrap(), [first]);
}

#[tokio::test]
async fn a_second_spec_at_a_stored_first_block_is_an_error() {
    let (store, _) = support::migrated().await;
    let first = runtime(490, 9_478_217, b"meta 490");
    store.insert_runtime(&first).await.unwrap();

    let err = store
        .insert_runtime(&runtime(491, 9_478_217, b"meta 491"))
        .await
        .unwrap_err();

    let StoreError::Db(sqlx::Error::Database(db)) = &err else {
        panic!("expected a database error, got {err:?}");
    };
    assert_eq!(db.code().as_deref(), Some("23505"));
    assert_eq!(store.runtimes().await.unwrap(), [first]);
}

#[tokio::test]
async fn an_empty_table_has_no_runtimes() {
    let (store, _) = support::migrated().await;

    assert_eq!(store.runtimes().await.unwrap(), []);
}
