//! The `runtime_version` rows against a real database.

use bt_test_support::db as support;

use bt_domain::{BlockNumber, SpecVersion, StoredRuntime};
use bt_store::StoreError;

fn row(spec: u32, first_block: u32) -> (BlockNumber, SpecVersion) {
    (BlockNumber::new(first_block), SpecVersion::new(spec))
}

fn runtime(spec: u32, first_block: u32, metadata: &[u8]) -> StoredRuntime {
    StoredRuntime {
        spec: SpecVersion::new(spec),
        first_block: BlockNumber::new(first_block),
        metadata: metadata.to_vec(),
    }
}

#[tokio::test]
async fn stored_specs_read_back_in_block_order_with_no_metadata() {
    let (store, _) = support::migrated().await;

    store
        .insert_specs(&[row(490, 9_478_217), row(488, 9_442_681)])
        .await
        .unwrap();

    assert_eq!(
        store.specs().await.unwrap(),
        [row(488, 9_442_681), row(490, 9_478_217)]
    );
    assert_eq!(store.runtimes().await.unwrap(), []);
}

#[tokio::test]
async fn metadata_is_stored_once_for_a_spec_that_has_a_row() {
    let (store, _) = support::migrated().await;
    store
        .insert_specs(&[row(488, 9_442_681), row(490, 9_478_217)])
        .await
        .unwrap();
    let spec = SpecVersion::new(490);

    store.save_metadata(spec, b"first").await.unwrap();
    store.save_metadata(spec, b"second").await.unwrap();
    store
        .save_metadata(SpecVersion::new(491), b"no row")
        .await
        .unwrap();

    assert_eq!(
        store.runtimes().await.unwrap(),
        [runtime(490, 9_478_217, b"first")]
    );
    assert_eq!(store.specs().await.unwrap().len(), 2);
}

#[tokio::test]
async fn a_stored_spec_keeps_its_row_and_its_metadata() {
    let (store, _) = support::migrated().await;
    store.insert_specs(&[row(490, 9_478_217)]).await.unwrap();
    store
        .save_metadata(SpecVersion::new(490), b"meta 490")
        .await
        .unwrap();

    store
        .insert_specs(&[row(490, 9_478_300), row(491, 9_520_960)])
        .await
        .unwrap();

    assert_eq!(
        store.specs().await.unwrap(),
        [row(490, 9_478_217), row(491, 9_520_960)]
    );
    assert_eq!(
        store.runtimes().await.unwrap(),
        [runtime(490, 9_478_217, b"meta 490")]
    );
}

#[tokio::test]
async fn a_second_spec_at_a_stored_first_block_is_an_error() {
    let (store, _) = support::migrated().await;
    store.insert_specs(&[row(490, 9_478_217)]).await.unwrap();

    let err = store
        .insert_specs(&[row(491, 9_478_217)])
        .await
        .unwrap_err();

    let StoreError::Db(sqlx::Error::Database(db)) = &err else {
        panic!("expected a database error, got {err:?}");
    };
    assert_eq!(db.code().as_deref(), Some("23505"));
    assert_eq!(store.specs().await.unwrap(), [row(490, 9_478_217)]);
}

#[tokio::test]
async fn an_empty_table_has_no_specs_and_no_runtimes() {
    let (store, _) = support::migrated().await;

    assert_eq!(store.specs().await.unwrap(), []);
    assert_eq!(store.runtimes().await.unwrap(), []);
}
