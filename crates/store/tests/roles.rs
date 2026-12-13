#![allow(clippy::unwrap_used)]
//! The two roles of a deployment: a writer that owns the database, and a reader that only
//! connects.

use bt_test_support::db as support;

use bt_store::{IngestLock, PoolSettings, SchemaUse, Store, StoreError};
use sqlx::{Connection, PgConnection};

const WRITER: &str = "bt_test_writer";
const READER: &str = "bt_test_reader";
/// `insufficient_privilege`.
const DENIED: &str = "42501";

/// The SQLSTATE that `sql` fails with on `conn`, or `None` when it succeeds.
async fn refused(conn: &mut PgConnection, sql: &str) -> Option<String> {
    match sqlx::raw_sql(sql).execute(&mut *conn).await {
        Ok(_) => None,
        Err(sqlx::Error::Database(err)) => err.code().map(|code| code.into_owned()),
        Err(err) => Some(err.to_string()),
    }
}

/// The writer is no superuser. It migrates the database it owns, writes, runs the policy jobs
/// of the tables it owns, and holds the ingest lock, which the reader sees and cannot take.
#[tokio::test]
async fn a_writer_that_owns_the_database_migrates_writes_and_runs_its_policies() {
    let url = support::empty_owned_by(WRITER).await;
    support::login_role(READER).await;
    let writer_url = support::as_role(&url, WRITER);
    let reader_url = support::as_role(&url, READER);

    Store::migrate(&writer_url).await.unwrap();
    let writer = Store::connect(&writer_url, PoolSettings::ingest())
        .await
        .unwrap();
    writer.check_version(SchemaUse::Write).await.unwrap();
    let mut session = PgConnection::connect(&writer_url).await.unwrap();
    for sql in [
        "INSERT INTO subnet_price VALUES (now() - INTERVAL '10 days', 1, 1, 1, 1, 1, 1, 1), \
             (now(), 2, 1, 1, 1, 1, 1, 1)",
        "DELETE FROM checkpoint",
    ] {
        assert_eq!(refused(&mut session, sql).await, None, "{sql}");
    }
    let jobs: Vec<i32> = sqlx::query_scalar(
        "SELECT job_id FROM timescaledb_information.jobs WHERE hypertable_name = 'subnet_price' \
         ORDER BY job_id",
    )
    .fetch_all(&mut session)
    .await
    .unwrap();
    for job in &jobs {
        sqlx::query("CALL run_job($1)")
            .bind(job)
            .execute(&mut session)
            .await
            .unwrap();
    }
    let kept: Vec<i32> = sqlx::query_scalar("SELECT block_number FROM subnet_price")
        .fetch_all(&mut session)
        .await
        .unwrap();
    let _lock = IngestLock::acquire(&writer_url, "bt-indexer ingest lock")
        .await
        .unwrap();
    let mut reader = PgConnection::connect(&reader_url).await.unwrap();
    let held_by: Vec<String> = sqlx::query_scalar(
        "SELECT a.application_name FROM pg_locks l JOIN pg_stat_activity a USING (pid) \
         WHERE l.locktype = 'advisory' AND l.database = \
             (SELECT oid FROM pg_database WHERE datname = current_database())",
    )
    .fetch_all(&mut reader)
    .await
    .unwrap();
    let second = IngestLock::acquire(&reader_url, "bt-indexer ingest lock")
        .await
        .map(drop);

    assert_eq!(jobs.len(), 2, "a retention and a compression policy");
    assert_eq!(kept, [2], "the retention policy ran as the writer");
    assert_eq!(held_by, ["bt-indexer ingest lock"]);
    assert!(
        matches!(second, Err(StoreError::IngestRunning)),
        "{second:?}"
    );
}

/// The reader reads what `serve` and `status` read, also from a compressed chunk, and nothing
/// else. It writes nothing and creates nothing.
#[tokio::test]
async fn a_role_that_only_connects_reads_what_serve_reads_and_nothing_else() {
    let (admin, url) = support::migrated().await;
    support::login_role(READER).await;
    let mut owner = PgConnection::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO subnet_price VALUES (now() - INTERVAL '3 days', 1, 1, 1, 1, 1, 1, 1); \
         SELECT compress_chunk(c) FROM show_chunks('subnet_price') c",
    )
    .execute(&mut owner)
    .await
    .unwrap();
    let reader_url = support::as_role(&url, READER);
    let store = Store::connect(&reader_url, PoolSettings::api(1))
        .await
        .unwrap();
    let mut reader = PgConnection::connect(&reader_url).await.unwrap();

    store.check_version(SchemaUse::Read).await.unwrap();
    let (role, writable) = store.writable_table().await.unwrap();
    let mut read = Vec::new();
    for table in [
        "_sqlx_migrations",
        "chain_head",
        "checkpoint",
        "job",
        "subnet",
        "subnet_price",
        "subnet_identity",
        "basket_snapshot",
        "validator",
        "validator_subnet",
        "stake_yield",
        "yield_span",
        "runtime_version",
        "epoch_dividend",
        "subnet_epoch",
    ] {
        let sql = format!("SELECT count(*) FROM {table}");
        read.push((table, refused(&mut reader, &sql).await));
    }
    let compressed: i64 = sqlx::query_scalar("SELECT count(*) FROM subnet_price")
        .fetch_one(&mut reader)
        .await
        .unwrap();
    let mut written = Vec::new();
    for sql in [
        "INSERT INTO checkpoint (worker, start_block, last_block, blocks_per_sec) \
         VALUES ('prices', 1, 0, 0)",
        "DELETE FROM subnet_price",
        "UPDATE chain_head SET finalized_block = 1",
        "CREATE TABLE intruder (x int)",
    ] {
        written.push(refused(&mut reader, sql).await);
    }

    assert_eq!(role, READER);
    assert_eq!(writable, None);
    let denied = Some(DENIED.to_owned());
    for (table, outcome) in read {
        let expected = match table {
            "runtime_version" | "epoch_dividend" | "subnet_epoch" => denied.clone(),
            _ => None,
        };
        assert_eq!(outcome, expected, "{table}");
    }
    assert_eq!(compressed, 1);
    assert_eq!(
        written,
        [denied.clone(), denied.clone(), denied.clone(), denied]
    );
    let (owner_role, owner_writes) = admin.writable_table().await.unwrap();
    assert_eq!(owner_role, "postgres");
    assert_eq!(owner_writes.as_deref(), Some("_sqlx_migrations"));
}
