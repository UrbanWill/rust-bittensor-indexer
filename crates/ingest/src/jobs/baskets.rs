//! The `baskets` job.

use crate::Job;
use bt_chain::{BlockSource, Chain, ChainError, VersionTable};
use bt_domain::{
    Baskets, BlockNumber, BlockRef, JobName, Keeps, Schedule, SpecVersion, Start, Timestamp,
};
use bt_store::{StoreError, insert_basket_snapshots};
use sqlx::PgTransaction;
use std::num::NonZeroUsize;
use std::time::Duration;

const WINDOW: Duration = Duration::from_secs(31 * 24 * 60 * 60);

/// The first spec that declares `BetaBasketRuntimeApi`. Every later spec declares it too.
const FIRST_BASKET_SPEC: SpecVersion = SpecVersion::new(441);

/// Every validator basket and its rate at each block whose number is a multiple of 500.
#[derive(Clone, Copy, Debug, Default)]
pub struct BasketsJob;

impl BasketsJob {
    /// The default of `jobs.baskets.concurrency`. One snapshot is one
    /// `get_all_validator_baskets` call, and a node that runs many of them at once slows every
    /// call it serves.
    pub const DEFAULT_CONCURRENCY: NonZeroUsize = NonZeroUsize::new(2).unwrap();

    /// The default of `jobs.baskets.start`: the last 31 days.
    pub const DEFAULT_START: Start = Start::Window(WINDOW);
}

impl Job for BasketsJob {
    const NAME: &'static str = JobName::Baskets.as_str();
    type Rows = Baskets;
    const HISTORY_TABLES: &'static [&'static str] = &["basket_snapshot"];

    fn schedule(&self) -> Schedule {
        JobName::Baskets.schedule()
    }

    fn keeps(&self) -> Keeps {
        Keeps::History
    }

    async fn read<S: BlockSource>(
        &self,
        chain: &Chain<S>,
        at: BlockRef,
    ) -> Result<Baskets, ChainError> {
        chain.baskets(at).await
    }

    fn block(rows: &Baskets) -> (BlockNumber, Timestamp) {
        (rows.state.at.number, rows.state.ts)
    }

    async fn write(&self, tx: &mut PgTransaction<'_>, batch: &[Baskets]) -> Result<(), StoreError> {
        insert_basket_snapshots(tx, batch).await
    }
}

/// The first block that the first spec declaring `BetaBasketRuntimeApi` executes: its upgrade
/// block plus one. At the upgrade block itself the spec before it executes, and that spec does
/// not declare `BasketRate`. `None` when `table` holds no such spec.
pub fn basket_floor(table: &VersionTable) -> Option<BlockNumber> {
    table
        .rows()
        .find(|&(_, spec)| spec >= FIRST_BASKET_SPEC)
        .and_then(|(first_block, _)| first_block.next())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_is_named_after_its_job_name() {
        assert_eq!(JobName::of(BasketsJob::NAME), Some(JobName::Baskets));
    }

    #[test]
    fn the_floor_is_the_block_after_spec_441_upgrades_the_chain() {
        let table = VersionTable::seed().unwrap();

        let floor = basket_floor(&table).unwrap();

        assert_eq!(floor, BlockNumber::new(8_765_684));
        let spec = table.spec_at(floor).unwrap();
        assert_eq!(spec.executed_by, FIRST_BASKET_SPEC);
        let at_upgrade = table.spec_at(BlockNumber::new(8_765_683)).unwrap();
        assert_eq!(at_upgrade.executed_by, SpecVersion::new(440));
    }

    #[test]
    fn the_floor_follows_the_first_spec_at_or_above_441() {
        let skips = VersionTable::parse("spec,first_block\n440,10\n442,20\n443,30\n").unwrap();
        let before = VersionTable::parse("spec,first_block\n439,10\n440,20\n").unwrap();

        assert_eq!(basket_floor(&skips), Some(BlockNumber::new(21)));
        assert_eq!(basket_floor(&before), None);
    }
}
