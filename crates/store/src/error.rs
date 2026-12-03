//! Errors from the database.

use bt_domain::Disposition;
use sqlx::migrate::MigrateError;

/// SQLSTATEs that mean the statement may succeed if tried again.
const RETRY_SQLSTATES: [&str; 6] = [
    "40001", // serialization failure
    "40P01", // deadlock
    "57014", // statement timeout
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
    /// The applied migrations differ from the ones this binary embeds.
    #[error("database migrations do not match this binary")]
    Version(#[source] MigrateError),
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
    /// A migration that failed to run is a database error. Every other failure is a version mismatch.
    fn from(err: MigrateError) -> Self {
        match err {
            MigrateError::Execute(err) | MigrateError::ExecuteMigration(err, _) => err.into(),
            err => Self::Version(err),
        }
    }
}

impl StoreError {
    /// What the runner does after this error. No wildcard arm, so a new variant breaks the build here.
    pub fn disposition(&self) -> Disposition {
        match self {
            Self::NotFound | Self::Overflow { .. } | Self::Version(_) => Disposition::StopProcess,
            Self::Db(err) => db_disposition(err),
        }
    }
}

/// `sqlx::Error` is `#[non_exhaustive]` and SQLSTATEs are strings, so this match needs a wildcard arm.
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
