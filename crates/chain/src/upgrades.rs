//! Finds runtime upgrade blocks by bisection over the runtime code.

use bt_domain::{BlockNumber, NewRuntime, SpecVersion};
use std::cmp::Ordering;
use std::ops::RangeInclusive;

use crate::{BlockSource, Chain, ChainError, VersionTable};

impl<S: BlockSource> Chain<S> {
    /// Returns a `NewRuntime` for each spec that a read of a block in `range` may decode with and
    /// that the cache or `table` lacks, and caches its metadata. The specs are those of the states
    /// from the block before `range` to its end.
    ///
    /// A spec the cache holds and the table lacks is returned again, with its metadata fetched
    /// again. A call that failed after it cached the spec left it that way, and the caller has
    /// neither stored it nor added it to the table.
    ///
    /// The table gives the specs it knows. From each row that gives a state in the range, one
    /// `:code` hash at the row's upgrade block and one at the end of its stretch rule out a spec
    /// the table lacks. Where the two differ, a bisection finds each upgrade block and confirms it
    /// with the spec at `n - 1` and `n`, so a spec past the table's last row is found at its true
    /// upgrade block. The caller stores each `NewRuntime` and adds a spec the table lacks.
    pub async fn learn_specs(
        &self,
        table: &VersionTable,
        range: RangeInclusive<BlockNumber>,
    ) -> Result<Vec<NewRuntime>, ChainError> {
        let (start, end) = range.into_inner();
        if end < start {
            return Ok(Vec::new());
        }
        let from = start.prev().unwrap_or(start);
        let mut rows = table.rows_over(from..=end).into_iter().peekable();
        if rows.peek().is_none() {
            return Err(ChainError::other(format!(
                "the spec table has no row at or before block {from}"
            )));
        }

        let mut specs = Vec::new();
        while let Some(row) = rows.next() {
            let stretch_end = rows
                .peek()
                .and_then(|&(next, _)| next.prev())
                .unwrap_or(end);
            specs.push(row);
            let mut lo = row.0;
            while let Some(upgrade) = self.next_upgrade(lo, stretch_end).await? {
                specs.push(upgrade);
                lo = upgrade.0;
            }
        }

        let mut found = Vec::new();
        for (first_block, spec) in specs {
            if self.runtimes.get(spec).is_some() && table.contains(spec) {
                continue;
            }
            let mut at = self.block_ref(first_block).await?;
            at.spec.state = spec;
            let (metadata, md) = self.fetch_metadata(at).await?;
            self.runtimes.insert(spec, md);
            found.push(NewRuntime {
                spec,
                first_block,
                metadata,
            });
        }
        Ok(found)
    }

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
                    return Err(ChainError::other(format!(
                        "spec went down from {before} to {after} at block {hi}"
                    )));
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
    use crate::{RpcLimits, RuntimeCall, Runtimes, StoragePage, StorageQuery};
    use bt_domain::BlockRef;
    use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
    use tokio_util::sync::CancellationToken;

    struct Specs {
        eras: Vec<(u32, u32)>,
        hashes: AtomicU32,
        specs: AtomicU32,
    }

    impl Specs {
        fn new(eras: &[(u32, u32)]) -> Self {
            Self {
                eras: eras.to_vec(),
                hashes: AtomicU32::new(0),
                specs: AtomicU32::new(0),
            }
        }

        fn at(&self, n: BlockNumber) -> SpecVersion {
            let (_, spec) = self
                .eras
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
            self.hashes.fetch_add(1, Relaxed);
            let mut code = [0; 32];
            code[..4].copy_from_slice(&self.at(n).get().to_le_bytes());
            Ok(code)
        }

        async fn spec(&self, n: BlockNumber) -> Result<SpecVersion, ChainError> {
            self.specs.fetch_add(1, Relaxed);
            Ok(self.at(n))
        }
    }

    fn chain(eras: &[(u32, u32)]) -> Chain<Specs> {
        Chain::new(
            Specs::new(eras),
            RpcLimits::default(),
            CancellationToken::new(),
        )
    }

    async fn next_upgrade(specs: &[(u32, u32)], lo: u32, hi: u32) -> Option<(u32, u32)> {
        chain(specs)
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
        let chain = chain(&[(0, 3), (500, 2)]);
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

    #[tokio::test]
    async fn learn_specs_without_a_new_spec_hashes_the_code_twice() {
        let path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../fixtures/metadata/490.scale"
        );
        let upgrade = BlockNumber::new(9_478_217);
        let stored = NewRuntime {
            spec: SpecVersion::new(490),
            first_block: upgrade,
            metadata: std::fs::read(path).unwrap(),
        };
        let chain =
            chain(&[(upgrade.get(), 490)]).with_runtimes(Runtimes::load(vec![stored]).unwrap());
        let table = VersionTable::parse("spec,first_block\n490,9478217\n").unwrap();

        let range = BlockNumber::new(9_500_000)..=BlockNumber::new(9_600_000);
        let learned = chain.learn_specs(&table, range).await.unwrap();

        assert_eq!(learned, []);
        assert_eq!(chain.source().hashes.load(Relaxed), 2);
        assert_eq!(chain.source().specs.load(Relaxed), 0);
    }
}
