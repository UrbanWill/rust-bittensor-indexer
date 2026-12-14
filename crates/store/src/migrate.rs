use crate::{Store, StoreError, connect_options};
use sqlx::migrate::{AppliedMigration, Migrate, MigrateError, Migration, Migrator};
use sqlx::{Connection, PgConnection};
use std::collections::BTreeSet;
use std::time::Duration;

static MIGRATOR: Migrator = sqlx::migrate!();

/// The migrations one `Store::migrate` run applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateReport {
    /// Each applied migration as `{version:04}_{description}`, such as `0001_pipeline_state`.
    /// Empty when the database was up to date.
    pub applied: Vec<String>,
}

impl Store {
    /// Applies the embedded migrations on one connection, not a pool.
    /// A failed run keeps its advisory lock until its connection closes, so the connection closes here.
    ///
    /// Refuses with `StoreError::MigrateAsAnotherRole` when `_sqlx_migrations` belongs to another
    /// role, and fails with `StoreError::MigrationBlocked` when a statement waits
    /// `MIGRATE_LOCK_TIMEOUT` for a lock.
    pub async fn migrate(url: &str) -> Result<MigrateReport, StoreError> {
        let options = connect_options(url, MIGRATE)?;
        let mut conn = PgConnection::connect_with(&options).await?;
        let (role, owner): (String, Option<String>) = sqlx::query_as(
            "SELECT current_user::text, (SELECT pg_get_userbyid(relowner)::text FROM pg_class \
             WHERE oid = to_regclass('public._sqlx_migrations'))",
        )
        .fetch_one(&mut conn)
        .await?;
        if let Some(owner) = owner.filter(|owner| *owner != role) {
            let _ = conn.close().await;
            return Err(StoreError::MigrateAsAnotherRole { role, owner });
        }
        let mut watcher = PgConnection::connect_with(&options).await?;
        let report = apply_watched(&mut conn, &mut watcher).await;
        let _ = conn.close().await;
        let _ = watcher.close().await;

        report
    }

    /// Checks that the database holds the migrations this binary embeds, and no later one that
    /// `schema` refuses. Changes nothing.
    pub async fn check_version(&self, schema: SchemaUse) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        let applied = applied(&mut conn).await?;
        if !applied.is_empty()
            && let Some(version) = conn.dirty_version().await?
        {
            return Err(StoreError::Version(MigrateError::Dirty(version)));
        }

        let additive: Vec<i64> = if applied.is_empty() {
            Vec::new()
        } else {
            sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE description LIKE $1")
                .bind(format!("{ADDITIVE}%"))
                .fetch_all(&mut *conn)
                .await?
        };

        verify(&applied, &additive, schema).map_err(StoreError::Version)
    }
}

/// What a process does with the schema, which decides the migrations it runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SchemaUse {
    /// Writes, as `ingest` does, and runs only on exactly the migrations of its binary.
    Write,
    /// Only reads, as `serve` does, and also runs on later migrations named `additive`.
    Read,
}

/// sqlx stores a migration's name with spaces for its underscores.
const ADDITIVE: &str = "additive ";

/// A DDL statement that waits keeps its place in the lock queue, and every later query of its
/// table waits behind it.
const MIGRATE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
const MIGRATE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const BLOCKER_POLL: Duration = Duration::from_millis(100);
const LOCK_NOT_AVAILABLE: &str = "55P03";

const MIGRATE: &str = "bt-indexer migrate";

async fn apply_watched(
    conn: &mut PgConnection,
    watcher: &mut PgConnection,
) -> Result<MigrateReport, StoreError> {
    sqlx::raw_sql(&format!(
        "SET lock_timeout = {}; SET statement_timeout = {}",
        MIGRATE_LOCK_TIMEOUT.as_millis(),
        MIGRATE_STATEMENT_TIMEOUT.as_millis(),
    ))
    .execute(&mut *conn)
    .await?;
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await?;
    let mut held_by = Vec::new();
    let applying = apply(conn);
    tokio::pin!(applying);
    let applied = loop {
        tokio::select! {
            applied = &mut applying => break applied,
            () = tokio::time::sleep(BLOCKER_POLL) => {
                let blockers = blockers(watcher, pid).await.unwrap_or_default();
                if !blockers.is_empty() {
                    held_by = blockers;
                }
            }
        }
    };

    match applied {
        Err(StoreError::Db(sqlx::Error::Database(err)))
            if err.code().as_deref() == Some(LOCK_NOT_AVAILABLE) =>
        {
            Err(StoreError::MigrationBlocked {
                waited: MIGRATE_LOCK_TIMEOUT,
                held_by: if held_by.is_empty() {
                    "a session that ended before it was read".to_owned()
                } else {
                    held_by.join("; ")
                },
            })
        }
        applied => applied,
    }
}

async fn blockers(watcher: &mut PgConnection, pid: i32) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT format('pid %s `%s` (role %s, %s since %s: %s)', a.pid, a.application_name, \
             a.usename, a.state, COALESCE(a.xact_start, a.query_start), left(a.query, 200)) \
         FROM pg_stat_activity a WHERE a.pid = ANY(pg_blocking_pids($1)) ORDER BY a.pid",
    )
    .bind(pid)
    .fetch_all(watcher)
    .await
}

async fn apply(conn: &mut PgConnection) -> Result<MigrateReport, StoreError> {
    let before = applied_versions(conn).await?;
    MIGRATOR.run(&mut *conn).await?;
    let after = applied_versions(conn).await?;
    let applied = MIGRATOR
        .iter()
        .filter(|m| after.contains(&m.version) && !before.contains(&m.version))
        .map(name)
        .collect();

    Ok(MigrateReport { applied })
}

async fn applied_versions(conn: &mut PgConnection) -> Result<BTreeSet<i64>, StoreError> {
    let applied = applied(conn).await?;

    Ok(applied.iter().map(|a| a.version).collect())
}

async fn applied(conn: &mut PgConnection) -> Result<Vec<AppliedMigration>, StoreError> {
    let has_table: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await?;
    if !has_table {
        return Ok(Vec::new());
    }

    Ok(conn.list_applied_migrations().await?)
}

fn verify(
    applied: &[AppliedMigration],
    additive: &[i64],
    schema: SchemaUse,
) -> Result<(), MigrateError> {
    let newest = MIGRATOR.iter().map(|m| m.version).max().unwrap_or(0);
    for row in applied {
        match MIGRATOR.iter().find(|m| m.version == row.version) {
            None if schema == SchemaUse::Read
                && row.version > newest
                && additive.contains(&row.version) => {}
            None => return Err(MigrateError::VersionMissing(row.version)),
            Some(m) if m.checksum != row.checksum => {
                return Err(MigrateError::VersionMismatch(row.version));
            }
            Some(_) => {}
        }
    }
    let behind = MIGRATOR
        .iter()
        .find(|m| !applied.iter().any(|row| row.version == m.version));

    match behind {
        Some(m) => Err(MigrateError::VersionNotPresent(m.version)),
        None => Ok(()),
    }
}

/// sqlx stores the description with spaces, such as `pipeline state`.
fn name(m: &Migration) -> String {
    format!("{:04}_{}", m.version, m.description.replace(' ', "_"))
}
