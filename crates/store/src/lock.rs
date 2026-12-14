use crate::{StoreError, connect_options};
use sqlx::{Connection, PgConnection};

const INGEST_LOCK_KEY: i64 = i64::from_be_bytes(*b"btingest");

/// The ingest lock of one database, held on a connection of its own until this is dropped.
pub struct IngestLock {
    _session: PgConnection,
}

impl IngestLock {
    /// Takes the lock on the database of `url` without waiting. `StoreError::IngestRunning`
    /// when another session holds it.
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
