#![allow(clippy::unwrap_used)]
//! The two roles of a deployment: a writer that owns the database, and a reader that only
//! connects.

use bt_test_support::db as support;

use bt_store::{IngestLock, PoolSettings, RoleWrites, SchemaUse, Store, StoreError};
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
    let writes = store.writable_table().await.unwrap();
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

    assert_eq!(
        writes,
        RoleWrites {
            role: READER.to_owned(),
            table: None,
        }
    );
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
    assert_eq!(
        admin.writable_table().await.unwrap(),
        RoleWrites {
            role: "postgres".to_owned(),
            table: Some("_sqlx_migrations".to_owned()),
        }
    );
}

/// A database that a superuser migrated, and that `deploy/roles.sql` then gave to the writer.
/// A table that a later migration of the writer creates is read like the others.
#[tokio::test]
async fn a_table_the_writer_creates_after_deploy_roles_sql_is_read_by_the_reader() {
    let (_admin, url) = support::migrated().await;
    support::login_role(WRITER).await;
    support::login_role(READER).await;
    support::apply_roles(&url, WRITER, READER).await;
    let mut writer = PgConnection::connect(&support::as_role(&url, WRITER))
        .await
        .unwrap();
    let mut reader = PgConnection::connect(&support::as_role(&url, READER))
        .await
        .unwrap();

    let created = refused(&mut writer, "CREATE TABLE added_later (x int)").await;
    let read = refused(&mut reader, "SELECT count(*) FROM added_later").await;

    assert_eq!(created, None);
    assert_eq!(read, None);
    let migrated = Store::migrate(&support::as_role(&url, WRITER)).await;
    assert!(migrated.is_ok(), "{migrated:?}");
}

/// `migrate` as a role that does not own `_sqlx_migrations` would create tables that belong to
/// that role, so it refuses before it applies anything.
#[tokio::test]
async fn migrate_refuses_a_role_that_does_not_own_the_migration_table() {
    let (_admin, url) = support::migrated().await;
    support::login_role(WRITER).await;

    let refused = Store::migrate(&support::as_role(&url, WRITER)).await;

    let Err(err) = refused else {
        panic!("migrate ran as a role that does not own _sqlx_migrations")
    };
    assert_eq!(
        err.to_string(),
        format!(
            "`migrate` runs as {WRITER}, and _sqlx_migrations belongs to postgres. Run it as \
             postgres, or give every table to the writer with deploy/roles.sql first"
        )
    );
}

/// Roles of their own, so that `deploy/roles.sql` creates them on a server that other runs share.
fn new_roles() -> (String, String) {
    let run = std::hash::BuildHasher::hash_one(&std::hash::RandomState::new(), 0_u8) >> 32;
    (
        format!("bt_new_writer_{run:x}"),
        format!("bt_new_reader_{run:x}"),
    )
}

/// `deploy/roles.sql` reads the passwords from the environment, and no `psql` argument holds
/// them. Each role it creates logs in with its password.
#[tokio::test]
async fn deploy_roles_sql_creates_each_role_with_the_password_in_the_environment() {
    let url = support::empty().await;
    let (writer, reader) = new_roles();

    support::roles_sql(&url, &writer, &reader, Some("from-the-env"))
        .await
        .unwrap();

    for role in [&writer, &reader] {
        let (scheme, rest) = url.split_once("://").unwrap();
        let (_, host) = rest.rsplit_once('@').unwrap();
        let as_role = format!("{scheme}://{role}:from-the-env@{host}");
        let connected = PgConnection::connect(&as_role).await.map(drop);
        assert!(connected.is_ok(), "{role}: {connected:?}");
    }
}

#[tokio::test]
async fn deploy_roles_sql_without_a_password_creates_no_role_and_says_which_variable_to_set() {
    let url = support::empty().await;
    let (writer, reader) = new_roles();

    let err = support::roles_sql(&url, &writer, &reader, None)
        .await
        .unwrap_err();

    assert!(
        err.contains(&format!(
            "the role {writer} does not exist. Set DB_WRITER_PASSWORD to create it"
        )),
        "{err}"
    );
}
