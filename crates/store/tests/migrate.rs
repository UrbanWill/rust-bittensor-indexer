#![allow(clippy::unwrap_used)]
//! Migrations, the version check, and error classification against a real database.

use bt_test_support::db as support;

use bt_domain::{BlockNumber, Disposition, HasDisposition, NetUid, RaoSum, Take};
use bt_store::{
    IngestLock, MigrateReport, Page, PoolSettings, SchemaUse, Store, StoreError,
    refresh_stake_yields,
};
use sqlx::migrate::{MigrateError, Migrator};
use sqlx::{Connection, PgConnection};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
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
                "0008_checkpoint_start_ts".to_owned(),
                "0009_runtime_version_metadata_optional".to_owned(),
                "0010_job_start".to_owned(),
                "0011_subnet_epoch".to_owned(),
                "0012_stake_yield".to_owned(),
                "0013_validator_rank".to_owned(),
                "0014_basket_snapshot_covering_key".to_owned(),
                "0015_checkpoint_mode".to_owned(),
                "0016_checkpoint_nothing_committed".to_owned(),
                "0017_validator_changed_rows".to_owned(),
                "0018_validator_figure_names".to_owned(),
                "0019_validator_invariants".to_owned(),
                "0020_epoch_dividend_compression".to_owned(),
                "0021_additive_read_grants".to_owned(),
                "0022_retention_by_chain_time".to_owned(),
            ]
        }
    );
    assert_eq!(second, MigrateReport { applied: vec![] });
}

/// Applies the migrations up to version `last`, as a binary from before the later ones did.
async fn migrate_through(url: &str, last: i64) {
    run_migrations(url, last, None).await;
}

/// Applies every migration of this binary and then `later`, a file name and its SQL, as a
/// newer binary's `migrate` does.
async fn migrate_with_later(url: &str, later: (&str, &str)) {
    run_migrations(url, i64::MAX, Some(later)).await;
}

async fn run_migrations(url: &str, last: i64, later: Option<(&str, &str)>) {
    // Two tests can stop at the same version, and each needs a folder of its own.
    static CALLS: AtomicU32 = AtomicU32::new(0);
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let dir = std::env::temp_dir().join(format!(
        "bt-store-migrations-to-{last}-{}-{}",
        std::process::id(),
        CALLS.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for entry in fs::read_dir(source).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        let version: i64 = name.split('_').next().unwrap().parse().unwrap();
        if version <= last {
            fs::copy(&path, dir.join(name)).unwrap();
        }
    }
    if let Some((name, sql)) = later {
        fs::write(dir.join(name), sql).unwrap();
    }
    let migrator = Migrator::new(dir.as_path()).await.unwrap();
    let mut conn = PgConnection::connect(url).await.unwrap();
    migrator.run(&mut conn).await.unwrap();
    fs::remove_dir_all(&dir).unwrap();
}

/// A database the indexer ran on before `start_block_ts` existed holds checkpoint rows with no
/// start time. Each job that stores rows over time takes the time of its earliest row at or
/// after its start block.
#[tokio::test]
async fn migration_0008_gives_a_job_that_committed_before_it_the_time_of_its_earliest_row() {
    let url = support::empty().await;
    migrate_through(&url, 7).await;
    for sql in [
        "INSERT INTO checkpoint \
             (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
         VALUES ('prices', 'live', 100, 200, to_timestamp(2400), 200, 1), \
                ('epochs', 'live', 100, 200, to_timestamp(2400), 200, 1), \
                ('baskets', 'backfill', 500, 499, to_timestamp(0), 499, 0), \
                ('validators', 'live', 100, 200, to_timestamp(2400), 200, 1)",
        "INSERT INTO subnet_price \
             (ts, block_number, netuid, price, tao_reserve, alpha_reserve, alpha_out, lifetime_volume) \
         VALUES (to_timestamp(1200), 100, 1, 1, 1, 1, 1, 1), \
                (to_timestamp(1212), 101, 1, 1, 1, 1, 1, 1)",
        // The row of block 50 is from before the job's start block and does not count.
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(600), 50, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1236), 103, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1800), 150, 1, decode(repeat('01', 32), 'hex'), 1, 1)",
        "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
         VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 0, 1, 1)",
    ] {
        execute(&url, sql).await.unwrap();
    }

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0008_checkpoint_start_ts",
            "0009_runtime_version_metadata_optional",
            "0010_job_start",
            "0011_subnet_epoch",
            "0012_stake_yield",
            "0013_validator_rank",
            "0014_basket_snapshot_covering_key",
            "0015_checkpoint_mode",
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let starts: Vec<(String, Option<i64>)> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| (cp.worker, cp.start_block_ts.map(|ts| ts.0.timestamp())))
        .collect();
    let start = |worker: &str, secs: Option<i64>| (worker.to_owned(), secs);
    assert_eq!(
        starts,
        [
            // It has committed no block, so its first commit sets the time.
            start("baskets", None),
            start("epochs", Some(1236)),
            start("prices", Some(1200)),
            // It stores no rows over time, and nothing reads its start time.
            start("validators", None),
        ]
    );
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
        [
            "basket_snapshot",
            "epoch_dividend",
            "subnet_epoch",
            "subnet_price"
        ]
    );
}

