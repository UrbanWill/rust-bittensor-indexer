//! Reads Bittensor chain data from an archive node.

use bt_domain::{
    BlockNumber, BlockRef, BlockState, Disposition, HasDisposition, SpecVersion, Timestamp,
};
use std::future::Future;
use std::num::NonZeroU32;
use std::sync::Arc;
use tokio::time::{self, Instant};
use tokio_util::sync::CancellationToken;

mod config;
mod decode;
mod diff;
mod error;
mod events;
mod fixture;
mod items;
mod jobs;
mod paging;
mod rate;
mod retry;
mod runtime_api;
mod runtimes;
mod source;
mod upgrades;
mod versions;
pub use config::Subtensor;
pub use diff::{Change, changes};
pub use error::{ChainError, DecodeError, DecodeKind};
pub use events::{StakeAdded, stake_added_at};
pub use fixture::{Fixture, FixtureError, FixtureSource, Recorder};
pub use items::{EVENTS, Item, READS, declares};
pub use jobs::prices::price_source;
pub use rate::{RpcLimits, TokenBucket};
pub use retry::{RetryPolicy, retry_with_backoff};
pub use runtimes::{Decodes, Runtimes, decode_metadata};
pub use source::{
    BlockSource, ConnectError, RuntimeCall, StoragePage, StorageQuery, SubxtSource, connect,
};
pub use versions::{SpecsError, VersionTable};

/// The `worker` label of a chain that `Chain::for_worker` has not named, which the subcommands
/// that make a few calls and exit use.
const UNNAMED_WORKER: &str = "cli";

/// Reads and decodes chain data from a `BlockSource`.
pub struct Chain<S: BlockSource> {
    source: Arc<S>,
    runtimes: Runtimes,
    limits: RpcLimits,
    token: CancellationToken,
    page: NonZeroU32,
    /// Who makes the calls, the `worker` label of the node call metrics.
    worker: &'static str,
}

impl<S: BlockSource> Chain<S> {
    /// Reads through `source` under `limits`, with an empty metadata cache. A cancel of `token`
    /// ends the wait between two attempts of a call, and the call returns its last error.
    ///
    /// Its calls carry the `worker` label `cli` until `for_worker` names the caller.
    pub fn new(source: S, limits: RpcLimits, token: CancellationToken) -> Self {
        Self {
            source: Arc::new(source),
            runtimes: Runtimes::default(),
            limits,
            token,
            page: paging::PAGE,
            worker: UNNAMED_WORKER,
        }
    }

    /// A chain whose calls carry the `worker` label `worker`, a job's name or `head`. It shares
    /// this chain's source, metadata cache, limits, and token.
    pub fn for_worker(&self, worker: &'static str) -> Chain<S> {
        Chain {
            source: Arc::clone(&self.source),
            runtimes: self.runtimes.clone(),
            limits: self.limits.clone(),
            token: self.token.clone(),
            page: self.page,
            worker,
        }
    }

    /// Reads with `runtimes` as the metadata cache, such as the one `Runtimes::load` fills from
    /// the stored runtimes.
    pub fn with_runtimes(self, runtimes: Runtimes) -> Self {
        Self { runtimes, ..self }
    }

    /// Reads `page` keys per request instead of 1,000, in every paged read and in each keyed read
    /// of `validator_inputs`. The node rejects a page above 1,000, so this is for tests that need
    /// a read to cross several pages of a small fixture.
    pub fn with_page_size(self, page: NonZeroU32) -> Self {
        Self { page, ..self }
    }

    /// Returns the source.
    pub fn source(&self) -> &S {
        &self.source
    }

