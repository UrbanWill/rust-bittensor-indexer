//! `chain validators`: read the validator snapshot inputs at one block and count what they cost.

use bt_chain::{
    BlockSource, Chain, ChainError, Decodes, RuntimeCall, StoragePage, StorageQuery, SubxtSource,
};
use bt_domain::{BlockNumber, BlockRef, SpecVersion};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

/// Runs `Chain::validator_inputs` at `block` and prints
/// `delegates=<n> pages=<n> calls=<n> elapsed=<s>`.
///
/// `pages` counts the key pages (`state_getKeysPaged`). `calls` counts those plus the value
/// queries (`state_queryStorageAt`), which is every node request the read makes. The block
/// lookup and the metadata fetch run before the count and the clock start, so neither is in them.
pub async fn run(url: &str, block: BlockNumber) -> anyhow::Result<()> {
    let chain = Chain::new(Counted::new(SubxtSource::connect(url).await?));
    let at = chain.block_ref(block).await?;
    chain.metadata(at, Decodes::Storage).await?;

    let started = Instant::now();
    let inputs = chain.validator_inputs(at).await?;
    let elapsed = started.elapsed();

    let counted = chain.source();
    let pages = counted.pages.load(Ordering::Relaxed);
    let queries = counted.queries.load(Ordering::Relaxed);
    println!(
        "delegates={} pages={pages} calls={} elapsed={:.1}",
        inputs.delegates.len(),
        pages.saturating_add(queries),
        elapsed.as_secs_f64()
    );
    Ok(())
}

/// Counts the node requests that storage reads send, the way `SubxtSource` sends them.
///
/// A `Prefix` read sends one key page, then one value query when the page holds any key. A
/// `Keys` read sends one value query when it holds any key. The other methods are not counted.
struct Counted<S: BlockSource> {
    inner: S,
    pages: AtomicU64,
    queries: AtomicU64,
}

impl<S: BlockSource> Counted<S> {
    fn new(inner: S) -> Self {
        Self {
            inner,
            pages: AtomicU64::new(0),
            queries: AtomicU64::new(0),
        }
    }
}

impl<S: BlockSource> BlockSource for Counted<S> {
    async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
        self.inner.finalized_head().await
    }

    async fn block_ref(&self, n: BlockNumber) -> Result<BlockRef, ChainError> {
        self.inner.block_ref(n).await
    }

    async fn storage(&self, at: BlockRef, q: StorageQuery) -> Result<StoragePage, ChainError> {
        let asked = match &q {
            StorageQuery::Keys(keys) => keys.len(),
            StorageQuery::Prefix { .. } => {
                self.pages.fetch_add(1, Ordering::Relaxed);
                0
            }
        };
        let page = self.inner.storage(at, q).await?;
        if asked > 0 || !page.entries.is_empty() {
            self.queries.fetch_add(1, Ordering::Relaxed);
        }
        Ok(page)
    }

    async fn runtime_api(&self, at: BlockRef, call: RuntimeCall) -> Result<Vec<u8>, ChainError> {
        self.inner.runtime_api(at, call).await
    }

    async fn code_hash(&self, n: BlockNumber) -> Result<[u8; 32], ChainError> {
        self.inner.code_hash(n).await
    }

    async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
        self.inner.spec(n).await
    }
}
