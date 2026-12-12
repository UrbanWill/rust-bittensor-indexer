//! The head tracker, and the spec table it keeps current.

use crate::RunnerError;
use crate::error::stopped_by_cancel;
use bt_chain::{BlockSource, Chain, Runtimes, VersionTable};
use bt_domain::{BlockNumber, BlockState, Disposition, HasDisposition, Head};
use bt_store::Store;
use std::future::Future;
use std::ops::RangeInclusive;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

/// How often the tracker asks the node for the finalized head (D19).
const POLL_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    tx: watch::Sender<Option<BlockState>>,
    give_up_after: Duration,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let poll = || poll_head(&chain, &store, &table, &tx);
    poll_until_cancelled(POLL_INTERVAL, give_up_after, &token, poll).await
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
    learn_specs(chain, store, table, at.number..=at.number).await?;
    let head = chain.block_state(at).await?;
    let stored = Head {
        number: at.number,
        ts: head.ts,
    };
    store.upsert_chain_head(&stored).await?;
    // `send` returns an error when no receiver is alive. The head must still be published.
    tx.send_replace(Some(head));
    metrics::gauge!("bt_chain_finalized_block").set(at.number.get());

    Ok(())
}

/// Loads what earlier runs stored in `runtime_version`: the metadata cache, and the spec table,
/// which is `fixtures/specs.csv` with each stored spec that the file lacks.
pub async fn load_specs(store: &Store) -> Result<(VersionTable, Runtimes), RunnerError> {
    let stored = store.runtimes().await?;
    let mut table = VersionTable::seed()?;
    for rt in &stored {
        if !table.contains(rt.spec) {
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
        if !known.contains(rt.spec) {
            let mut table = table.write().unwrap_or_else(PoisonError::into_inner);
            table.add(rt.spec, rt.first_block)?;
        }
    }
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
        ChainError::BlockNotFound(BlockNumber::new(7)).into()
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
        let polling = poll_until_cancelled(POLL_INTERVAL, GIVE_UP_AFTER, &token, poll);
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
                Some(Err(RunnerError::Chain(ChainError::BlockNotFound(_))))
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
