//! The PostgreSQL store: migrations, the connection pool, and the queries of each job.

mod baskets;
mod checkpoint;
mod column;
mod epochs;
mod error;
mod identities;
mod lock;
mod prices;
mod progress;
mod queries;
mod runtime_version;
mod subnets;
mod validators;
mod yields;

pub use baskets::insert_basket_snapshots;
pub use checkpoint::{CheckpointUpdate, LockedCheckpoint, lock_checkpoint};
pub use epochs::{insert_epoch_dividends, insert_subnet_epochs};
pub use error::StoreError;
pub use identities::{IdentityChanges, sync_identities};
pub use lock::IngestLock;
pub use prices::{PriceGaps, Scanned, insert_prices};
pub use queries::Page;
pub use queries::stake::Stake;
pub use queries::subnets::{IdentityRow, PoolRow, SubnetRow, SubnetsAtTip};
pub use queries::validators::RankedValidator;
pub use subnets::upsert_subnets;
pub use validators::replace_validators;
pub use yields::refresh_stake_yields;

/// The role of a connection, with a table it may write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleWrites {
    /// The role, `current_user`.
    pub role: String,
    /// The first table of `public` the role may insert into, update, delete from or truncate.
    /// `None` when it may write none.
    pub table: Option<String>,
}

use bt_domain::{Timestamp, ToF64};
use sqlx::migrate::{AppliedMigration, Migrate, MigrateError, Migration, Migrator};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions, PgQueryResult};
use sqlx::{Connection, PgConnection, PgPool, PgTransaction, Postgres};
use std::collections::BTreeSet;
use std::time::Duration;

static MIGRATOR: Migrator = sqlx::migrate!();

/// How a pool connects and how long its calls may run.
#[derive(Clone, Copy, Debug)]
pub struct PoolSettings {
    /// The most connections the pool opens.
    pub max_connections: u32,
    /// How long a caller waits for a free connection.
    pub acquire_timeout: Duration,
    /// How long one statement runs before the server cancels it.
    pub statement_timeout: Duration,
    /// Whether a statement may run on parallel workers.
    pub parallel_query: bool,
    /// The `application_name` of each connection, which `pg_stat_activity` shows.
    pub application_name: &'static str,
}

impl PoolSettings {
    /// The settings of the ingest process.
    pub const fn ingest() -> Self {
        Self {
            max_connections: 10,
            acquire_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(60),
            parallel_query: true,
            application_name: "bt-indexer ingest",
        }
    }

    /// The settings of the API process, with `max_connections` from `api.db_max_connections`.
    /// The acquire timeout is shorter than the request timeout, so a pool that cannot serve
    /// answers quickly.
    ///
    /// Its statements run without parallel workers. PostgreSQL plans the sums of the stake
    /// routes in parallel on a connection's first runs, and each such statement takes dynamic
    /// shared memory. With 20 of them at once on the load test, in a container with the default
    /// 64 MB of `/dev/shm`, 54 requests failed with `could not resize shared memory segment`.
    /// The workers share the cores the other requests need, so they answer no more requests a
    /// second.
    pub const fn api(max_connections: u32) -> Self {
        Self {
            max_connections,
            acquire_timeout: Duration::from_secs(2),
            statement_timeout: Duration::from_secs(5),
            parallel_query: false,
            application_name: "bt-indexer serve",
        }
    }
}

/// The migrations one `Store::migrate` run applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MigrateReport {
    /// Each applied migration as `{version:04}_{description}`, such as `0001_pipeline_state`.
    /// Empty when the database was up to date.
    pub applied: Vec<String>,
}

/// A handle to the database. Cloning shares the pool.
#[derive(Clone)]
pub struct Store {
    pool: PgPool,
}

impl Store {
    /// Opens a pool that sets `statement_timeout` on every connection, and turns parallel query
    /// off on each unless `settings.parallel_query` allows it.
    pub async fn connect(url: &str, settings: PoolSettings) -> Result<Store, StoreError> {
        let pool = pool_options(settings)
            .connect_with(connect_options(url, settings.application_name)?)
            .await?;

        Ok(Store { pool })
    }

