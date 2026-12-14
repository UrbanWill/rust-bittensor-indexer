#![allow(clippy::unwrap_used)]
//! The migration runner and the version check against a real database.

mod support;

use bt_domain::{Disposition, HasDisposition};
use bt_store::{MigrateReport, PoolSettings, SchemaUse, Store, StoreError};
use sqlx::migrate::MigrateError;
use sqlx::{Connection, PgConnection};
use std::time::Duration;
use support::{MIGRATIONS, applied_from, migrate_through, run_migrations};

#[tokio::test]
async fn migrate_applies_once_then_reports_up_to_date() {
    let url = support::empty().await;

    let first = Store::migrate(&url).await.unwrap();
    let second = Store::migrate(&url).await.unwrap();

    assert_eq!(
        first,
        MigrateReport {
            applied: MIGRATIONS.map(str::to_owned).to_vec()
        }
    );
    assert_eq!(second, MigrateReport { applied: vec![] });
}

async fn migrate_with_later(url: &str, later: (&str, &str)) {
    run_migrations(url, i64::MAX, Some(later)).await;
}

async fn waiting_for_a_lock(url: &str) -> String {
    let mut conn = PgConnection::connect(url).await.unwrap();
    let waiting = async {
        loop {
            let waiting: Option<String> = sqlx::query_scalar(
                "SELECT application_name FROM pg_stat_activity \
                 WHERE datname = current_database() AND wait_event_type = 'Lock'",
            )
            .fetch_optional(&mut conn)
            .await
            .unwrap();
            if let Some(name) = waiting {
                return name;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(5), waiting)
        .await
        .unwrap()
}

#[tokio::test]
async fn migrate_names_its_session_in_pg_stat_activity() {
    let url = support::empty().await;
    migrate_through(&url, 19).await;
    let mut reader = PgConnection::connect(&url).await.unwrap();
    sqlx::raw_sql("BEGIN; LOCK TABLE epoch_dividend IN ACCESS SHARE MODE")
        .execute(&mut reader)
        .await
        .unwrap();

    let releasing = async {
        let waiting = waiting_for_a_lock(&url).await;
        sqlx::raw_sql("COMMIT").execute(&mut reader).await.unwrap();
        waiting
    };
    let (migrated, waiting) = tokio::join!(Store::migrate(&url), releasing);

    assert_eq!(waiting, "bt-indexer migrate");
    migrated.unwrap();
}

#[tokio::test]
async fn check_version_passes_on_a_migrated_database() {
    let (store, _) = support::migrated().await;

    store.check_version(SchemaUse::Write).await.unwrap();
}

#[tokio::test]
async fn check_version_reports_an_empty_database_as_behind_without_writing() {
    let url = support::empty().await;
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();

    let err = store.check_version(SchemaUse::Write).await.unwrap_err();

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
    support::execute_at(
        &url,
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) \
         VALUES (999, 'from the future', TRUE, '\\x00', 0)",
    )
    .await
    .unwrap();

    let err = store.check_version(SchemaUse::Write).await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionMissing(999))
    ));
}

#[tokio::test]
async fn a_reader_runs_on_a_later_additive_migration_and_a_writer_does_not() {
    let url = support::empty().await;
    migrate_with_later(
        &url,
        (
            "9001_additive_subnet_note.sql",
            "ALTER TABLE subnet ADD COLUMN note TEXT",
        ),
    )
    .await;
    let store = Store::connect(&url, PoolSettings::api(1)).await.unwrap();

    let read = store.check_version(SchemaUse::Read).await;
    let write = store.check_version(SchemaUse::Write).await.unwrap_err();

    assert!(read.is_ok(), "{read:?}");
    assert!(matches!(
        write,
        StoreError::Version(MigrateError::VersionMissing(9001))
    ));
}

#[tokio::test]
async fn neither_a_reader_nor_a_writer_runs_on_a_later_migration_not_named_additive() {
    let url = support::empty().await;
    migrate_with_later(
        &url,
        (
            "9001_subnet_note.sql",
            "ALTER TABLE subnet ADD COLUMN note TEXT",
        ),
    )
    .await;
    let store = Store::connect(&url, PoolSettings::api(1)).await.unwrap();

    for schema in [SchemaUse::Read, SchemaUse::Write] {
        let err = store.check_version(schema).await.unwrap_err();

        assert!(
            matches!(err, StoreError::Version(MigrateError::VersionMissing(9001))),
            "{schema:?}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_reader_does_not_run_on_a_database_behind_the_binary() {
    let url = support::empty().await;
    migrate_through(&url, 19).await;
    let store = Store::connect(&url, PoolSettings::api(1)).await.unwrap();

    let err = store.check_version(SchemaUse::Read).await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionNotPresent(20))
    ));
}

#[tokio::test]
async fn migrate_stops_behind_a_long_reader_and_names_it() {
    let url = support::empty().await;
    migrate_through(&url, 19).await;
    let mut reader = PgConnection::connect(&format!("{url}?application_name=long%20reader"))
        .await
        .unwrap();
    for sql in ["BEGIN", "SELECT count(*) FROM epoch_dividend"] {
        sqlx::raw_sql(sql).execute(&mut reader).await.unwrap();
    }

    let started = std::time::Instant::now();
    let blocked = Store::migrate(&url).await.unwrap_err();
    let waited = started.elapsed();
    let mut other = PgConnection::connect(&url).await.unwrap();
    let read_meanwhile: i64 = sqlx::query_scalar("SELECT count(*) FROM epoch_dividend")
        .fetch_one(&mut other)
        .await
        .unwrap();
    sqlx::raw_sql("COMMIT").execute(&mut reader).await.unwrap();
    let report = Store::migrate(&url).await.unwrap();

    let message = blocked.to_string();
    assert!(
        message.starts_with(
            "a migration waited 5s for a lock and stopped, so that no query of its table queues \
             behind it. Held by pid "
        ),
        "{message}"
    );
    assert!(
        message.contains("`long reader` (role postgres, idle in transaction since ")
            && message.contains(
                ": SELECT count(*) FROM epoch_dividend). Run `bt-indexer migrate` \
             again once that session has ended"
            ),
        "{message}"
    );
    assert_eq!(blocked.disposition(), Disposition::StopProcess);
    assert!(waited < Duration::from_secs(15), "{waited:?}");
    assert_eq!(read_meanwhile, 0);
    assert_eq!(report.applied.first().unwrap(), applied_from(20)[0]);
}

#[tokio::test]
async fn check_version_reports_an_edited_migration() {
    let (store, url) = support::migrated().await;
    support::execute_at(&url, "UPDATE _sqlx_migrations SET checksum = '\\x00'")
        .await
        .unwrap();

    let err = store.check_version(SchemaUse::Write).await.unwrap_err();

    assert!(matches!(
        err,
        StoreError::Version(MigrateError::VersionMismatch(1))
    ));
}

#[tokio::test]
async fn check_version_reports_an_unsuccessful_migration() {
    let (store, url) = support::migrated().await;
    support::execute_at(&url, "UPDATE _sqlx_migrations SET success = FALSE")
        .await
        .unwrap();

    let err = store.check_version(SchemaUse::Write).await.unwrap_err();

    assert!(matches!(err, StoreError::Version(MigrateError::Dirty(1))));
}