#[tokio::test]
async fn migrate_gives_the_31_day_tables_7_day_chunks_and_a_33_day_retention() {
    let url = support::empty().await;
    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    for table in ["epoch_dividend", "subnet_epoch", "basket_snapshot"] {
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

/// The `application_name` of every other session on the database of `url`, in order.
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

/// Waits until a session of the database of `url` waits for a lock, and returns its
/// `application_name`.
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
    execute(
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

/// A newer binary has applied a migration that only adds a column. A reader of this binary
/// runs on it, and a writer does not.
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

/// A later migration that is not named additive can change what this binary reads.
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

/// A reader of an older binary still refuses a database that lacks one of its own migrations.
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

/// A long reader holds a lock that migration 0020 needs. `migrate` gives up after its lock
/// timeout instead of waiting, names the reader, and applies the migration once it has ended.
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
    assert_eq!(
        report.applied.first().unwrap(),
        "0020_epoch_dividend_compression"
    );
}

#[tokio::test]
async fn check_version_reports_an_edited_migration() {
    let (store, url) = support::migrated().await;
    execute(&url, "UPDATE _sqlx_migrations SET checksum = '\\x00'")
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
    execute(&url, "UPDATE _sqlx_migrations SET success = FALSE")
        .await
        .unwrap();

    let err = store.check_version(SchemaUse::Write).await.unwrap_err();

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

/// A database the indexer ran on before migration `0009` holds a row, with its metadata, for
/// each spec that a job read.
#[tokio::test]
async fn migration_0009_keeps_the_stored_metadata_and_lets_a_row_hold_none() {
    let url = support::empty().await;
    migrate_through(&url, 8).await;
    let with_metadata = "INSERT INTO runtime_version (spec_version, first_block, metadata) \
                         VALUES (490, 9478217, 'meta'::bytea)";
    let without_metadata =
        "INSERT INTO runtime_version (spec_version, first_block) VALUES (491, 9520960)";
    execute(&url, with_metadata).await.unwrap();
    let refused_before = execute(&url, without_metadata).await;

    let report = Store::migrate(&url).await.unwrap();
    execute(&url, without_metadata).await.unwrap();

    assert!(refused_before.is_err(), "{refused_before:?}");
    assert_eq!(
        report.applied,
        [
            "0009_runtime_version_metadata_optional",
            "0010_job_start",
            "0011_subnet_epoch",
            "0012_stake_yield",
            "0013_validator_rank",
            "0014_basket_snapshot_covering_key",
            "0015_checkpoint_mode",
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let specs: Vec<(u32, u32)> = store
        .specs()
        .await
        .unwrap()
        .into_iter()
        .map(|(first_block, spec)| (spec.get(), first_block.get()))
        .collect();
    assert_eq!(specs, [(490, 9_478_217), (491, 9_520_960)]);
    let with_metadata: Vec<(u32, Vec<u8>)> = store
        .runtimes()
        .await
        .unwrap()
        .into_iter()
        .map(|rt| (rt.spec.get(), rt.metadata))
        .collect();
    assert_eq!(with_metadata, [(490, b"meta".to_vec())]);
}

/// A database the indexer ran on before migration `0010` holds checkpoint rows with no start
/// setting, and no record of which jobs run.
#[tokio::test]
async fn migration_0010_leaves_a_stored_row_without_a_start_setting_and_no_job_disabled() {
    let url = support::empty().await;
    migrate_through(&url, 9).await;
    let row = "INSERT INTO checkpoint \
                   (worker, mode, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
               VALUES ('prices', 'live', 100, 200, to_timestamp(2400), 200, 1)";
    execute(&url, row).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0010_job_start",
            "0011_subnet_epoch",
            "0012_stake_yield",
            "0013_validator_rank",
            "0014_basket_snapshot_covering_key",
            "0015_checkpoint_mode",
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let cp = store.checkpoint("prices").await.unwrap();
    assert_eq!(cp.start, None);
    assert_eq!(cp.last_block, BlockNumber::new(200));
    assert_eq!(store.disabled_jobs().await.unwrap(), Vec::<String>::new());
}

async fn execute(url: &str, sql: &str) -> Result<(), sqlx::Error> {
    let mut conn = PgConnection::connect(url).await?;
    sqlx::query(sql).execute(&mut conn).await?;

    Ok(())
}

/// A database from before `subnet_epoch` holds its epochs only as dividend rows. Each epoch
/// that paid a hotkey gets one row, however many hotkeys it paid.
#[tokio::test]
async fn migration_0011_gives_every_epoch_that_paid_a_hotkey_one_row() {
    let url = support::empty().await;
    migrate_through(&url, 10).await;
    execute(
        &url,
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         VALUES (to_timestamp(1200), 100, 1, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(1200), 100, 1, decode(repeat('02', 32), 'hex'), 1, 1), \
                (to_timestamp(1200), 100, 2, decode(repeat('01', 32), 'hex'), 1, 1), \
                (to_timestamp(5532), 461, 1, decode(repeat('02', 32), 'hex'), 1, 1)",
    )
    .await
    .unwrap();

    Store::migrate(&url).await.unwrap();

    let mut conn = PgConnection::connect(&url).await.unwrap();
    let epochs: Vec<(i32, i32, i64)> = sqlx::query_as(
        "SELECT netuid, block_number, extract(epoch FROM ts)::bigint FROM subnet_epoch \
         ORDER BY netuid, block_number",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(epochs, [(1, 100, 1200), (1, 461, 5532), (2, 100, 1200)]);
}

/// A database that the indexer filled before `subnet_epoch` and `stake_yield` existed holds its
/// epochs only as dividend rows. The migrations give each epoch a row and leave the sums empty,
/// so a stake has no yield until the `epochs` job commits. That first commit sums every subnet.
#[tokio::test]
async fn the_first_commit_after_migration_0012_sums_the_epochs_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 10).await;
    for sql in [
        "INSERT INTO checkpoint \
             (worker, mode, start_block, start_block_ts, last_block, last_block_ts, \
              target_block, blocks_per_sec) \
         VALUES ('epochs', 'live', 100, to_timestamp(1200), 72100, to_timestamp(865200), 72100, 0)",
        "INSERT INTO subnet (netuid, registered_block, seen_block, seen_ts) \
         VALUES (1, 50, 100, to_timestamp(1200))",
        "INSERT INTO validator \
             (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
              snapshot_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 0, 1000, 0, 0, 1), \
                (decode(repeat('02', 32), 'hex'), 0, 1000, 0, 0, 1)",
        "INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, snapshot_block) \
         VALUES (decode(repeat('01', 32), 'hex'), 1, 1000, 1), \
                (decode(repeat('02', 32), 'hex'), 1, 1000, 1)",
        // Twelve epochs, one every 100 blocks, each of 0.1% for the first hotkey.
        "INSERT INTO epoch_dividend (ts, block_number, netuid, hotkey, dividend, stake_at_epoch) \
         SELECT to_timestamp(12 * b), b, 1, decode(repeat('01', 32), 'hex'), 1, 1000 \
         FROM generate_series(200, 1300, 100) AS b",
    ] {
        execute(&url, sql).await.unwrap();
    }

    Store::migrate(&url).await.unwrap();
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let before = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();
    let mut tx = store.begin().await.unwrap();
    refresh_stake_yields(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let after = store
        .subnet_stakes(NetUid::new(1), Page::first(1_000))
        .await
        .unwrap();

    // The job covers 10 days: from block 100 at 1,200 s to block 72,100 at 865,200 s.
    let windows = |stakes: &[bt_store::Stake]| -> Vec<(u64, Option<u64>, u64)> {
        stakes
            .iter()
            .map(|stake| {
                let window = stake.epochs.unwrap();
                let earning = window.earned.map(|earned| earned.epochs.get());
                (window.subnet_epochs, earning, window.window_secs)
            })
            .collect()
    };
    assert_eq!(windows(&before), [(0, None, 864_000), (0, None, 864_000)]);
    assert_eq!(
        windows(&after),
        [(12, Some(12), 864_000), (12, None, 864_000)]
    );
    let log_growth = after[0].epochs.unwrap().earned.unwrap().log_growth;
    assert!(
        (log_growth - 12.0 * 1.001_f64.ln()).abs() < 1e-15,
        "{log_growth}"
    );
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let dividend_indexes: Vec<String> = sqlx::query_scalar(
        "SELECT indexname::text FROM pg_indexes WHERE tablename = 'epoch_dividend' ORDER BY 1",
    )
    .fetch_all(&mut conn)
    .await
    .unwrap();
    assert_eq!(dividend_indexes, ["epoch_dividend_pkey"]);
}

/// A database from before migration 0013 holds validators with no rank. The migration ranks
/// them as the `validators` job ranks its next snapshot, so the list is whole at once.
#[tokio::test]
async fn migration_0013_ranks_the_validators_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 12).await;
    let rows = "INSERT INTO validator \
                    (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
                     snapshot_block) \
                SELECT decode(repeat(to_hex(i), 64), 'hex'), 0, stake, 0, 0, 1 \
                FROM (VALUES (5, 7), (9, 7), (1, 0), (4, 8), (3, 7)) AS v(i, stake)";
    execute(&url, rows).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0013_validator_rank",
            "0014_basket_snapshot_covering_key",
            "0015_checkpoint_mode",
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let listed = store
        .staked_validators(Page::first(10), RaoSum::new(0))
        .await
        .unwrap();
    let ranked: Vec<(u8, Option<u32>)> = listed
        .iter()
        .map(|validator| (validator.row.hotkey.bytes()[0], validator.rank))
        .collect();
    assert_eq!(
        ranked,
        [
            (0x44, Some(1)),
            (0x33, Some(2)),
            (0x55, Some(3)),
            (0x99, Some(4))
        ]
    );
    let unranked = store.validator(bt_domain::Hotkey::new([0x11; 32])).await;
    assert_eq!(unranked.unwrap().unwrap().rank, None);
}

/// Migration 0014 replaces the primary key of `basket_snapshot` with one that holds every
/// column. The snapshots a database already held stay, and a hotkey still has one row at a time.
#[tokio::test]
async fn migration_0014_keeps_the_snapshots_and_one_row_for_a_hotkey_at_a_time() {
    let url = support::empty().await;
    migrate_through(&url, 13).await;
    let snapshot = "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
                    VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 7, 1, 1), \
                           (to_timestamp(12000), 1000, decode(repeat('01', 32), 'hex'), 8, 1, 1)";
    execute(&url, snapshot).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0014_basket_snapshot_covering_key",
            "0015_checkpoint_mode",
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let again = "INSERT INTO basket_snapshot (ts, block_number, hotkey, rate_bits, shares, nav_tao) \
                 VALUES (to_timestamp(6000), 500, decode(repeat('01', 32), 'hex'), 9, 1, 1)";
    let refused = execute(&url, again).await;
    let kept = format!("{again} ON CONFLICT (hotkey, ts) DO NOTHING");
    execute(&url, &kept).await.unwrap();
    let mut conn = PgConnection::connect(&url).await.unwrap();
    let rates: Vec<String> =
        sqlx::query_scalar("SELECT rate_bits::text FROM basket_snapshot ORDER BY ts")
            .fetch_all(&mut conn)
            .await
            .unwrap();
    let code = refused
        .unwrap_err()
        .as_database_error()
        .and_then(|error| error.code().map(|code| code.into_owned()));
    assert_eq!(code.as_deref(), Some("23505"));
    assert_eq!(rates, ["7", "8"]);
}

