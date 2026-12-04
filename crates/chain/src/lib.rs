//! Reads Bittensor chain data from an archive node.

use bt_domain::{BlockNumber, BlockRef, BlockState, SpecVersion, Timestamp};
use std::future::Future;
use std::num::NonZeroU32;
use std::time::Duration;

mod config;
mod decode;
mod diff;
mod error;
mod events;
mod fixture;
mod items;
mod jobs;
mod paging;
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
pub use runtimes::{Decodes, Runtimes, decode_metadata};
pub use source::{BlockSource, RuntimeCall, StoragePage, StorageQuery, SubxtSource};
pub use versions::{SpecsError, VersionTable};

/// The default bound on one node call, `chain.rpc_timeout` (D23).
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(90);

/// Reads and decodes chain data from a `BlockSource`.
pub struct Chain<S: BlockSource> {
    source: S,
    runtimes: Runtimes,
    rpc_timeout: Duration,
    page: NonZeroU32,
}

impl Chain<SubxtSource> {
    /// Connects to a node over a secure WebSocket.
    pub async fn connect(url: &str) -> Result<Self, ChainError> {
        Ok(Self::new(SubxtSource::connect(url).await?))
    }
}

impl<S: BlockSource> Chain<S> {
    /// Reads through `source`, with an empty metadata cache.
    pub fn new(source: S) -> Self {
        Self {
            source,
            runtimes: Runtimes::default(),
            rpc_timeout: DEFAULT_RPC_TIMEOUT,
            page: paging::PAGE,
        }
    }

    /// Reads with `runtimes` as the metadata cache, such as the one `Runtimes::load` fills from
    /// the stored runtimes.
    pub fn with_runtimes(self, runtimes: Runtimes) -> Self {
        Self { runtimes, ..self }
    }

    /// Bounds every node call by `rpc_timeout` instead of `DEFAULT_RPC_TIMEOUT`.
    pub fn with_rpc_timeout(self, rpc_timeout: Duration) -> Self {
        Self {
            rpc_timeout,
            ..self
        }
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

    /// Runs one node call under `rpc_timeout`. Step 29 adds the permit, the rate token,
    /// the retry, and the counters here. `request` builds a new future for each attempt.
    async fn call<T, Fut>(
        &self,
        method: &'static str,
        block: BlockNumber,
        mut request: impl FnMut() -> Fut,
    ) -> Result<T, ChainError>
    where
        Fut: Future<Output = Result<T, ChainError>>,
    {
        match tokio::time::timeout(self.rpc_timeout, request()).await {
            Ok(result) => result,
            Err(_elapsed) => Err(ChainError::Timeout {
                method,
                block,
                after: self.rpc_timeout,
            }),
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    struct Hung;

    impl BlockSource for Hung {
        async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
            std::future::pending().await
        }

        async fn block_ref(&self, _: BlockNumber) -> Result<BlockRef, ChainError> {
            std::future::pending().await
        }

        async fn storage(&self, _: BlockRef, _: StorageQuery) -> Result<StoragePage, ChainError> {
            std::future::pending().await
        }

        async fn runtime_api(&self, _: BlockRef, _: RuntimeCall) -> Result<Vec<u8>, ChainError> {
            std::future::pending().await
        }

        async fn code_hash(&self, _: BlockNumber) -> Result<[u8; 32], ChainError> {
            std::future::pending().await
        }

        async fn spec(&self, _: BlockNumber) -> Result<SpecVersion, ChainError> {
            std::future::pending().await
        }
    }

    #[tokio::test]
    async fn call_times_out_when_the_source_hangs() {
        let chain = Chain::new(Hung).with_rpc_timeout(Duration::from_millis(1));
        let err = chain
            .block_ref(BlockNumber::new(4_920_350))
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "chain_getBlockHash at block 4920350 timed out after 1ms"
        );
    }
}