    /// Opens the pool of `connect` without connecting. A database that cannot be reached fails
    /// the first query instead of this call.
    pub fn connect_lazy(url: &str, settings: PoolSettings) -> Result<Store, StoreError> {
        let pool = pool_options(settings)
            .connect_lazy_with(connect_options(url, settings.application_name)?);

        Ok(Store { pool })
    }

    /// Sets `bt_db_pool_connections{pool, state}` to the pool's idle and used connections now.
    /// `pool` names the pool: `ingest`, `api`, or `ops`.
    pub fn report_connections(&self, pool: &'static str) {
        let idle = self.pool.num_idle();
        let used = usize::try_from(self.pool.size()).map_or(0, |size| size.saturating_sub(idle));
        for (state, connections) in [("idle", idle), ("used", used)] {
            metrics::gauge!("bt_db_pool_connections", "pool" => pool, "state" => state)
                .set(connections.to_f64());
        }
    }

    /// Takes a connection for one read of `queries`, and says why when none comes within the
    /// acquire timeout.
    ///
    /// sqlx reports two causes as one `PoolTimedOut`. With every connection open and in use,
    /// the pool was busy, which is `StoreError::PoolBusy`. With a connection left to open, the
    /// database did not accept it, because sqlx tries a refused connection again until the
    /// timeout. A caller that timed out while it connected has given its place back by now, so
    /// the pool is then below its size.
    pub(crate) async fn conn(&self) -> Result<PoolConnection<Postgres>, StoreError> {
        match self.pool.acquire().await {
            Err(sqlx::Error::PoolTimedOut)
                if self.pool.size() >= self.pool.options().get_max_connections() =>
            {
                Err(StoreError::PoolBusy)
            }
            acquired => Ok(acquired?),
        }
    }

    /// Succeeds once the database answers.
    pub async fn ping(&self) -> Result<(), StoreError> {
        sqlx::query("SELECT 1").execute(&self.pool).await?;

        Ok(())
    }

    /// The age past which the retention policy of the hypertable `table` drops a row. `None`
    /// when the table has no policy.
    pub async fn retention(&self, table: &str) -> Result<Option<Duration>, StoreError> {
        let secs = sqlx::query_scalar!(
            "SELECT EXTRACT(EPOCH FROM (config->>'drop_after')::interval)::bigint \
             FROM timescaledb_information.jobs \
             WHERE proc_name = 'policy_retention' AND hypertable_name = $1",
            table,
        )
        .fetch_optional(&self.pool)
        .await?
        .flatten();

        secs.map(|secs| column::fit("retention", secs).map(Duration::from_secs))
            .transpose()
    }

