//! The `identities` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockRef, History, IDENTITIES, Identities, Schedule, Timestamp};
use bt_store::{StoreError, sync_identities};
use sqlx::PgTransaction;

/// The newest identity of every subnet that has one.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentitiesJob;

impl Job for IdentitiesJob {
    const NAME: &'static str = IDENTITIES.0;
    type Rows = Identities;

    fn schedule(&self) -> Schedule {
        IDENTITIES.1
    }

    fn history(&self) -> History {
        History::Latest
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Identities, ChainError> {
        chain.identities(at).await
    }

    fn block_ts(rows: &Identities) -> Timestamp {
        rows.state.ts
    }

    async fn write(
        &self,
        tx: &mut PgTransaction<'_>,
        batch: &[Identities],
    ) -> Result<(), StoreError> {
        for identities in batch {
            let changes = sync_identities(tx, identities).await?;
            tracing::debug!(
                block = identities.state.at.number.get(),
                upserts = changes.upserts.len(),
                deletes = changes.deletes.len(),
                "synced the subnet identities"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::schedules;

    #[test]
    fn the_schedule_table_lists_the_job() {
        assert!(schedules().contains(&(IdentitiesJob::NAME, IdentitiesJob.schedule())));
    }
}
