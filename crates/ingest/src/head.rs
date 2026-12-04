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
use tokio_util::sync::CancellationToken;

/// How often the tracker asks the node for the finalized head (D19).
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Polls the finalized head every `POLL_INTERVAL` and publishes each new one, until `token` is
/// cancelled, which is `Ok`, or a call fails. A cancel wakes the tracker in its wait for the next
/// poll and in a call to the node or the database.
pub(crate) async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    tx: watch::Sender<Option<Head>>,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let mut ticks = interval(POLL_INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        let polled = poll_head(&chain, &store, &table, &tx);
        match token.run_until_cancelled(polled).await {
            Some(polled) => polled?,
            None => break,
        }
    }

    Ok(())
}

/// Reads the finalized head. When it is past the one `tx` holds, learns its specs into `table`,
/// records it in `chain_head`, and publishes it on `tx`, so `tx` never goes back. The tracker is
/// the only writer of `table`, and it adds a new spec before it publishes a head past the spec's
/// upgrade block.
async fn poll_head<S: BlockSource>(
    chain: &Chain<S>,
    store: &Store,
    table: &RwLock<VersionTable>,
    tx: &watch::Sender<Option<Head>>,
) -> Result<(), RunnerError> {
    let at = chain.finalized_head().await?;
    let published = *tx.borrow();
    if published.is_some_and(|head| head.number >= at.number) {
        return Ok(());
    }
    // The check runs from the table's last row, so it also covers the blocks since the last head.
    learn_specs(chain, store, table, at.number..=at.number).await?;
    let (ts, _) = chain.timestamp(at).await?;
    let head = Head {
        number: at.number,
        ts,
    };
    store.upsert_chain_head(&head).await?;
    // `send` returns an error when no receiver is alive. The head must still be published.
    tx.send_replace(Some(head));
    metrics::gauge!("bt_chain_finalized_block").set(head.number.get());

    Ok(())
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
