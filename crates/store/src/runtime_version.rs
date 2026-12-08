//! The `runtime_version` rows.

use crate::column::{block_from_column, block_to_column, spec_from_column, spec_to_column};
use crate::{Store, StoreError};
use bt_domain::NewRuntime;

const SPEC_VERSION: &str = "runtime_version.spec_version";
const FIRST_BLOCK: &str = "runtime_version.first_block";

impl Store {
    /// Stores a runtime the chain found. A spec that is already stored keeps its row, and a second
    /// spec at a stored `first_block` is an error.
    pub async fn insert_runtime(&self, rt: &NewRuntime) -> Result<(), StoreError> {
        sqlx::query!(
            "INSERT INTO runtime_version (spec_version, first_block, metadata) VALUES ($1, $2, $3) \
             ON CONFLICT (spec_version) DO NOTHING",
            spec_to_column(SPEC_VERSION, rt.spec)?,
            block_to_column(FIRST_BLOCK, rt.first_block)?,
            rt.metadata,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Reads every stored runtime, ordered by spec.
    pub async fn runtimes(&self) -> Result<Vec<NewRuntime>, StoreError> {
        let rows = sqlx::query!(
            "SELECT spec_version, first_block, metadata FROM runtime_version ORDER BY spec_version"
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(NewRuntime {
                    spec: spec_from_column(SPEC_VERSION, row.spec_version)?,
                    first_block: block_from_column(FIRST_BLOCK, row.first_block)?,
                    metadata: row.metadata,
                })
            })
            .collect()
    }
}
