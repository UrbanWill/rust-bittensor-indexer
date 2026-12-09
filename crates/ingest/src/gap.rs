//! The gap check: counts the blocks missing below the `prices` checkpoint.

use crate::{Job, PricesJob, RunnerError};
use bt_domain::{Disposition, HasDisposition};
use bt_store::Store;
use std::time::Duration;
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

/// How often `ingest` checks `prices` for gaps.
pub const GAP_CHECK_INTERVAL: Duration = Duration::from_secs(60 * 60);

pub(crate) async fn check_gaps(
    store: Store,
    every: Duration,
    token: CancellationToken,
) -> Result<(), RunnerError> {
    let worker = PricesJob::NAME;
    let mut ticks = interval(every);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    while token.run_until_cancelled(ticks.tick()).await.is_some() {
        match token
            .run_until_cancelled(store.missing_price_blocks())
            .await
        {
            None => break,
            Some(Ok(missing)) => {
                metrics::gauge!("bt_gap_blocks", "worker" => worker).set(missing as f64);
                if missing > 0 {
                    tracing::error!(worker, missing, "blocks are missing below the checkpoint");
                }
            }
            Some(Err(err)) if err.disposition() == Disposition::Retry => {
                tracing::warn!(worker, %err, "the gap check failed");
            }
            Some(Err(err)) => return Err(err.into()),
        }
    }

    Ok(())
}
