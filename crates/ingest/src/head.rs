//! The head tracker, and the spec table it keeps current.

use crate::RunnerError;
use bt_chain::{BlockSource, Chain, Runtimes, VersionTable};
use bt_domain::{BlockNumber, Head, SpecVersion};
use bt_store::Store;
use std::ops::RangeInclusive;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};

/// How often the tracker asks the node for the finalized head (D19).
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Polls the finalized head, learns its specs into `table`, records it in `chain_head`, and
/// publishes it on `tx`. Never publishes a block at or below the one `tx` already holds. Runs
/// until a call fails. It is the only writer of `table`, and it adds a new spec before it
/// publishes a head past the spec's upgrade block.
pub async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    tx: watch::Sender<Option<Head>>,
) -> Result<(), RunnerError> {
    let mut ticks = interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        ticks.tick().await;
        let at = chain.finalized_head().await?;
        let published = *tx.borrow();
        if published.is_some_and(|head| head.number >= at.number) {
            continue;
        }
        // The check runs from the table's last row, so it also covers the blocks since the last head.
        learn_specs(&chain, &store, &table, at.number..=at.number).await?;
        let (ts, _) = chain.timestamp(at).await?;
        let head = Head {
            number: at.number,
            ts,
        };
        store.upsert_chain_head(&head).await?;
        // `send` returns an error when no receiver is alive. The head must still be published.
        tx.send_replace(Some(head));
    }
}

/// Loads what earlier runs stored in `runtime_version`: the metadata cache, and the spec table,
/// which is `fixtures/specs.csv` with each stored spec that the file lacks.
pub async fn load_specs(store: &Store) -> Result<(VersionTable, Runtimes), RunnerError> {
    let stored = store.runtimes().await?;
    let mut table = VersionTable::seed()?;
    for rt in &stored {
        if !holds(&table, rt.spec) {
            table.add(rt.spec, rt.first_block)?;
        }
    }
    Ok((table, Runtimes::load(stored)?))
}

/// Learns the specs that a read of `range` needs, stores each runtime that `chain` had no
/// metadata for, and adds each spec that `table` lacks. Holds no lock across a call.
pub async fn learn_specs<S: BlockSource>(
    chain: &Chain<S>,
    store: &Store,
    table: &RwLock<VersionTable>,
    range: RangeInclusive<BlockNumber>,
) -> Result<(), RunnerError> {
    let known = table.read().unwrap_or_else(PoisonError::into_inner).clone();
    for rt in chain.learn_specs(&known, range).await? {
        store.insert_runtime(&rt).await?;
        if !holds(&known, rt.spec) {
            let mut table = table.write().unwrap_or_else(PoisonError::into_inner);
            table.add(rt.spec, rt.first_block)?;
        }
    }
    Ok(())
}

fn holds(table: &VersionTable, spec: SpecVersion) -> bool {
    table.rows().any(|(_, row)| row == spec)
}
