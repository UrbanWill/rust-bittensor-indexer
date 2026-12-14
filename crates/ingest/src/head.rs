//! The head tracker, and the spec table it keeps current.

use crate::RunnerError;
use bt_chain::{BlockSource, Chain, ChainError, VersionTable};
use bt_domain::{BlockNumber, BlockRef, Disposition, HasDisposition, Head, ToF64};
use bt_store::Store;
use std::future::Future;
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{Instant, MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

/// How often the tracker asks the node for the finalized head (D19).
pub const HEAD_POLL_INTERVAL: Duration = Duration::from_secs(3);

pub(crate) async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
    table: Arc<RwLock<VersionTable>>,
    tx: watch::Sender<Option<BlockRef>>,
    every: Duration,
    give_up_after: Duration,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let poll = || poll_head(&chain, &store, &table, &tx);
    poll_until_cancelled(every, give_up_after, &token, poll).await
}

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
        if let RunnerError::Chain(ChainError::Cancelled(_)) = err {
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
    tx: &watch::Sender<Option<BlockRef>>,
) -> Result<(), RunnerError> {
    let at = chain.finalized_head().await?;
    let published = *tx.borrow();
    if published.is_some_and(|head| head.number >= at.number) {
        return Ok(());
    }
    let checked = match published {
        Some(head) => Some(head.number),
        None => store.chain_head().await?.map(|head| head.number),
    };
    learn_upgrades(chain, store, table, checked, at).await?;
    let (ts, _) = chain.timestamp(at).await?;
    let stored = Head {
        number: at.number,
        ts,
    };
    if store.upsert_chain_head(&stored).await? {
        metrics::gauge!("bt_chain_finalized_block").set(at.number.get());
        let chain_time = ts.0.timestamp_micros().to_f64() / 1e6;
        metrics::gauge!("bt_chain_finalized_timestamp_seconds").set(chain_time);
    } else {
        tracing::warn!(
            block = at.number.get(),
            "the node reports a finalized head below the one in chain_head, which keeps its head"
        );
    }
    // `send` returns an error when no receiver is alive. The head must still be published.
    tx.send_replace(Some(at));
    metrics::gauge!("bt_runtime_spec_version").set(at.spec.state.get());

    Ok(())
}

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
