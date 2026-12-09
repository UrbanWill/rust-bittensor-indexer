//! The `subnet_identity` rows, as `GET /v1/subnet-identities` serves them.

use crate::column::{block_from_column, fit};
use crate::identities::UPDATED_BLOCK;
use crate::{Store, StoreError};
use bt_domain::{BlockNumber, NetUid, SubnetIdentity};
use sqlx::PgExecutor;

const NETUID: &str = "subnet_identity.netuid";

/// Every row with its `updated_block`, sorted by netuid. `sync_identities` reads them in its own
/// transaction.
pub(crate) async fn read_identities<'e>(
    executor: impl PgExecutor<'e>,
) -> Result<Vec<(BlockNumber, SubnetIdentity)>, StoreError> {
    let rows = sqlx::query!(
        "SELECT netuid, name, description, url, github_repo, discord, contact, logo_url, \
             additional, updated_block \
         FROM subnet_identity ORDER BY netuid",
    )
    .fetch_all(executor)
    .await?;

    rows.into_iter()
        .map(|r| {
            let identity = SubnetIdentity {
                netuid: NetUid::new(fit(NETUID, r.netuid)?),
                name: r.name,
                github_repo: r.github_repo,
                contact: r.contact,
                url: r.url,
                discord: r.discord,
                description: r.description,
                logo_url: r.logo_url,
                additional: r.additional,
            };
            Ok((block_from_column(UPDATED_BLOCK, r.updated_block)?, identity))
        })
        .collect()
}

impl Store {
    /// Reads every `subnet_identity` row with its `updated_block`, sorted by netuid.
    pub async fn subnet_identities(
        &self,
    ) -> Result<Vec<(BlockNumber, SubnetIdentity)>, StoreError> {
        read_identities(&self.pool).await
    }
}
