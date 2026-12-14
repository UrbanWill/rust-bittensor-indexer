#![allow(clippy::unwrap_used)]
//! How `StoreError` classifies the errors of sqlx and PostgreSQL.

use bt_test_support::db as support;

use bt_domain::{Disposition, HasDisposition};
use bt_store::StoreError;
use sqlx::{Connection, PgConnection};

#[test]
fn row_not_found_is_not_found() {
    let err = StoreError::from(sqlx::Error::RowNotFound);

    assert!(matches!(err, StoreError::NotFound));
}

#[test]
fn a_pool_timeout_retries() {
    let err = StoreError::from(sqlx::Error::PoolTimedOut);

    assert_eq!(err.disposition(), Disposition::Retry);
}

#[tokio::test]
async fn a_statement_timeout_from_postgres_retries() {
    let url = support::empty().await;
    let mut conn = PgConnection::connect(&url).await.unwrap();
    sqlx::query("SET statement_timeout = '50ms'")
        .execute(&mut conn)
        .await
        .unwrap();

    let err = sqlx::query("SELECT pg_sleep(5)")
        .execute(&mut conn)
        .await
        .unwrap_err();

    assert_eq!(StoreError::from(err).disposition(), Disposition::Retry);
}

#[tokio::test]
async fn a_constraint_violation_stops_the_process() {
    let (_, url) = support::migrated().await;
    let mut conn = PgConnection::connect(&url).await.unwrap();

    let err = sqlx::query(
        "INSERT INTO chain_head (id, finalized_block, finalized_ts) VALUES (2, 1, now())",
    )
    .execute(&mut conn)
    .await
    .unwrap_err();

    assert_eq!(
        StoreError::from(err).disposition(),
        Disposition::StopProcess
    );
}
