//! Migrations, the version check, and error classification against a real database.

mod support;

use bt_domain::{Disposition, HasDisposition};
use bt_store::{MigrateReport, PoolSettings, Store, StoreError};
use sqlx::migrate::MigrateError;
use sqlx::{Connection, PgConnection};
use std::time::Duration;

#[tokio::test]
async fn migrate_applies_once_then_reports_up_to_date() {
    let url = support::empty().await;

    let first = Store::migrate(&url).await.unwrap();
    let second = Store::migrate(&url).await.unwrap();

    assert_eq!(
        first,
        MigrateReport {
            applied: vec![
                "0001_pipeline_state".to_owned(),
                "0002_subnet_price".to_owned(),
                "0003_validators".to_owned(),
                "0004_epoch_dividend".to_owned(),
                "0005_basket_snapshot".to_owned(),
                "0006_subnet_identity".to_owned(),
                "0007_subnet".to_owned(),
            ]
        }
    );
    assert_eq!(second, MigrateReport { applied: vec![] });
}

#[tokio::test]
async fn migrate_creates_the_pipeline_tables() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name IN ('runtime_version', 'checkpoint', 'chain_head') \
         ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();

    assert_eq!(tables, ["chain_head", "checkpoint", "runtime_version"]);
}

#[tokio::test]
async fn migrate_makes_the_windowed_tables_hypertables() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let hypertables: Vec<String> = sqlx::query_scalar(
        "SELECT hypertable_name::text FROM timescaledb_information.hypertables ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();

    assert_eq!(
        hypertables,
        ["basket_snapshot", "epoch_dividend", "subnet_price"]
    );
}

#[tokio::test]
async fn migrate_gives_the_31_day_tables_7_day_chunks_and_a_33_day_retention() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    for table in ["epoch_dividend", "basket_snapshot"] {
        let chunk: String = sqlx::query_scalar(
            "SELECT time_interval::text FROM timescaledb_information.dimensions \
             WHERE hypertable_name = $1",
        )
        .bind(table)
        .fetch_one(&mut conn)
        .await
        .unwrap();
        let drop_after: Vec<String> = sqlx::query_scalar(
            "SELECT config->>'drop_after' FROM timescaledb_information.jobs \
             WHERE proc_name = 'policy_retention' AND hypertable_name = $1",
        )
        .bind(table)
        .fetch_all(&mut conn)
        .await
        .unwrap();

        assert_eq!(chunk, "7 days", "{table}");
        assert_eq!(drop_after, ["33 days"], "{table}");
    }
}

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

#[tokio::test]
async fn check_version_passes_on_a_migrated_database() {
    let (store, _) = support::migrated().await;

    store.check_version().await.unwrap();
}

#[tokio::test]
async fn check_version_reports_an_empty_database_as_behind_without_writing() {
    let url = support::empty().await;
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();

    let err = store.check_version().await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionNotPresent(1))
    ));
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let has_table: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(!has_table);
}

#[tokio::test]
async fn check_version_reports_a_database_ahead_of_the_binary() {
    let (store, url) = support::migrated().await;
    execute(
        &url,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (999, 'from the future', TRUE, '\\x00', 0)",
    )
    .await
    .unwrap();

    let err = store.check_version().await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionMissing(999))
    ));
}

#[tokio::test]
async fn check_version_reports_an_edited_migration() {
    let (store, url) = support::migrated().await;
    execute(&url, "UPDATE _sqlx_migrations SET checksum = '\\x00'")
        .await
        .unwrap();

    let err = store.check_version().await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionMismatch(1))
    ));
}

#[tokio::test]
async fn check_version_reports_an_unsuccessful_migration() {
    let (store, url) = support::migrated().await;
    execute(&url, "UPDATE _sqlx_migrations SET success = FALSE")
        .await
        .unwrap();

    let err = store.check_version().await.unwrap_err();

    assert!(matches!(err, StoreError::Version(MigrateError::Dirty(1))));
}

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

#[test]
fn the_test_images_are_the_compose_image() {
    let read = |path: &str| {
        std::fs::read_to_string(format!("{}/../../{path}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    };
    let pinned = format!("{}:{}@{}", support::IMAGE, support::TAG, support::DIGEST);

    assert!(
        read("deploy/compose.yaml").contains(&format!("image: {pinned}")),
        "compose.yaml must pin {pinned}"
    );
    assert!(
        read("scripts/test-db.sh").contains(&format!("image={pinned}")),
        "scripts/test-db.sh must pin {pinned}"
    );
}

async fn execute(url: &str, sql: &str) -> Result<(), sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query(sql).execute(&mut conn).await?;

    Ok(())
}
