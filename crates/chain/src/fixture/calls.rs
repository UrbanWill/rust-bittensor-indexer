//! What a test asks of a `FixtureSource` around its answers: a wait, a panic, a failure, and
//! counts of its calls.

use crate::ChainError;
use bt_domain::BlockNumber;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;
use subxt::rpcs::Error as RpcsError;

/// The wait, the panic, and the failure a test set, and the counters every call moves.
#[derive(Default)]
pub(super) struct Calls {
    pub(super) latency: Option<RangeInclusive<Duration>>,
    pub(super) panic_at: Option<BlockNumber>,
    pub(super) fail_at: Option<BlockNumber>,
    received: AtomicU64,
    in_flight: AtomicUsize,
    max_in_flight: AtomicUsize,
}

impl Calls {
    /// Starts one call about block `n`: counts it, waits its latency, and panics or fails if the
    /// test asked for that at `n`. The call is in flight until the guard is dropped, which also
    /// covers a caller that is aborted during the wait.
    #[expect(clippy::panic, reason = "`panic_at` asks for this panic")]
    pub(super) async fn begin(&self, n: BlockNumber) -> Result<InFlight<'_>, ChainError> {
        self.received.fetch_add(1, Ordering::Relaxed);
        let now = self.in_flight.fetch_add(1, Ordering::Relaxed) + 1;
        self.max_in_flight.fetch_max(now, Ordering::Relaxed);
        let call = InFlight(&self.in_flight);

        if let Some(latency) = &self.latency {
            tokio::time::sleep(latency_at(latency, n)).await;
        }
        if self.panic_at == Some(n) {
            panic!("the fixture source was told to panic at block {n}");
        }
        if self.fail_at == Some(n) {
            let lost = RpcsError::DisconnectedWillReconnect(format!(
                "the fixture source was told to fail at block {n}"
            ));
            let lost = subxt::Error::OtherRpcClientError(lost);
            return Err(ChainError::Disconnected(Box::new(lost)));
        }
        Ok(call)
    }

    pub(super) fn received(&self) -> u64 {
        self.received.load(Ordering::Relaxed)
    }

    pub(super) fn in_flight(&self) -> usize {
        self.in_flight.load(Ordering::Relaxed)
    }

    pub(super) fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::Relaxed)
    }
}

/// One call in flight, until dropped.
pub(super) struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

/// A time in `latency` that is fixed for a block and scattered across blocks, so a later block
/// often answers before an earlier one, and a rerun waits the same times.
fn latency_at(latency: &RangeInclusive<Duration>, n: BlockNumber) -> Duration {
    // Knuth's multiplicative hash spreads consecutive numbers over the whole `u32` range.
    let scattered = n.get().wrapping_mul(2_654_435_761);
    let share = f64::from(scattered) / f64::from(u32::MAX);
    let spread = latency.end().saturating_sub(*latency.start());

    *latency.start() + spread.mul_f64(share)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATENCY: RangeInclusive<Duration> =
        Duration::from_millis(20)..=Duration::from_millis(117);

    #[test]
    fn latency_stays_in_its_range_and_differs_between_blocks() {
        let waits: Vec<Duration> = (1..=200)
            .map(|n| latency_at(&LATENCY, BlockNumber::new(n)))
            .collect();

        assert!(waits.iter().all(|wait| LATENCY.contains(wait)), "{waits:?}");
        assert!(!waits.is_sorted(), "{waits:?}");
    }
}
