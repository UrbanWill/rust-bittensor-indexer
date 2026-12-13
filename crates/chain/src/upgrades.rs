//! Finds runtime upgrade blocks by bisection over the runtime code.

use bt_domain::{BlockNumber, BlockRef, SpecVersion};
use std::cmp::Ordering;

use crate::{BlockSource, Chain, ChainError, VersionTable};

impl<S: BlockSource> Chain<S> {
    /// Returns each runtime upgrade at or below `head` that `table` lacks, as its upgrade block
    /// and its spec, in block order. The caller stores each one and adds it to the table.
    ///
    /// `table` holds every upgrade from its first row through `checked`, the last head this was
    /// called with, or through its last row when `checked` is `None`. A spec never goes down, so
    /// when `head`'s state reports the spec the table gives its block, no upgrade lies in
    /// between, and no request is made. Otherwise a bisection over the runtime code finds each
    /// upgrade between that last checked block and `head`, and reads no state outside the two.
    ///
    /// A head whose spec the search does not arrive at is an error. Its block is at or below
    /// the last checked block and disagrees with the table, or the node answered for two chains.
    pub async fn upgrades_to(
        &self,
        table: &VersionTable,
        checked: Option<BlockNumber>,
        head: BlockRef,
    ) -> Result<Vec<(BlockNumber, SpecVersion)>, ChainError> {
        if table.state(head.number) == Some(head.spec.state) {
            return Ok(Vec::new());
        }
        let Some((last_row, mut spec)) = table.last() else {
            return Err(ChainError::unexpected(
                "the spec table is empty, so nothing says where the search for an upgrade starts",
            ));
        };
        let start = checked.map_or(last_row, |checked| checked.max(last_row));

        let mut found = Vec::new();
        let mut lo = start;
        while let Some(upgrade) = self.next_upgrade(lo, head.number).await? {
            found.push(upgrade);
            (lo, spec) = upgrade;
        }
        if spec != head.spec.state {
            return Err(ChainError::unexpected(format!(
                "block {} reports spec {}, and the search for upgrades from block {start} ended \
                 at spec {spec}",
                head.number, head.spec.state
            )));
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
                    return Err(ChainError::unexpected(format!(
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
    use crate::{Gate, RpcLimits, RuntimeCall, StoragePage, StorageQuery};
    use bt_domain::{BlockHash, SpecAt};
    use std::sync::Mutex;
    use tokio_util::sync::CancellationToken;

    /// A chain that runs each spec of `eras` from its upgrade block on, and keeps the block of
    /// every state read.
    struct Specs {
        eras: Vec<(u32, u32)>,
        asked: Mutex<Vec<u32>>,
    }

    impl Specs {
        fn at(&self, n: BlockNumber) -> SpecVersion {
            self.asked.lock().unwrap().push(n.get());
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
        async fn finalized_head(&self, _: &Gate) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn block_ref(&self, _: &Gate, _: BlockNumber) -> Result<BlockRef, ChainError> {
            unimplemented!()
        }

        async fn storage(
            &self,
            _: &Gate,
            _: BlockRef,
            _: StorageQuery,
        ) -> Result<StoragePage, ChainError> {
            unimplemented!()
        }

        async fn runtime_api(
            &self,
            _: &Gate,
            _: BlockRef,
            _: RuntimeCall,
        ) -> Result<Vec<u8>, ChainError> {
            unimplemented!()
        }

        async fn code_hash(&self, _: &Gate, n: BlockNumber) -> Result<[u8; 32], ChainError> {
            let mut code = [0; 32];
            code[..4].copy_from_slice(&self.at(n).get().to_le_bytes());
            Ok(code)
        }

        async fn spec(&self, _: &Gate, n: BlockNumber) -> Result<SpecVersion, ChainError> {
            Ok(self.at(n))
        }
    }

    fn chain(eras: &[(u32, u32)]) -> Chain<Specs> {
        let source = Specs {
            eras: eras.to_vec(),
            asked: Mutex::default(),
        };
        Chain::new(source, RpcLimits::default(), CancellationToken::new())
    }

    /// The lowest and the highest block whose state `chain` was asked for, or `None` when it
    /// was asked for none.
    fn asked(chain: &Chain<Specs>) -> Option<(u32, u32)> {
        let asked = chain.source().asked.lock().unwrap();
        Some((*asked.iter().min()?, *asked.iter().max()?))
    }

    async fn next_upgrade(specs: &[(u32, u32)], lo: u32, hi: u32) -> Option<(u32, u32)> {
        chain(specs)
            .next_upgrade(BlockNumber::new(lo), BlockNumber::new(hi))
            .await
            .unwrap()
            .map(|(n, spec)| (n.get(), spec.get()))
    }

    fn table(rows: &[(u32, u32)]) -> VersionTable {
        let rows = rows
            .iter()
            .map(|&(spec, block)| (BlockNumber::new(block), SpecVersion::new(spec)));
        VersionTable::from_rows(rows).unwrap()
    }

    /// Block `n` as a head whose state reports `spec`.
    fn head(n: u32, spec: u32) -> BlockRef {
        let spec = SpecVersion::new(spec);
        BlockRef {
            number: BlockNumber::new(n),
            hash: BlockHash([0; 32]),
            spec: SpecAt {
                executed_by: spec,
                state: spec,
            },
        }
    }

    async fn upgrades_to(
        chain: &Chain<Specs>,
        rows: &[(u32, u32)],
        checked: Option<u32>,
        head: BlockRef,
    ) -> Result<Vec<(u32, u32)>, ChainError> {
        let found = chain
            .upgrades_to(&table(rows), checked.map(BlockNumber::new), head)
            .await?;
        Ok(found
            .into_iter()
            .map(|(block, spec)| (spec.get(), block.get()))
            .collect())
    }

    fn unexpected(err: ChainError) -> String {
        match err {
            ChainError::Unexpected(text) => text,
            other => panic!("expected Unexpected, got {other:?}"),
        }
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
        let reason = unexpected(err);
        assert!(
            reason.ends_with("spec went down from 3 to 2 at block 500"),
            "{reason}"
        );
    }

    #[tokio::test]
    async fn a_head_with_the_spec_the_table_expects_reads_no_state() {
        let chain = chain(&[(0, 490)]);
        let stored = [(490, 9_478_217)];

        let at_once = upgrades_to(&chain, &stored, None, head(9_704_252, 490)).await;
        let after_a_poll =
            upgrades_to(&chain, &stored, Some(9_704_252), head(9_704_253, 490)).await;

        assert_eq!(at_once.unwrap(), []);
        assert_eq!(after_a_poll.unwrap(), []);
        assert_eq!(asked(&chain), None);
    }

    #[tokio::test]
    async fn an_upgrade_between_two_heads_is_found_with_reads_only_between_them() {
        let chain = chain(&[(0, 490), (1_005, 491)]);

        let found = upgrades_to(&chain, &[(490, 100)], Some(1_000), head(1_010, 491)).await;

        assert_eq!(found.unwrap(), [(491, 1_005)]);
        assert_eq!(asked(&chain), Some((1_000, 1_010)));
    }

    #[tokio::test]
    async fn an_upgrade_at_the_block_after_the_checked_head_reads_those_two_blocks() {
        let chain = chain(&[(0, 490), (1_001, 491)]);

        let found = upgrades_to(&chain, &[(490, 100)], Some(1_000), head(1_001, 491)).await;

        assert_eq!(found.unwrap(), [(491, 1_001)]);
        assert_eq!(asked(&chain), Some((1_000, 1_001)));
    }

    #[tokio::test]
    async fn every_upgrade_since_the_checked_head_is_found_in_block_order() {
        let chain = chain(&[(0, 490), (1_003, 491), (1_005, 493)]);

        let found = upgrades_to(&chain, &[(490, 100)], Some(1_000), head(1_010, 493)).await;

        assert_eq!(found.unwrap(), [(491, 1_003), (493, 1_005)]);
        assert_eq!(asked(&chain), Some((1_000, 1_010)));
    }

    #[tokio::test]
    async fn without_a_checked_head_the_search_starts_at_the_last_row_of_the_table() {
        let chain = chain(&[(0, 488), (100, 490), (1_005, 491)]);

        let found = upgrades_to(&chain, &[(488, 50), (490, 100)], None, head(1_010, 491)).await;

        assert_eq!(found.unwrap(), [(491, 1_005)]);
        assert_eq!(asked(&chain), Some((100, 1_010)));
    }

    #[tokio::test]
    async fn a_row_above_the_checked_head_moves_the_start_of_the_search_up_to_it() {
        let chain = chain(&[(0, 490), (1_005, 491), (1_008, 492)]);
        let stored_before_a_crash = [(490, 100), (491, 1_005)];

        let found = upgrades_to(
            &chain,
            &stored_before_a_crash,
            Some(1_000),
            head(1_010, 492),
        );

        assert_eq!(found.await.unwrap(), [(492, 1_008)]);
        assert_eq!(asked(&chain), Some((1_005, 1_010)));
    }

    #[tokio::test]
    async fn a_head_whose_spec_the_search_does_not_reach_is_an_error() {
        let chain = chain(&[(0, 490)]);

        let below_the_checked_head =
            upgrades_to(&chain, &[(490, 100)], Some(1_000), head(900, 489)).await;
        let no_code_change =
            upgrades_to(&chain, &[(490, 100)], Some(1_000), head(1_010, 491)).await;
        let empty_table = upgrades_to(&chain, &[], None, head(1_010, 491)).await;

        assert!(unexpected(below_the_checked_head.unwrap_err()).ends_with(
            "block 900 reports spec 489, and the search for upgrades from block 1000 ended at \
                 spec 490"
        ));
        assert!(unexpected(no_code_change.unwrap_err()).ends_with(
            "block 1010 reports spec 491, and the search for upgrades from block 1000 ended \
                 at spec 490"
        ));
        assert!(unexpected(empty_table.unwrap_err()).contains("the spec table is empty"));
    }
}
