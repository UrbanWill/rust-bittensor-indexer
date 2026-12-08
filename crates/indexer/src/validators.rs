//! `chain validators`: read the validator snapshot inputs at one block and count what they cost,
//! or print the largest validators' stake recomputed from them.

use crate::config::ChainConfig;
use crate::node;
use bt_chain::{BlockSource, ChainError, Decodes, RuntimeCall, StoragePage, StorageQuery};
use bt_domain::{BlockNumber, BlockRef, SpecVersion, ValidatorRow, validator_snapshot};
use std::cmp::Reverse;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

const LARGEST: usize = 20;

/// Runs `Chain::validator_inputs` at `block` and prints
/// `delegates=<n> pages=<n> calls=<n> elapsed=<s>`.
///
/// `pages` counts the key pages (`state_getKeysPaged`). `calls` counts those plus the value
/// queries (`state_queryStorageAt`), which is every node request the read makes. The block
/// lookup and the metadata fetch run before the count and the clock start, so neither is in them.
///
/// With `stake`, that line goes to stderr, and stdout gets `<hotkey> <global_weighted_stake>`
/// for the 20 validators with the largest stake, largest first, ties by hotkey, as
/// `validator_snapshot` computes them. The hotkey prints as `0x` and 64 hex digits.
pub async fn run(config: &ChainConfig, block: BlockNumber, stake: bool) -> anyhow::Result<()> {
    let chain = node::chain_over(config, Counted::new).await?;
    let at = chain.block_ref(block).await?;
    chain.metadata(at, Decodes::Storage).await?;

    let started = Instant::now();
    let inputs = chain.validator_inputs(at).await?;
    let elapsed = started.elapsed();

    let counted = chain.source();
    let pages = counted.pages.load(Ordering::Relaxed);
    let queries = counted.queries.load(Ordering::Relaxed);
    let cost = format!(
        "delegates={} pages={pages} calls={} elapsed={:.1}",
        inputs.delegates.len(),
        pages.saturating_add(queries),
        elapsed.as_secs_f64()
    );
    if !stake {
        println!("{cost}");
        return Ok(());
    }

    eprintln!("{cost}");
    for row in largest(validator_snapshot(&inputs)?.rows) {
        println!("{:?} {}", row.hotkey, row.global_weighted_stake);
    }
    Ok(())
}

fn largest(mut rows: Vec<ValidatorRow>) -> Vec<ValidatorRow> {
    rows.sort_unstable_by_key(|row| (Reverse(row.global_weighted_stake), row.hotkey));
    rows.truncate(LARGEST);
    rows
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use bt_domain::Hotkey;

    fn row(hotkey: u8, global_weighted_stake: u128) -> ValidatorRow {
        ValidatorRow {
            hotkey: Hotkey::new([hotkey; 32]),
            owner: None,
            name: None,
            take: 0,
            global_weighted_stake,
            global_nominators: 0,
            active_subnets: 0,
        }
    }

    #[test]
    fn largest_ranks_by_stake_then_hotkey_and_keeps_twenty() {
        let mut rows: Vec<ValidatorRow> = (0..30).map(|n| row(n, u128::from(n) * 10)).collect();
        rows.push(row(200, 290));
        rows.push(row(100, 290));

        let ranked: Vec<(u8, u128)> = largest(rows)
            .iter()
            .map(|r| (r.hotkey.bytes()[0], r.global_weighted_stake))
            .collect();

        assert_eq!(ranked.len(), LARGEST);
        assert_eq!(&ranked[..4], [(29, 290), (100, 290), (200, 290), (28, 280)]);
        assert_eq!(ranked[LARGEST - 1], (12, 120));
    }
}
