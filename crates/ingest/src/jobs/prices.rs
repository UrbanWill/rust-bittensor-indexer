//! The `prices` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError};
use bt_domain::{BlockRef, History, PRICES, Prices, Schedule, Timestamp};
use bt_store::{StoreError, insert_prices};
use sqlx::PgTransaction;
use std::time::Duration;

const TWO_DAYS: Duration = Duration::from_secs(2 * 24 * 60 * 60);

/// Every subnet's price and reserves at every block.
#[derive(Clone, Copy, Debug)]
pub struct PricesJob {
    history: History,
}

impl PricesJob {
    /// The job with the history that `jobs.prices.history` gives.
    pub fn new(history: History) -> Self {
        PricesJob { history }
    }
}

impl Default for PricesJob {
    fn default() -> Self {
        PricesJob::new(History::Window(TWO_DAYS))
    }
}

impl Job for PricesJob {
    const NAME: &'static str = PRICES.0;
    type Rows = Prices;

    fn schedule(&self) -> Schedule {
        PRICES.1
    }

    fn history(&self) -> History {
        self.history
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Prices, ChainError> {
        chain.prices(at).await
    }

    fn block_ts(rows: &Prices) -> Timestamp {
        rows.state.ts
    }

    async fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Prices]) -> Result<(), StoreError> {
        insert_prices(tx, batch).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::schedules;

    #[test]
    fn the_schedule_table_lists_the_job() {
        assert!(schedules().contains(&(PricesJob::NAME, PricesJob::default().schedule())));
    }
}
