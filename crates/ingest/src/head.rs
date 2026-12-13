//! The head tracker, and the spec table it keeps current.

use crate::RunnerError;
use crate::error::stopped_by_cancel;
use bt_chain::{
    BlockSource, BoxError, Chain, EVENTS, FetchedMetadata, Item, MetadataStore, READS, Runtimes,
    VersionTable, changes, decode_metadata,
};
use bt_domain::{
    BlockNumber, BlockRef, BlockState, Disposition, HasDisposition, Head, SpecVersion, ToF64,
};
use bt_store::Store;
use futures::future::BoxFuture;
use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

/// How often the tracker asks the node for the finalized head (D19).
pub const HEAD_POLL_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    tx: watch::Sender<Option<BlockState>>,
    every: Duration,
    give_up_after: Duration,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let poll = || poll_head(&chain, &store, &table, &tx);
    poll_until_cancelled(every, give_up_after, &token, poll).await
}

/// Runs `poll` now and then once every `every`, until `token` is cancelled.
///
/// A poll is made again at the next tick whatever it returned, so a poll that fails with a
/// retryable error only logs a warning. Two failures end the polling with the poll's error: one
/// that is not retryable, and a retryable one once no poll has succeeded for `give_up_after`.
/// That time counts from the last poll that succeeded, or from the first tick when none has.
async fn poll_until_cancelled<F, Fut>(
    every: Duration,
    give_up_after: Duration,
    token: &CancellationToken,
    mut poll: F,
) -> Result<(), RunnerError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), RunnerError>>,
{
    let mut ticks = interval(every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut last_success = Instant::now();
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        let err = match token.run_until_cancelled(poll()).await {
            None => break,
            Some(Ok(())) => {
                last_success = Instant::now();
                continue;
            }
            Some(Err(err)) => err,
        };
        if stopped_by_cancel(&err, token) {
            break;
        }
        let failing_for = last_success.elapsed();
        if err.disposition() != Disposition::Retry || failing_for >= give_up_after {
            return Err(err);
        }
        tracing::warn!(
            error = %err,
            ?failing_for,
            "the head poll failed, and the next tick polls again"
        );
    }

    Ok(())
}

async fn poll_head<S: BlockSource>(
    chain: &Chain<S>,
    store: &Store,
    table: &RwLock<VersionTable>,
    tx: &watch::Sender<Option<BlockState>>,
) -> Result<(), RunnerError> {
    let at = chain.finalized_head().await?;
    let published = *tx.borrow();
    if published.is_some_and(|head| head.at.number >= at.number) {
        return Ok(());
    }
    // The spec table is complete through the last head this stored. A head is stored only after
    // its upgrades are, so a restart goes on from the stored one.
    let checked = match published {
        Some(head) => Some(head.at.number),
        None => store.chain_head().await?.map(|head| head.number),
    };
    learn_upgrades(chain, store, table, checked, at).await?;
    let head = chain.block_state(at).await?;
    let stored = Head {
        number: at.number,
        ts: head.ts,
    };
    if store.upsert_chain_head(&stored).await? {
        metrics::gauge!("bt_chain_finalized_block").set(at.number.get());
        let chain_time = head.ts.0.timestamp_micros().to_f64() / 1e6;
        metrics::gauge!("bt_chain_finalized_timestamp_seconds").set(chain_time);
    } else {
        tracing::warn!(
            block = at.number.get(),
            "the node reports a finalized head below the one in chain_head, which keeps its head"
        );
    }
    // `send` returns an error when no receiver is alive. The head must still be published.
    tx.send_replace(Some(head));
    metrics::gauge!("bt_runtime_spec_version").set(at.spec.state.get());

    Ok(())
}

/// Loads the spec table from `runtime_version`, which is the one spec table of a run, and
/// returns a metadata cache that reads a spec's stored metadata from it when a read first needs
/// the spec. Nothing is decoded here.
///
/// `fixtures/specs.csv` only completes the history below what the table holds. An empty table
/// takes every row of the file, so that a first start does not search the whole chain for its
/// upgrades. A table whose first row is one of the file's rows takes the rows it lacks, which
/// completes a database that an earlier version filled only with the specs its jobs read. Any
/// other table is left as it is. The file's rows carry no metadata.
pub async fn load_specs(store: &Store) -> Result<(VersionTable, Runtimes), RunnerError> {
    let seed: Vec<_> = VersionTable::seed()?.rows().collect();
    let stored = store.specs().await?;
    if stored.first().is_none_or(|first| seed.contains(first)) {
        store.insert_specs(&seed).await?;
    }
    let table = VersionTable::from_rows(store.specs().await?)?;

    Ok((table, Runtimes::from_stored(StoredInDb(store.clone()))))
}

/// The metadata that `runtime_version` stores.
struct StoredInDb(Store);

