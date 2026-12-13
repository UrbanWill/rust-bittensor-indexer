//! The gap check: finds the blocks of `prices` below its checkpoint that have no row.

use crate::{Job, PricesJob, RunnerError};
use bt_domain::{Disposition, HasDisposition, ToF64};
use bt_store::{Scanned, Store};
use std::time::Duration;
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

/// How often `ingest` checks `prices` for gaps.
pub const GAP_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

/// The first check looks at the whole history that retention keeps. Each later one looks only
/// at the blocks committed since the check before it, and `bt_gap_blocks` counts every missing
/// block found since the start, so the alert stays on until a restart after the repair.
pub(crate) async fn check_gaps(
    store: Store,
    every: Duration,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let worker = PricesJob::NAME;
    let mut ticks = interval(every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut scanned: Option<Scanned> = None;
    let mut found = 0_u64;
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        match token.run_until_cancelled(store.price_gaps(scanned)).await {
            None => break,
            Some(Ok(gaps)) => {
                scanned = gaps.scanned;
                found = found.saturating_add(gaps.missing);
                metrics::gauge!("bt_gap_blocks", "worker" => worker).set(found.to_f64());
                if let Some(first) = gaps.first_missing {
                    let before = first.prev().map_or(0, |n| n.get());
                    tracing::error!(
                        worker,
                        missing = gaps.missing,
                        first_missing = first.get(),
                        "blocks are missing below the checkpoint. To read them again, stop \
                         ingest and run `bt-indexer checkpoint set {worker} {before} --yes`"
                    );
                }
            }
            Some(Err(err)) if err.disposition() == Disposition::Retry => {
                tracing::warn!(worker, error = %err, "the gap check failed");
            }
            Some(Err(err)) => return Err(err.into()),
        }
    }

    Ok(())
}
