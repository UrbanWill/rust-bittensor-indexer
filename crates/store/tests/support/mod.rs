//! Helpers shared by the migration tests, beside the database helpers of `bt_test_support`.

pub(crate) use bt_test_support::db::*;

use sqlx::migrate::Migrator;
use sqlx::{Connection, PgConnection};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};

pub(crate) const MIGRATIONS: [&str; 22] = [
    "0001_pipeline_state",
    "0002_subnet_price",
    "0003_validators",
    "0004_epoch_dividend",
    "0005_basket_snapshot",
    "0006_subnet_identity",
    "0007_subnet",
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
];

pub(crate) fn applied_from(first: usize) -> &'static [&'static str] {
    MIGRATIONS.get(first - 1..).unwrap()
}

pub(crate) async fn migrate_through(url: &str, last: i64) {
    run_migrations(url, last, None).await;
}

pub(crate) async fn run_migrations(url: &str, last: i64, later: Option<(&str, &str)>) {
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
