//! The `identities` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, Identities, JobName, Keeps, Schedule, Start, Timestamp};
use bt_store::{StoreError, sync_identities};
use sqlx::PgTransaction;

/// The newest identity of every subnet that has one.
#[derive(Clone, Copy, Debug, Default)]
pub struct IdentitiesJob;

impl IdentitiesJob {
    /// The default of `jobs.identities.start`, and the only start a snapshot job takes.
    pub const DEFAULT_START: Start = Start::Head;
}

impl Job for IdentitiesJob {
    const NAME: &'static str = JobName::Identities.as_str();
    type Rows = Identities;

    fn schedule(&self) -> Schedule {
        JobName::Identities.schedule()
    }

    fn keeps(&self) -> Keeps {
        Keeps::Snapshot
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Identities, ChainError> {
        chain.identities(at).await
    }

    fn block(rows: &Identities) -> (BlockNumber, Timestamp) {
        (rows.state.at.number, rows.state.ts)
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

    #[test]
    fn the_job_is_named_after_its_job_name() {
        assert_eq!(JobName::of(IdentitiesJob::NAME), Some(JobName::Identities));
    }
}
