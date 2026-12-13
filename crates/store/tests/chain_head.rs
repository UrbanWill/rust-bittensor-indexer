//! The `chain_head` row against a real database.

use bt_test_support::db as support;

use bt_domain::{BlockNumber, Head, Timestamp};
use bt_store::StoreError;
use chrono::{TimeZone, Utc};
use sqlx::{Connection, PgConnection};

fn head(number: u32, secs: i64) -> Head {
    Head {
        number: BlockNumber::new(number),
        ts: Timestamp(Utc.timestamp_opt(secs, 0).unwrap()),
    }
}

#[tokio::test]
async fn an_empty_database_has_no_head() {
    let (store, _) = support::migrated().await;

    assert_eq!(store.chain_head().await.unwrap(), None);
}

#[tokio::test]
async fn a_written_head_reads_back_the_same() {
    let (store, _) = support::migrated().await;
    let written = head(4_920_350, 1_739_482_836);

    store.upsert_chain_head(&written).await.unwrap();

    assert_eq!(store.chain_head().await.unwrap(), Some(written));
}

#[tokio::test]
async fn a_later_head_replaces_the_row() {
    let (store, url) = support::migrated().await;
    let later = head(4_920_353, 1_739_482_872);
    store
        .upsert_chain_head(&head(4_920_350, 1_739_482_836))
        .await
        .unwrap();

    store.upsert_chain_head(&later).await.unwrap();

    assert_eq!(store.chain_head().await.unwrap(), Some(later));
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM chain_head")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn an_older_head_keeps_the_stored_one() {
    let (store, _) = support::migrated().await;
    let stored = head(4_920_353, 1_739_482_872);
    assert!(store.upsert_chain_head(&stored).await.unwrap());

    let written = store
        .upsert_chain_head(&head(4_920_350, 1_739_482_836))
        .await
        .unwrap();

    assert!(!written);
    assert_eq!(store.chain_head().await.unwrap(), Some(stored));
}

#[tokio::test]
async fn the_same_head_written_again_is_written() {
    let (store, _) = support::migrated().await;
    let stored = head(4_920_353, 1_739_482_872);
    store.upsert_chain_head(&stored).await.unwrap();

    assert!(store.upsert_chain_head(&stored).await.unwrap());
    assert_eq!(store.chain_head().await.unwrap(), Some(stored));
}

#[tokio::test]
async fn a_block_beyond_the_column_is_an_overflow() {
    let (store, _) = support::migrated().await;

    let err = store
        .upsert_chain_head(&head(u32::MAX, 1_739_482_836))
        .await
        .unwrap_err();

    assert!(matches!(err, StoreError::Overflow { value, .. } if value == i128::from(u32::MAX)));
    assert_eq!(store.chain_head().await.unwrap(), None);
}