    /// Runs one node call under the limits. `request` builds a new future for each attempt.
    ///
    /// An attempt takes a permit, then a rate token, and then runs for at most `limits.timeout`.
    /// An attempt that fails with a retryable error is made again as `limits.retry` says, and
    /// holds neither a permit nor a token while it waits for its next turn.
    ///
    /// Each attempt counts in the `bt_rpc_*` metrics under this chain's `worker`.
    #[tracing::instrument(level = "debug", name = "rpc", skip_all, fields(method = method))]
    async fn call<T, Fut>(
        &self,
        method: &'static str,
        block: BlockNumber,
        mut request: impl FnMut() -> Fut,
    ) -> Result<T, ChainError>
    where
        Fut: Future<Output = Result<T, ChainError>>,
    {
        let worker = self.worker;
        retry_with_backoff(&self.limits.retry, &self.token, || {
            let attempt = request();
            async move {
                let _permit = self
                    .limits
                    .admit(worker)
                    .await
                    .map_err(|_closed| ChainError::other("the node call permits are closed"))?;

                // The timeout starts here, so a cap far below demand makes calls wait and not
                // fail.
                let _in_flight = InFlight::start(worker);
                let started = Instant::now();
                let result = match time::timeout(self.limits.timeout, attempt).await {
                    Ok(result) => result,
                    Err(_elapsed) => Err(ChainError::Timeout {
                        method,
                        block,
                        after: self.limits.timeout,
                    }),
                };
                metrics::histogram!("bt_rpc_request_seconds", "worker" => worker, "method" => method)
                    .record(started.elapsed());
                metrics::counter!(
                    "bt_rpc_requests_total",
                    "worker" => worker,
                    "method" => method,
                    "outcome" => outcome(&result),
                )
                .increment(1);
                if let Err(ChainError::Disconnected(_)) = &result {
                    metrics::counter!("bt_rpc_disconnects_total").increment(1);
                }
                result
            }
        })
        .await
    }

    /// Returns block `n` with both of its specs.
    pub async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        self.call("chain_getBlockHash", n, || self.source.block_ref(n))
            .await
    }

    /// Returns the finalized head with both of its specs.
    pub async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        self.call("chain_getFinalizedHead", BlockNumber::new(0), || {
            self.source.finalized_head()
        })
        .await
    }

    async fn code_hash(&self, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        self.call("state_getStorageHash", n, || self.source.code_hash(n))
            .await
    }

    /// Returns the spec that the state of block `n` reports.
    pub async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        self.call("state_getRuntimeVersion", n, || self.source.spec(n))
            .await
    }

    /// Reads raw storage at `at`.
    pub async fn storage(&self, at: BlockRef, q: StorageQuery) -> Result<StoragePage, ChainError> {
        let method = match q {
            StorageQuery::Keys(_) => "state_queryStorageAt",
            StorageQuery::Prefix { .. } => "state_getKeysPaged",
        };
        self.call(method, at.number, || self.source.storage(at, q.clone()))
            .await
    }

    /// Calls a runtime API at `at` and returns the raw SCALE result.
    pub async fn runtime_api(
        &self,
        at: BlockRef,
        call: RuntimeCall,
    ) -> Result<Vec<u8>, ChainError> {
        self.call("state_call", at.number, || {
            self.source.runtime_api(at, call.clone())
        })
        .await
    }

    /// Reads `Timestamp.Now` at `at`, with the spec whose metadata decoded it.
    pub async fn timestamp(&self, at: BlockRef) -> Result<(Timestamp, SpecVersion), ChainError> {
        let (spec, md) = self.metadata(at, Decodes::Storage).await?;
        let key = decode::timestamp_key(&md, at)?;
        let page = self.storage(at, StorageQuery::Keys(vec![key])).await?;
        let ts = decode::decode_timestamp(&md, at, &mut page.values())?;
        Ok((ts, spec))
    }

    /// Reads the state every job records for `at`.
    pub async fn block_state(&self, at: BlockRef) -> Result<BlockState, ChainError> {
        let (ts, _) = self.timestamp(at).await?;
        Ok(BlockState { at, ts })
    }
}

