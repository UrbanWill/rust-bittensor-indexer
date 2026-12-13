//! The `runtime_version` rows: the spec table, and the metadata of each spec a read has used.

use crate::column::{
    block_from_column, block_to_column, runtime_version, spec_from_column, spec_to_column,
};
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, SpecVersion, StoredRuntime};

impl Store {
    /// Stores each spec with its upgrade block, and no metadata. A spec that is already stored
    /// keeps its row, and a second spec at a stored `first_block` is an error.
    pub async fn insert_specs(
        &self,
        rows: &[(BlockNumber, SpecVersion)],
    ) -> Result<(), StoreError> {
        let mut specs = Vec::with_capacity(rows.len());
        let mut first_blocks = Vec::with_capacity(rows.len());
        for &(first_block, spec) in rows {
            specs.push(spec_to_column(runtime_version::SPEC_VERSION, spec)?);
            first_blocks.push(block_to_column(runtime_version::FIRST_BLOCK, first_block)?);
        }
        sqlx::query!(
            "INSERT INTO runtime_version (spec_version, first_block) \
             SELECT * FROM UNNEST($1::integer[], $2::integer[]) \
             ON CONFLICT (spec_version) DO NOTHING",
            &specs,
            &first_blocks,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Stores the metadata of a spec whose row has none. A row that holds metadata keeps it, and
    /// a spec with no row stores nothing.
    pub async fn save_metadata(
        &self,
        spec: SpecVersion,
        metadata: &[u8],
    ) -> Result<(), StoreError> {
        sqlx::query!(
            "UPDATE runtime_version SET metadata = $2, fetched_at = now() \
             WHERE spec_version = $1 AND metadata IS NULL",
            spec_to_column(runtime_version::SPEC_VERSION, spec)?,
            metadata,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Reads the stored metadata of `spec`, or `None` when none is stored.
    pub async fn metadata_of(&self, spec: SpecVersion) -> Result<Option<Vec<u8>>, StoreError> {
        let row = sqlx::query!(
            "SELECT metadata FROM runtime_version WHERE spec_version = $1",
            spec_to_column(runtime_version::SPEC_VERSION, spec)?,
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(row.and_then(|row| row.metadata))
    }

    /// Reads the highest spec below `spec` whose metadata is stored, with that metadata.
    pub async fn metadata_before(
        &self,
        spec: SpecVersion,
    ) -> Result<Option<(SpecVersion, Vec<u8>)>, StoreError> {
        let row = sqlx::query!(
            r#"SELECT spec_version, metadata AS "metadata!" FROM runtime_version
               WHERE spec_version < $1 AND metadata IS NOT NULL
               ORDER BY spec_version DESC LIMIT 1"#,
            spec_to_column(runtime_version::SPEC_VERSION, spec)?,
        )
        .fetch_optional(&self.pool)
        .await?;

        row.map(|row| {
            Ok((
                spec_from_column(runtime_version::SPEC_VERSION, row.spec_version)?,
                row.metadata,
            ))
        })
        .transpose()
    }

    /// Reads the spec table: every spec with its upgrade block, in block order.
    pub async fn specs(&self) -> Result<Vec<(BlockNumber, SpecVersion)>, StoreError> {
        let rows = sqlx::query!(
            "SELECT spec_version, first_block FROM runtime_version ORDER BY first_block"
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok((
                    block_from_column(runtime_version::FIRST_BLOCK, row.first_block)?,
                    spec_from_column(runtime_version::SPEC_VERSION, row.spec_version)?,
                ))
            })
            .collect()
    }

    /// Reads every spec whose metadata is stored, ordered by spec.
    pub async fn runtimes(&self) -> Result<Vec<StoredRuntime>, StoreError> {
        let rows = sqlx::query!(
            r#"SELECT spec_version, first_block, metadata AS "metadata!" FROM runtime_version
               WHERE metadata IS NOT NULL ORDER BY spec_version"#
        )
        .fetch_all(&self.pool)
        .await?;

        rows.into_iter()
            .map(|row| {
                Ok(StoredRuntime {
                    spec: spec_from_column(runtime_version::SPEC_VERSION, row.spec_version)?,
                    first_block: block_from_column(runtime_version::FIRST_BLOCK, row.first_block)?,
                    metadata: row.metadata,
                })
            })
            .collect()
    }
}
