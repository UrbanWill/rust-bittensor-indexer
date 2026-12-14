#![allow(clippy::unwrap_used)]
//! The settings each pool gives its connections against a real database.

use bt_test_support::db as support;

use bt_store::{IngestLock, PoolSettings, Store};
use sqlx::{Connection, PgConnection};
use std::time::Duration;

#[tokio::test]
async fn connect_sets_the_statement_timeout_on_every_connection() {
    let url = support::empty().await;
    let settings = PoolSettings {
        statement_timeout: Duration::from_millis(1500),
        ..PoolSettings::ingest()
    };
    let store = Store::connect(&url, settings).await.unwrap();
    let mut tx = store.begin().await.unwrap();

    let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
        .fetch_one(&mut *tx)
        .await
        .unwrap();

    assert_eq!(timeout, "1500ms");
}

#[tokio::test]
async fn the_api_pool_cuts_a_statement_at_5_s_and_the_ingest_pool_at_60_s() {
    let url = support::empty().await;
    let api = Store::connect(&url, PoolSettings::api(2)).await.unwrap();
    let ingest = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let mut first = api.begin().await.unwrap();
    let mut second = api.begin().await.unwrap();
    let mut writer = ingest.begin().await.unwrap();

    let mut timeouts = Vec::new();
    for tx in [&mut first, &mut second, &mut writer] {
        let timeout: String = sqlx::query_scalar("SHOW statement_timeout")
            .fetch_one(&mut **tx)
            .await
            .unwrap();
        timeouts.push(timeout);
    }

    assert_eq!(timeouts, ["5s", "5s", "1min"]);
}

#[tokio::test]
async fn the_api_pool_runs_no_parallel_workers_and_the_ingest_pool_as_many_as_the_server_allows() {
    let url = support::empty().await;
    let api = Store::connect(&url, PoolSettings::api(1)).await.unwrap();
    let ingest = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let mut reader = api.begin().await.unwrap();
    let mut writer = ingest.begin().await.unwrap();
    let mut outside_any_pool = PgConnection::connect(&url).await.unwrap();

    let show = "SHOW max_parallel_workers_per_gather";
    let of_the_api: String = sqlx::query_scalar(show)
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let of_ingest: String = sqlx::query_scalar(show)
        .fetch_one(&mut *writer)
        .await
        .unwrap();
    let of_the_server: String = sqlx::query_scalar(show)
        .fetch_one(&mut outside_any_pool)
        .await
        .unwrap();

    assert_eq!(of_the_api, "0");
    assert_ne!(of_the_server, "0");
    assert_eq!(of_ingest, of_the_server);
}

async fn sessions(url: &str) -> Vec<String> {
    let mut conn = PgConnection::connect(url).await.unwrap();
    sqlx::query_scalar(
        "SELECT application_name FROM pg_stat_activity \
         WHERE datname = current_database() AND pid <> pg_backend_pid() ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap()
}

#[tokio::test]
async fn each_pool_and_the_ingest_lock_name_their_process_in_pg_stat_activity() {
    let url = support::empty().await;
    let named = format!("{url}?application_name=from_the_url");
    let _ingest = Store::connect(&named, PoolSettings::ingest())
        .await
        .unwrap();
    let _api = Store::connect(&url, PoolSettings::api(1)).await.unwrap();
    let _lock = IngestLock::acquire(&url, "bt-indexer ingest lock")
        .await
        .unwrap();

    assert_eq!(
        sessions(&url).await,
        [
            "bt-indexer ingest",
            "bt-indexer ingest lock",
            "bt-indexer serve"
        ]
    );
}