impl MetadataStore for StoredInDb {
    fn stored_metadata(
        &self,
        spec: SpecVersion,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, BoxError>> {
        Box::pin(async move { Ok(self.0.metadata_of(spec).await?) })
    }
}

/// Stores each upgrade at or below `head` that `table` lacks, and adds it to `table`. `checked`
/// is the last head this was called with. Holds no lock across a call.
async fn learn_upgrades<S: BlockSource>(
    chain: &Chain<S>,
    store: &Store,
    table: &RwLock<VersionTable>,
    checked: Option<BlockNumber>,
    head: BlockRef,
) -> Result<(), RunnerError> {
    let known = table.read().unwrap_or_else(PoisonError::into_inner).clone();
    for (first_block, spec) in chain.upgrades_to(&known, checked, head).await? {
        store.insert_specs(&[(first_block, spec)]).await?;
        let mut table = table.write().unwrap_or_else(PoisonError::into_inner);
        table.add(spec, first_block)?;
        tracing::info!(%spec, %first_block, "found a runtime upgrade");
    }
    Ok(())
}

/// Stores each metadata that a read fetched from the node, until `token` is cancelled or every
/// sender of `fetched` is gone. A write that fails with a retryable error logs a warning, and
/// the next run fetches that spec again. Any other error ends the task with it.
///
/// Each stored metadata is compared with the stored one of the spec below it, for the items
/// the jobs read and the events they decode. Each item whose shape changed logs a warning and
/// adds 1 to `bt_runtime_shape_changes_total`.
pub(crate) async fn store_fetched_metadata(
    mut fetched: mpsc::UnboundedReceiver<FetchedMetadata>,
    store: Store,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    metrics::counter!("bt_runtime_shape_changes_total").increment(0);
    while let Some(Some(runtime)) = token.run_until_cancelled(fetched.recv()).await {
        let spec = runtime.spec;
        match store.save_metadata(spec, &runtime.metadata).await {
            Ok(()) => {
                tracing::info!(%spec, "stored the metadata of a runtime");
                if let Err(err) = report_shape_changes(&store, &runtime).await {
                    tracing::warn!(%spec, error = %err, "the shapes of a runtime were not compared");
                }
            }
            Err(err) if err.disposition() == Disposition::Retry => {
                tracing::warn!(%spec, error = %err, "the metadata of a runtime was not stored");
            }
            Err(err) => return Err(err.into()),
        }
    }

    Ok(())
}

/// Compares `runtime` with the stored metadata of the spec below it, and reports each item
/// that changed. A spec with nothing stored below it has nothing to compare with.
async fn report_shape_changes(store: &Store, runtime: &FetchedMetadata) -> Result<(), RunnerError> {
    let spec = runtime.spec;
    let Some((previous, old)) = store.metadata_before(spec).await? else {
        return Ok(());
    };
    let (old, new) = match (decode_metadata(&old), decode_metadata(&runtime.metadata)) {
        (Ok(old), Ok(new)) => (old, new),
        (Err(e), _) | (_, Err(e)) => {
            tracing::warn!(%spec, %previous, error = %e, "a metadata did not decode, so no shapes were compared");
            return Ok(());
        }
    };
    let items: Vec<Item> = READS.iter().chain(EVENTS).copied().collect();
    let found = changes(&old, &new, &items);
    for (item, change) in &found {
        tracing::warn!(%spec, %previous, %item, %change, "an item the jobs read changed shape");
    }
    metrics::counter!("bt_runtime_shape_changes_total")
        .increment(u64::try_from(found.len()).unwrap_or(u64::MAX));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bt_chain::ChainError;
    use std::cell::Cell;

    const GIVE_UP_AFTER: Duration = Duration::from_secs(600);
    const HOUR: Duration = Duration::from_secs(3600);

    fn retryable() -> RunnerError {
        ChainError::BlockNotFound {
            method: "chain_getBlockHash",
            block: BlockNumber::new(7),
        }
        .into()
    }

    /// Polls with the tracker's interval. Poll `n`, from 1, returns `outcome(n)`. Returns the
    /// polls made, and how the polling ended within an hour, if it did.
    async fn polled(
        outcome: impl Fn(u32) -> Result<(), RunnerError>,
    ) -> (u32, Option<Result<(), RunnerError>>) {
        let token = CancellationToken::new();
        let polls = Cell::new(0);
        let poll = || {
            polls.set(polls.get() + 1);
            let outcome = outcome(polls.get());
            async move { outcome }
        };
        let polling = poll_until_cancelled(HEAD_POLL_INTERVAL, GIVE_UP_AFTER, &token, poll);
        let ended = tokio::time::timeout(HOUR, polling).await.ok();

        (polls.get(), ended)
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_poll_followed_by_a_success_keeps_the_tracker_running() {
        let fails_for_nine_minutes_of_every_ten = |poll: u32| match poll % 200 {
            0..180 => Err(retryable()),
            _ => Ok(()),
        };

        let (polls, ended) = polled(fails_for_nine_minutes_of_every_ten).await;

        assert!(ended.is_none(), "{ended:?}");
        assert!(polls >= 1200, "{polls} polls in an hour");
    }

    #[tokio::test(start_paused = true)]
    async fn polls_that_fail_for_the_time_bound_stop_the_tracker() {
        let started = Instant::now();

        let (polls, ended) = polled(|_| Err(retryable())).await;

        assert!(
            matches!(
                ended,
                Some(Err(RunnerError::Chain(ChainError::BlockNotFound { .. })))
            ),
            "{ended:?}"
        );
        assert_eq!(started.elapsed(), GIVE_UP_AFTER);
        assert_eq!(polls, 201);
    }

    #[tokio::test(start_paused = true)]
    async fn the_time_bound_counts_from_the_last_poll_that_succeeded() {
        let started = Instant::now();
        let succeeds_once_after_five_minutes = |poll: u32| match poll {
            101 => Ok(()),
            _ => Err(retryable()),
        };

        let (_, ended) = polled(succeeds_once_after_five_minutes).await;

        assert!(matches!(ended, Some(Err(_))), "{ended:?}");
        assert_eq!(started.elapsed(), Duration::from_secs(300) + GIVE_UP_AFTER);
    }

    #[tokio::test(start_paused = true)]
    async fn a_poll_error_that_is_not_retryable_stops_the_tracker_at_once() {
        let started = Instant::now();

        let (polls, ended) = polled(|_| Err(RunnerError::UpstreamClosed)).await;

        assert!(
            matches!(ended, Some(Err(RunnerError::UpstreamClosed))),
            "{ended:?}"
        );
        assert_eq!((polls, started.elapsed()), (1, Duration::ZERO));
    }
}
