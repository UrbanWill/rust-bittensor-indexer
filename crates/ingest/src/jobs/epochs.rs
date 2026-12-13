//! The `epochs` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, Epochs, JobName, Keeps, Schedule, Start, Timestamp};
use bt_store::{
    StoreError, insert_epoch_dividends, insert_subnet_epochs, refresh_stake_yields, upsert_subnets,
};
use sqlx::PgTransaction;
use std::time::Duration;

const WINDOW: Duration = Duration::from_secs(31 * 24 * 60 * 60);

/// Every subnet epoch with its nonzero dividends, the newest registration of each netuid, and
/// the sums behind the epoch APY of every stake.
#[derive(Clone, Copy, Debug, Default)]
pub struct EpochsJob;

impl EpochsJob {
    /// The default of `jobs.epochs.start`: the last 31 days.
    pub const DEFAULT_START: Start = Start::Window(WINDOW);
}

impl Job for EpochsJob {
    const NAME: &'static str = JobName::Epochs.as_str();
    type Rows = Epochs;
    const HISTORY_TABLES: &'static [&'static str] = &["epoch_dividend", "subnet_epoch"];

    fn schedule(&self) -> Schedule {
        JobName::Epochs.schedule()
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Epochs, ChainError> {
        chain.epochs(at).await
    }

    fn block(rows: &Epochs) -> (BlockNumber, Timestamp) {
        (rows.state.at.number, rows.state.ts)
    }

    async fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Epochs]) -> Result<(), StoreError> {
        insert_subnet_epochs(tx, batch).await?;
        insert_epoch_dividends(tx, batch).await?;
        upsert_subnets(tx, batch).await?;
        refresh_stake_yields(tx).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_named_after_its_job_name() {
        assert_eq!(JobName::of(EpochsJob::NAME), Some(JobName::Epochs));
    }
}
