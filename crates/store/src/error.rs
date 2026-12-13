//! Errors from the database.

use bt_domain::{BlockNumber, Disposition, HasDisposition};
use sqlx::migrate::MigrateError;

const RETRY_SQLSTATES: [&str; 6] = [
    "40001", // serialization failure
    "40P01", // deadlock
    "57014", // query canceled
    "57P01", // admin shutdown
    "57P02", // crash shutdown
    "57P03", // cannot connect now
];

/// Errors from the database.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A query that must return a row returned none.
    #[error("row not found")]
    NotFound,
    /// A value is outside the range of its column.
    #[error("{value} does not fit column {column}")]
    Overflow {
        /// The column that rejected the value.
        column: &'static str,
        /// The value that did not fit.
        value: i128,
    },
    /// A row of a block has no value for a `NOT NULL` column.
    #[error("block {block} has no value for column {column}")]
    Missing {
        /// The column that needs the value.
        column: &'static str,
        /// The block the row came from.
        block: BlockNumber,
    },
    /// A commit found the job's checkpoint above the last block of its own batch, so another
    /// process has committed newer blocks of the job.
    #[error(
        "the checkpoint of {worker} is at block {stored}, above block {batch}, the last block \
         of this commit. Another ingest process writes this database"
    )]
    StaleCommit {
        /// The job.
        worker: &'static str,
        /// The `last_block` of the job's checkpoint row.
        stored: BlockNumber,
        /// The last block of the batch that the commit holds.
        batch: BlockNumber,
    },
    /// Another session holds the ingest lock of the database.
    #[error(
        "another `bt-indexer ingest` is running against this database. One database takes one \
         ingest process"
    )]
    IngestRunning,
    /// Every connection of the pool stayed in use for the whole acquire timeout.
    #[error("every connection of the pool is in use")]
    PoolBusy,
    /// The applied migrations differ from the ones this binary embeds.
    #[error("database migrations do not match this binary")]
    Version(#[source] MigrateError),
    /// A statement of `migrate` waited `waited` for a lock that other sessions held, and
    /// stopped so that no query queues behind it.
    #[error(
        "a migration waited {waited:?} for a lock and stopped, so that no query of its table \
         queues behind it. Held by {held_by}. Run `bt-indexer migrate` again once that session \
         has ended"
    )]
    MigrationBlocked {
        /// How long the statement waited.
        waited: std::time::Duration,
        /// The sessions that held the lock, each with its pid, `application_name`, role, and
        /// query.
        held_by: String,
    },
    /// `migrate` connected as `role`, and `_sqlx_migrations` belongs to `owner`. The tables
    /// that `role` would create would not belong to the writer, and the grants that the writer's
    /// default privileges give would not reach them.
    #[error(
        "`migrate` runs as {role}, and _sqlx_migrations belongs to {owner}. Run it as {owner}, \
         or give every table to the writer with deploy/roles.sql first"
    )]
    MigrateAsAnotherRole {
        /// The role `migrate` connected as.
        role: String,
        /// The owner of `_sqlx_migrations`.
        owner: String,
    },
    /// Any other database error.
    #[error("database error")]
    Db(#[source] sqlx::Error),
}

impl From<sqlx::Error> for StoreError {
    fn from(err: sqlx::Error) -> Self {
        match err {
            sqlx::Error::RowNotFound => Self::NotFound,
            err => Self::Db(err),
        }
    }
}

impl From<MigrateError> for StoreError {
    fn from(err: MigrateError) -> Self {
        match err {
            MigrateError::Execute(err) | MigrateError::ExecuteMigration(err, _) => err.into(),
            err => Self::Version(err),
        }
    }
}

impl HasDisposition for StoreError {
    fn disposition(&self) -> Disposition {
        match self {
            Self::NotFound
            | Self::Overflow { .. }
            | Self::Missing { .. }
            | Self::StaleCommit { .. }
            | Self::IngestRunning
            | Self::MigrationBlocked { .. }
            | Self::MigrateAsAnotherRole { .. }
            | Self::Version(_) => Disposition::StopProcess,
            Self::PoolBusy => Disposition::Retry,
            Self::Db(err) => db_disposition(err),
        }
    }
}

fn db_disposition(err: &sqlx::Error) -> Disposition {
    match err {
        sqlx::Error::PoolTimedOut | sqlx::Error::Io(_) => Disposition::Retry,
        sqlx::Error::Database(db)
            if db
                .code()
                .is_some_and(|code| RETRY_SQLSTATES.contains(&code.as_ref())) =>
        {
            Disposition::Retry
        }
        _ => Disposition::StopProcess,
    }
}
