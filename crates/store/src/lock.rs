//! The session lock that keeps a database to one `ingest` process.

use crate::{StoreError, connect_options};
use sqlx::{Connection, PgConnection};

/// The key of the advisory lock an `ingest` process holds on its database, the bytes of
/// `btingest`. PostgreSQL scopes an advisory key to one database.
const INGEST_LOCK_KEY: i64 = i64::from_be_bytes(*b"btingest");

/// The ingest lock of one database, held until this value is dropped.
///
/// It is a session lock on a connection of its own. A pool closes and reopens its connections,
/// and a session lock ends with its connection, so a pooled connection cannot hold it. The
/// server frees the lock when the connection ends, which covers a process that crashes.
pub struct IngestLock {
    _session: PgConnection,
}

impl IngestLock {
    /// Takes the lock on the database of `url`, on a session whose `application_name` is
    /// `application_name`. `StoreError::IngestRunning` when another session holds it. It never
    /// waits for the lock.
    pub async fn acquire(url: &str, application_name: &str) -> Result<IngestLock, StoreError> {
        let mut session =
            PgConnection::connect_with(&connect_options(url, application_name)?).await?;
        let taken = sqlx::query_scalar!(
            r#"SELECT pg_try_advisory_lock($1) AS "taken!""#,
            INGEST_LOCK_KEY
        )
        .fetch_one(&mut session)
        .await?;
        if !taken {
            let _ = session.close().await;
            return Err(StoreError::IngestRunning);
        }

        Ok(IngestLock { _session: session })
    }
}