/// Before migration 0016 a row with nothing committed held `to_timestamp(0)` and the block
/// before its start, and `checkpoint set` left `to_timestamp(0)`. The migration makes both
/// `NULL`, and keeps the values of a row that committed.
#[tokio::test]
async fn migration_0016_turns_the_placeholders_of_a_row_into_null() {
    let url = support::empty().await;
    migrate_through(&url, 15).await;
    let rows = "INSERT INTO checkpoint \
                    (worker, start_block, last_block, last_block_ts, target_block, blocks_per_sec) \
                VALUES ('prices', 100, 200, to_timestamp(2400), 205, 1), \
                       ('epochs', 100, 150, to_timestamp(0), 205, 1), \
                       ('baskets', 500, 499, to_timestamp(0), 499, 0)";
    execute(&url, rows).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0016_checkpoint_nothing_committed",
            "0017_validator_changed_rows",
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let rows: Vec<_> = store
        .checkpoints()
        .await
        .unwrap()
        .into_iter()
        .map(|cp| {
            let ts = cp.last_block_ts.map(|ts| ts.0.timestamp());
            (
                cp.worker.clone(),
                cp.committed().map(BlockNumber::get),
                ts,
                cp.target_block.map(BlockNumber::get),
            )
        })
        .collect();
    let row = |worker: &str, committed, ts, target| (worker.to_owned(), committed, ts, target);
    assert_eq!(
        rows,
        [
            row("baskets", None, None, None),
            row("epochs", Some(150), None, Some(205)),
            row("prices", Some(200), Some(2400), Some(205)),
        ]
    );
}

