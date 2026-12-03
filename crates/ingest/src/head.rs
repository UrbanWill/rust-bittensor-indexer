//! The head tracker.

use crate::RunnerError;
use bt_chain::{BlockSource, Chain};
use bt_domain::Head;
use bt_store::Store;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::watch;
use tokio::time::{MissedTickBehavior, interval};

/// How often the tracker asks the node for the finalized head (D19).
const POLL_INTERVAL: Duration = Duration::from_secs(3);

/// Polls the finalized head, records each new one in `chain_head`, and publishes it on `tx`.
/// Never publishes a block at or below the one `tx` already holds. Runs until a call fails.
pub async fn track_head<S: BlockSource>(
    chain: Arc<Chain<S>>,
    store: Store,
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