    /// The role of the connection, with the first table of `public` it may write.
    pub async fn writable_table(&self) -> Result<RoleWrites, StoreError> {
        let row = sqlx::query!(
            r#"SELECT current_user AS "role!", (
                   SELECT c.relname::text FROM pg_class c
                   WHERE c.relnamespace = 'public'::regnamespace AND c.relkind IN ('r', 'p')
                       AND has_table_privilege(c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE')
                   ORDER BY c.relname LIMIT 1
               ) AS table"#
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(RoleWrites {
            role: row.role,
            table: row.table,
        })
    }

    /// Drops each chunk of the hypertables `tables` whose rows are all older than `chain_time`
    /// minus the age of the table's retention policy, and returns how many it dropped.
    ///
    /// The policies do not run on their schedule, because they count from the wall clock. A job
    /// calls this with the chain time of its commit, so a stopped job keeps the rows of the
    /// window the API serves from its checkpoint. A table with no chunk to drop is not touched,
    /// so the call takes no lock on most commits.
    pub async fn drop_expired(
        &self,
        tables: &[&str],
        chain_time: Timestamp,
    ) -> Result<u64, StoreError> {
        #[expect(
            clippy::as_conversions,
            reason = "`tables as &[&str]` overrides the type sqlx infers for $1, and converts nothing"
        )]
        let dropped = sqlx::query_scalar!(
            r#"WITH due AS MATERIALIZED (
                   SELECT j.hypertable_name::text AS name,
                       $2::timestamptz - (j.config->>'drop_after')::interval AS older_than
                   FROM timescaledb_information.jobs j
                   WHERE j.proc_name = 'policy_retention'
                       AND j.hypertable_name::text = ANY($1::text[])
                       AND EXISTS (
                           SELECT FROM timescaledb_information.chunks c
                           WHERE c.hypertable_name = j.hypertable_name
                               AND c.range_end <= $2::timestamptz
                                   - (j.config->>'drop_after')::interval
                       )
               )
               SELECT count(*) AS "dropped!"
               FROM due, drop_chunks(quote_ident(due.name)::regclass, older_than => due.older_than)"#,
            tables as &[&str],
            chain_time.0,
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(u64::try_from(dropped).unwrap_or_default())
    }

    /// Begins a transaction. Dropping it without `commit` rolls it back.
    pub async fn begin(&self) -> Result<PgTransaction<'static>, StoreError> {
        Ok(self.pool.begin().await?)
    }

    /// Applies the embedded migrations on one connection, not a pool.
    /// A failed run keeps its advisory lock until its connection closes, so the connection closes here.
    ///
    /// It refuses with `StoreError::MigrateAsAnotherRole`, before it applies anything, when
    /// `_sqlx_migrations` exists and belongs to another role than the one it connected as.
    ///
    /// A statement that waits `MIGRATE_LOCK_TIMEOUT` for a lock fails with
    /// `StoreError::MigrationBlocked`, which names the sessions that held the lock. A second
    /// connection reads them while the migrations run.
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
    /// It writes, as `ingest` and the `checkpoint` commands do. It runs only on exactly the
    /// migrations of its binary.
    Write,
    /// It only reads, as `serve` and `status` do. It also runs on later migrations whose name
    /// starts with `additive`, which add and change nothing that it reads.
    Read,
}

/// The first word of the name of a migration that an older reader runs on, as in
/// `0023_additive_subnet_note.sql`. sqlx stores the name with spaces.
const ADDITIVE: &str = "additive ";

/// How long a statement of `migrate` waits for a lock. A DDL statement that waits keeps its
/// place in the lock queue, and every later query of its table waits behind it.
const MIGRATE_LOCK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one statement of `migrate` runs.
const MIGRATE_STATEMENT_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// How often `migrate` reads the sessions that hold a lock its connection waits for.
const BLOCKER_POLL: Duration = Duration::from_millis(100);
/// `lock_not_available`, which a statement that reached `lock_timeout` fails with.
const LOCK_NOT_AVAILABLE: &str = "55P03";

/// Records the rows one write of a batch changed in `table`, in `bt_batch_rows{table}`.
fn wrote(table: &'static str) -> impl Fn(PgQueryResult) {
    move |done| {
        metrics::histogram!("bt_batch_rows", "table" => table).record(done.rows_affected().to_f64())
    }
}

/// The `application_name` of the connection that `Store::migrate` applies the migrations on.
const MIGRATE: &str = "bt-indexer migrate";

/// The options of `url`, with `application_name` in place of any the URL names.
pub(crate) fn connect_options(
    url: &str,
    application_name: &str,
) -> Result<PgConnectOptions, StoreError> {
    let options: PgConnectOptions = url.parse()?;

    Ok(options.application_name(application_name))
}

fn pool_options(settings: PoolSettings) -> PgPoolOptions {
    let statement_timeout_ms = settings.statement_timeout.as_millis().to_string();
    PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .acquire_timeout(settings.acquire_timeout)
        .after_connect(move |conn, _| {
            let statement_timeout_ms = statement_timeout_ms.clone();
            Box::pin(async move {
                sqlx::query("SELECT set_config('statement_timeout', $1, false)")
                    .bind(statement_timeout_ms)
                    .execute(&mut *conn)
                    .await?;
                if !settings.parallel_query {
                    sqlx::query("SET max_parallel_workers_per_gather = 0")
                        .execute(conn)
                        .await?;
                }
                Ok(())
            })
        })
}

/// Runs `apply` on `conn` with the timeouts of `migrate`, and reads on `watcher` which sessions
/// hold the lock that `conn` waits for.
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

/// Each session that holds a lock the session `pid` waits for, as its pid, its
/// `application_name`, its role, its state and the start of its query.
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

/// `additive` holds the versions whose name marks them additive.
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
