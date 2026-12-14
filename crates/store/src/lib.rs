//! The PostgreSQL store: migrations, the connection pool, and the queries of each job.

mod baskets;
mod checkpoint;
mod column;
mod epochs;
mod error;
mod identities;
mod lock;
mod migrate;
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
pub use migrate::{MigrateReport, SchemaUse};
pub use prices::{PriceGaps, Scanned, insert_prices};
pub use queries::Page;
pub use queries::stake::Stake;
pub use queries::subnets::{IdentityRow, PoolRow, SubnetRow, SubnetsAtTip};
pub use queries::validators::RankedValidator;
pub use subnets::upsert_subnets;
pub use validators::replace_validators;
pub use yields::refresh_stake_yields;

use bt_domain::{Timestamp, ToF64};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{PgPool, PgTransaction, Postgres};
use std::time::Duration;

/// The role of a connection, with a table it may write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoleWrites {
    /// The role, `current_user`.
    pub role: String,
    /// The first table of `public` the role may insert into, update, delete from or truncate.
    /// `None` when it may write none.
    pub table: Option<String>,
}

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
    /// How long a caller of the API pool waits for a free connection by default.
    pub const API_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(2);

    /// How long one statement of the API pool runs by default before the server cancels it.
    pub const API_STATEMENT_TIMEOUT: Duration = Duration::from_secs(5);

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
            acquire_timeout: Self::API_ACQUIRE_TIMEOUT,
            statement_timeout: Self::API_STATEMENT_TIMEOUT,
            parallel_query: false,
            application_name: "bt-indexer serve",
        }
    }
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

        column::fit("dropped chunks", dropped)
    }

    /// Begins a transaction. Dropping it without `commit` rolls it back.
    pub async fn begin(&self) -> Result<PgTransaction<'static>, StoreError> {
        Ok(self.pool.begin().await?)
    }
}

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