/// Migration 0018 renames the two figures of a validator. A row that a database already held
/// reads back with the same values under the new names.
#[tokio::test]
async fn migration_0018_keeps_the_figures_a_database_already_held() {
    let url = support::empty().await;
    migrate_through(&url, 17).await;
    let row = "INSERT INTO validator \
                   (hotkey, take, global_weighted_stake, global_nominators, active_subnets, \
                    updated_block, rank) \
               VALUES (decode(repeat('07', 32), 'hex'), 11796, 123456789012345678901234, 42, 3, \
                       1, 1)";
    execute(&url, row).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0018_validator_figure_names",
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let held = store
        .validator(bt_domain::Hotkey::new([7; 32]))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            held.row.take,
            held.row.weighted_stake,
            held.row.nominators,
            held.row.active_subnets,
            held.rank
        ),
        (
            Take::new(11_796),
            RaoSum::new(123_456_789_012_345_678_901_234),
            42,
            3,
            Some(1)
        )
    );
}

/// A database from before migration 0019 can hold stake rows that the constraints of 0019
/// refuse: a stake of 0, which the column allowed, and the stake of a hotkey with no `validator`
/// row. The migration deletes both, as the next snapshot would, and keeps every other row.
#[tokio::test]
async fn migration_0019_deletes_the_stakes_its_constraints_refuse() {
    let url = support::empty().await;
    migrate_through(&url, 18).await;
    let rows = "INSERT INTO validator \
                    (hotkey, take, weighted_stake, nominators, active_subnets, updated_block, rank) \
                VALUES (decode(repeat('11', 32), 'hex'), 0, 5, 0, 0, 1, 1), \
                       (decode(repeat('22', 32), 'hex'), 0, 0, 0, 0, 1, NULL); \
                INSERT INTO validator_subnet (hotkey, netuid, alpha_stake, updated_block) \
                VALUES (decode(repeat('11', 32), 'hex'), 1, 5, 1), \
                       (decode(repeat('11', 32), 'hex'), 2, 0, 1), \
                       (decode(repeat('22', 32), 'hex'), 0, 3, 1), \
                       (decode(repeat('33', 32), 'hex'), 1, 7, 1)";
    let mut conn = PgConnection::connect(&url).await.unwrap();
    sqlx::raw_sql(rows).execute(&mut conn).await.unwrap();

    let report = Store::migrate(&url).await.unwrap();

    assert_eq!(
        report.applied,
        [
            "0019_validator_invariants",
            "0020_epoch_dividend_compression",
            "0021_additive_read_grants",
            "0022_retention_by_chain_time",
        ]
    );
    let store = Store::connect(&url, PoolSettings::ingest()).await.unwrap();
    let kept: Vec<(u8, u16, u64)> = store
        .validator_subnets()
        .await
        .unwrap()
        .into_iter()
        .map(|(_, s)| (s.hotkey.bytes()[0], s.netuid.get(), s.alpha_stake.get()))
        .collect();
    assert_eq!(kept, [(0x11, 1, 5), (0x22, 0, 3)]);
}
