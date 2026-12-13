//! The `prices` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockNumber, BlockRef, JobName, Keeps, Prices, Schedule, Start, Timestamp};
use bt_store::{StoreError, insert_prices};
use sqlx::PgTransaction;
use std::time::Duration;

const TWO_DAYS: Duration = Duration::from_secs(2 * 24 * 60 * 60);

/// Every subnet's price and reserves at every block.
#[derive(Clone, Copy, Debug, Default)]
pub struct PricesJob;

impl PricesJob {
    /// The default of `jobs.prices.start`: the last 2 days.
    pub const DEFAULT_START: Start = Start::Window(TWO_DAYS);
}

impl Job for PricesJob {
    const NAME: &'static str = JobName::Prices.as_str();
    type Rows = Prices;
    const HISTORY_TABLES: &'static [&'static str] = &["subnet_price"];

    fn schedule(&self) -> Schedule {
        JobName::Prices.schedule()
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Prices, ChainError> {
        chain.prices(at).await
    }

    fn block(rows: &Prices) -> (BlockNumber, Timestamp) {
        (rows.state.at.number, rows.state.ts)
    }

    async fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Prices]) -> Result<(), StoreError> {
        insert_prices(tx, batch).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_named_after_its_job_name() {
        assert_eq!(JobName::of(PricesJob::NAME), Some(JobName::Prices));
    }
}