/// One node call in progress, counted in `bt_rpc_in_flight` until it is dropped, which also
/// covers a call whose task was aborted.
struct InFlight(&'static str);

impl InFlight {
    fn start(worker: &'static str) -> InFlight {
        metrics::gauge!("bt_rpc_in_flight", "worker" => worker).increment(1);
        InFlight(worker)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        metrics::gauge!("bt_rpc_in_flight", "worker" => self.0).decrement(1);
    }
}

/// The `outcome` label of an attempt: `ok`, `timeout`, `retry` for another error the call
/// retries, or `error`.
fn outcome<T>(result: &Result<T, ChainError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(ChainError::Timeout { .. }) => "timeout",
        Err(err) if err.disposition() == Disposition::Retry => "retry",
        Err(_) => "error",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metrics_util::CompositeKey;
    use metrics_util::debugging::{DebugValue, DebuggingRecorder};
    use std::ops::RangeInclusive;
    use std::time::Duration;
    use tokio::sync::Semaphore;
    use tokio::task::JoinSet;

    const HOUR: Duration = Duration::from_secs(3600);

    fn blocks(numbers: RangeInclusive<u32>) -> RangeInclusive<BlockNumber> {
        BlockNumber::new(*numbers.start())..=BlockNumber::new(*numbers.end())
    }

    fn chain(source: FixtureSource, limits: RpcLimits) -> Arc<Chain<FixtureSource>> {
        Arc::new(Chain::new(source, limits, CancellationToken::new()))
    }

    /// Asks `chain` for each block of `numbers` at the same time, and returns for each call its
    /// result and when it ended.
    async fn all_at_once(
        chain: &Arc<Chain<FixtureSource>>,
        numbers: RangeInclusive<u32>,
    ) -> Vec<(Result<BlockRef, ChainError>, Instant)> {
        let mut calls = JoinSet::new();
        for n in numbers.map(BlockNumber::new) {
            let chain = Arc::clone(chain);
            calls.spawn(async move { (chain.block_ref(n).await, Instant::now()) });
        }
        calls.join_all().await
    }

    #[tokio::test(start_paused = true)]
    async fn retry_permits_cap_the_calls_in_flight() {
        let call_time = Duration::from_millis(200);
        let source = FixtureSource::synthetic(blocks(1..=64)).with_latency(call_time..=call_time);
        let limits = RpcLimits::default();
        let chain = chain(source, limits.clone());

        let calls = all_at_once(&chain, 1..=64).await;

        assert!(calls.iter().all(|(result, _)| result.is_ok()));
        // The rate cap alone would let 24 of these calls overlap.
        assert_eq!(chain.source().max_in_flight(), 16);
        assert_eq!(limits.permits.available_permits(), 16);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_wait_for_a_token_is_outside_rpc_timeout() {
        let limits = RpcLimits {
            rate: Arc::new(TokenBucket::new(NonZeroU32::MIN)),
            timeout: Duration::from_secs(2),
            ..RpcLimits::default()
        };
        let chain = chain(FixtureSource::synthetic(blocks(1..=8)), limits);
        let started = Instant::now();

        let calls = all_at_once(&chain, 1..=8).await;

        let failed: Vec<_> = calls.iter().filter_map(|(r, _)| r.as_ref().err()).collect();
        assert!(failed.is_empty(), "{failed:?}");
        assert_eq!(chain.source().calls(), 8);
        // At one call a second the eighth call waits 7 s for its token, past the timeout of 2 s.
        assert_eq!(started.elapsed(), Duration::from_secs(7));
    }

    #[tokio::test(start_paused = true)]
    async fn retry_hung_call_times_out_and_returns_its_permit() {
        let block = BlockNumber::new(4_920_350);
        let source = FixtureSource::synthetic(block..=block).with_latency(HOUR..=HOUR);
        let limits = RpcLimits::default();
        let chain = chain(source, limits.clone());

        let err = chain.block_ref(block).await.unwrap_err();

        assert!(matches!(err, ChainError::Timeout { .. }), "{err:?}");
        assert_eq!(
            err.to_string(),
            "chain_getBlockHash at block 4920350 timed out after 90s"
        );
        assert_eq!(chain.source().calls(), 8);
        assert_eq!(chain.source().in_flight(), 0);
        assert_eq!(limits.permits.available_permits(), 16);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_aborted_call_returns_its_permit() {
        let source = FixtureSource::synthetic(blocks(1..=1)).with_latency(HOUR..=HOUR);
        let limits = RpcLimits::default();
        let chain = chain(source, limits.clone());
        let reader = Arc::clone(&chain);
        let call = tokio::spawn(async move { reader.block_ref(BlockNumber::new(1)).await });
        while chain.source().in_flight() == 0 {
            tokio::task::yield_now().await;
        }
        let free_during_the_call = limits.permits.available_permits();

        call.abort();
        let aborted = call.await;

        assert_eq!(free_during_the_call, 15);
        assert!(aborted.is_err_and(|err| err.is_cancelled()));
        assert_eq!(limits.permits.available_permits(), 16);
    }

    #[tokio::test(start_paused = true)]
    async fn retry_wait_between_attempts_holds_no_permit() {
        let source = FixtureSource::synthetic(blocks(1..=2)).fail_at(BlockNumber::new(1));
        let limits = RpcLimits {
            permits: Arc::new(Semaphore::new(1)),
            retry: RetryPolicy {
                first: HOUR,
                max: HOUR,
                ..RetryPolicy::default()
            },
            ..RpcLimits::default()
        };
        let chain = chain(source, limits);
        let reader = Arc::clone(&chain);
        let failing = tokio::spawn(async move { reader.block_ref(BlockNumber::new(1)).await });
        while chain.source().calls() == 0 {
            tokio::task::yield_now().await;
        }
        let started = Instant::now();

        let other = chain.block_ref(BlockNumber::new(2)).await;

        assert!(other.is_ok(), "{other:?}");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the call waited {:?} for the one permit",
            started.elapsed()
        );
        assert!(!failing.is_finished());
    }

    #[tokio::test(start_paused = true)]
    async fn retry_calls_that_waited_for_a_permit_start_no_closer_than_the_cap() {
        let limits = RpcLimits {
            rate: Arc::new(TokenBucket::new(NonZeroU32::new(10).unwrap())),
            permits: Arc::new(Semaphore::new(2)),
            ..RpcLimits::default()
        };
        let apart = Duration::from_millis(100);
        let slow_call = Duration::from_secs(3);
        let slow = FixtureSource::synthetic(blocks(1..=2)).with_latency(slow_call..=slow_call);
        let slow = chain(slow, limits.clone());
        let fast = chain(FixtureSource::synthetic(blocks(1..=10)), limits);

        let holders = Arc::clone(&slow);
        let both_permits = tokio::spawn(async move { all_at_once(&holders, 1..=2).await });
        time::sleep(2 * apart).await;
        let in_flight_before = slow.source().in_flight();
        let queued = all_at_once(&fast, 1..=10).await;
        both_permits.await.unwrap();

        assert_eq!(in_flight_before, 2);
        // A call of `fast` returns at once, so it ended when it started.
        let mut started: Vec<Instant> = queued.iter().map(|(_, ended)| *ended).collect();
        started.sort();
        let gaps: Vec<Duration> = started.windows(2).map(|pair| pair[1] - pair[0]).collect();
        assert!(gaps.iter().all(|gap| *gap >= apart), "{gaps:?}");
    }

    /// What a `DebuggingRecorder` snapshot holds for each metric.
    type Recorded = [(
        CompositeKey,
        Option<metrics::Unit>,
        Option<metrics::SharedString>,
        DebugValue,
    )];

    /// The value of the metric `name` with exactly the labels `labels`.
    fn recorded<'a>(
        metrics: &'a Recorded,
        name: &str,
        labels: &[(&str, &str)],
    ) -> Option<&'a DebugValue> {
        let mut wanted = labels.to_vec();
        wanted.sort();
        metrics.iter().find_map(|(key, _, _, value)| {
            let key = key.key();
            let mut held: Vec<_> = key.labels().map(|l| (l.key(), l.value())).collect();
            held.sort();
            (key.name() == name && held == wanted).then_some(value)
        })
    }

    #[tokio::test(start_paused = true)]
    async fn permit_wait_counts_the_wait_for_a_rate_token() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _local = metrics::set_default_local_recorder(&recorder);
        let limits = RpcLimits {
            rate: Arc::new(TokenBucket::new(NonZeroU32::MIN)),
            ..RpcLimits::default()
        };
        let chain = Chain::new(
            FixtureSource::synthetic(blocks(1..=2)),
            limits,
            CancellationToken::new(),
        )
        .for_worker("prices");

        chain.block_ref(BlockNumber::new(1)).await.unwrap();
        chain.block_ref(BlockNumber::new(2)).await.unwrap();

        let snapshot = snapshotter.snapshot().into_vec();
        let Some(DebugValue::Histogram(waits)) = recorded(
            &snapshot,
            "bt_rpc_permit_wait_seconds",
            &[("worker", "prices")],
        ) else {
            panic!("no permit wait was recorded for prices");
        };
        let waits: Vec<f64> = waits.iter().map(|wait| wait.0).collect();
        assert_eq!(waits.len(), 2);
        assert_eq!(waits[0], 0.0);
        assert!((waits[1] - 1.0).abs() < 0.01, "{waits:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn call_metrics_count_each_attempt_under_its_worker() {
        let recorder = DebuggingRecorder::new();
        let snapshotter = recorder.snapshotter();
        let _local = metrics::set_default_local_recorder(&recorder);
        let lost = FixtureSource::synthetic(blocks(1..=2)).fail_at(BlockNumber::new(1));
        let lost = Chain::new(lost, RpcLimits::default(), CancellationToken::new());
        let hung = FixtureSource::synthetic(blocks(1..=1)).with_latency(HOUR..=HOUR);
        let hung = Chain::new(hung, RpcLimits::default(), CancellationToken::new());

        lost.for_worker("prices")
            .block_ref(BlockNumber::new(1))
            .await
            .unwrap_err();
        lost.for_worker("prices")
            .block_ref(BlockNumber::new(2))
            .await
            .unwrap();
        hung.for_worker("head")
            .block_ref(BlockNumber::new(1))
            .await
            .unwrap_err();

        let snapshot = snapshotter.snapshot().into_vec();
        let requests = |worker, outcome| {
            recorded(
                &snapshot,
                "bt_rpc_requests_total",
                &[
                    ("worker", worker),
                    ("method", "chain_getBlockHash"),
                    ("outcome", outcome),
                ],
            )
        };
        assert_eq!(requests("prices", "retry"), Some(&DebugValue::Counter(8)));
        assert_eq!(requests("prices", "ok"), Some(&DebugValue::Counter(1)));
        assert_eq!(requests("head", "timeout"), Some(&DebugValue::Counter(8)));
        assert_eq!(
            recorded(&snapshot, "bt_rpc_disconnects_total", &[]),
            Some(&DebugValue::Counter(8))
        );
        let Some(DebugValue::Histogram(took)) = recorded(
            &snapshot,
            "bt_rpc_request_seconds",
            &[("worker", "head"), ("method", "chain_getBlockHash")],
        ) else {
            panic!("no call time was recorded for head");
        };
        assert!(took.iter().all(|took| took.0 == 90.0), "{took:?}");
        for worker in ["prices", "head"] {
            assert_eq!(
                recorded(&snapshot, "bt_rpc_in_flight", &[("worker", worker)]),
                Some(&DebugValue::Gauge(0.0.into())),
                "{worker}"
            );
        }
    }
}
