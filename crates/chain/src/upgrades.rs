//! Finds runtime upgrade blocks by bisection over the runtime code.

use bt_domain::{BlockNumber, SpecVersion};
use std::cmp::Ordering;

use crate::{BlockSource, Chain, ChainError};

impl<S: BlockSource> Chain<S> {
    /// Returns the first upgrade block in `(lo, hi]` with the spec it upgraded to, or `None` when
    /// the range holds no upgrade. The upgrade block is the first block whose state reports the
    /// new spec. A code change that keeps the spec is not an upgrade, and a spec that goes down
    /// is an error.
    pub async fn next_upgrade(
        &self,
        lo: BlockNumber,
        hi: BlockNumber,
    ) -> Result<Option<(BlockNumber, SpecVersion)>, ChainError> {
        if hi <= lo {
            return Ok(None);
        }
        let end = self.code_hash(hi).await?;
        let mut lo = lo.get();
        loop {
            let start = self.code_hash(BlockNumber::new(lo)).await?;
            if start == end {
                return Ok(None);
            }
            let hi = self.code_change(start, lo, hi.get()).await?;
            lo = hi - 1;

            let before = self.spec(BlockNumber::new(lo)).await?;
            let after = self.spec(BlockNumber::new(hi)).await?;
            match after.cmp(&before) {
                Ordering::Greater => return Ok(Some((BlockNumber::new(hi), after))),
                Ordering::Equal => lo = hi,
                Ordering::Less => {
                    return Err(ChainError::Unknown(Box::new(subxt::Error::other_str(
                        format!("spec went down from {before} to {after} at block {hi}"),
                    ))));
                }
            }
        }
    }

    /// Returns the first block in `(lo, hi]` whose code is not `start`. The code at `lo` must be
    /// `start` and the code at `hi` must differ.
    async fn code_change(
        &self,
        start: [u8; 32],
        mut lo: u32,
        mut hi: u32,
    ) -> Result<u32, ChainError> {
        while hi - lo > 1 {
            let mid = lo + (hi - lo) / 2;
            if self.code_hash(BlockNumber::new(mid)).await? == start {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Ok(hi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RuntimeCall, StoragePage, StorageQuery};
    use bt_domain::BlockRef;

    struct Specs(Vec<(u32, u32)>);

    impl Specs {
        fn at(&self, n: BlockNumber) -> SpecVersion {
            let (_, spec) = self
                .0
                .iter()
                .rev()
                .find(|(first, _)| *first <= n.get())
                .unwrap();
            SpecVersion::new(*spec)
        }
    }

    impl BlockSource for Specs {
        async fn finalized_head(&self) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn block_ref(&self, _: BlockNumber) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn storage(&self, _: BlockRef, _: StorageQuery) -> Result<StoragePage, ChainError> {
            unimplemented!()
        }

        async fn runtime_api(&self, _: BlockRef, _: RuntimeCall) -> Result<Vec<u8>, ChainError> {
            unimplemented!()
        }

        async fn code_hash(&self, n: BlockNumber) -> Result<[u8; 32], ChainError> {
            let mut code = [0; 32];
            code[..4].copy_from_slice(&self.at(n).get().to_le_bytes());
            Ok(code)
        }

        async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
            Ok(self.at(n))
        }
    }

    async fn next_upgrade(specs: &[(u32, u32)], lo: u32, hi: u32) -> Option<(u32, u32)> {
        Chain::new(Specs(specs.to_vec()))
            .next_upgrade(BlockNumber::new(lo), BlockNumber::new(hi))
            .await
            .unwrap()
            .map(|(n, spec)| (n.get(), spec.get()))
    }

    #[tokio::test]
    async fn sparse_reader_gets_true_first_block() {
        assert_eq!(
            next_upgrade(&[(0, 1), (999, 2)], 1, 1050).await,
            Some((999, 2))
        );
    }

    #[tokio::test]
    async fn finds_upgrades_two_blocks_apart_one_at_a_time() {
        let specs = [(0, 219), (4_920_350, 233), (4_920_352, 234)];
        let head = 4_936_000;
        assert_eq!(
            next_upgrade(&specs, 4_920_349, head).await,
            Some((4_920_350, 233))
        );
        assert_eq!(
            next_upgrade(&specs, 4_920_350, head).await,
            Some((4_920_352, 234))
        );
        assert_eq!(next_upgrade(&specs, 4_920_352, head).await, None);
    }

    #[tokio::test]
    async fn a_spec_that_goes_down_is_an_error() {
        let chain = Chain::new(Specs(vec![(0, 3), (500, 2)]));
        let err = chain
            .next_upgrade(BlockNumber::new(1), BlockNumber::new(1000))
            .await
            .unwrap_err();
        let ChainError::Unknown(reason) = err else {
            panic!("expected Unknown, got {err:?}");
        };
        assert!(
            reason
                .to_string()
                .ends_with("spec went down from 3 to 2 at block 500"),
            "{reason}"
        );
    }
}
