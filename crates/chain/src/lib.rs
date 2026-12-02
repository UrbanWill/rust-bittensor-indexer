//! Reads Bittensor chain data from an archive node.

use bt_domain::{BlockNumber, BlockRef, BlockState, SpecVersion, Timestamp};
use std::future::Future;
use std::time::Duration;
use subxt::ext::frame_decode::storage::encode_storage_key;

mod decode;
mod error;
mod items;
mod runtimes;
mod source;
pub use error::{ChainError, DecodeError, DecodeKind};
pub use items::{Item, declares};
pub use runtimes::{Decodes, Runtimes};
pub use source::{BlockSource, RuntimeCall, StoragePage, StorageQuery, SubxtSource};

/// The default bound on one node call, `chain.rpc_timeout` (D23).
pub const DEFAULT_RPC_TIMEOUT: Duration = Duration::from_secs(90);

/// Reads and decodes chain data from a `BlockSource`.
pub struct Chain<S: BlockSource> {
    source: S,
    runtimes: Runtimes,
    rpc_timeout: Duration,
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
        }
    }

    /// Bounds every node call by `rpc_timeout` instead of `DEFAULT_RPC_TIMEOUT`.
    pub fn with_rpc_timeout(self, rpc_timeout: Duration) -> Self {
        Self {
            rpc_timeout,
            ..self
        }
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
        let fail = |reason: Box<dyn std::error::Error + Send + Sync>| DecodeError {
            kind: DecodeKind::State,
            block: at.number,
            spec,
            item: "Now",
            reason,
        };

        let key = encode_storage_key("Timestamp", "Now", (), &*md, md.types())
            .map_err(|e| fail(Box::new(e)))?;
        let page = self.storage(at, StorageQuery::Keys(vec![key])).await?;

        let bytes = page.entries.first().and_then(|(_, v)| v.as_deref());

        let ms: u64 = decode::decode_value(&md, at, "Timestamp", "Now", bytes)?
            .ok_or_else(|| fail("Timestamp.Now is not declared".into()))?;
        let ms = i64::try_from(ms).map_err(|e| fail(Box::new(e)))?;
        let ts = chrono::DateTime::from_timestamp_millis(ms)
            .ok_or_else(|| fail("Timestamp out of range".into()))?;
        Ok((Timestamp(ts), spec))
    }

    /// Reads the state every job records for `at`.
    pub async fn block_state(&self, at: BlockRef) -> Result<BlockState, ChainError> {
        let (ts, _) = self.timestamp(at).await?;
        Ok(BlockState { at, ts })
    }
}
